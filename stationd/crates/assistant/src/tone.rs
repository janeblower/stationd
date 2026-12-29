//! What the user's voice says beyond the words: how voiced it is, its spectral
//! tilt, the noise around it and the speech rate.
//!
//! The level of the microphone depends on the distance and on the speaker's own
//! processing, so a whisper and the tempo are judged against a running median of
//! the user's normal speech rather than against absolute values.

use std::collections::VecDeque;
use std::f64::consts::FRAC_1_SQRT_2;
use std::path::PathBuf;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use stationd_core::MIC_RATE;
use stationd_helpers::dsp::{Biquad, db, percentile};
use stationd_helpers::fs::write_atomic;
use stationd_helpers::lock;

use crate::config::UserVoice;

const FRAME: usize = 320;
const FRAME_MS: u32 = 20;
/// Pitch is searched at half the rate, on the 0.1–1 kHz band only.
const PITCH_DECIMATION: usize = 2;
const PITCH_WINDOW: usize = 2 * FRAME / PITCH_DECIMATION;
const MIN_PITCH_HZ: usize = 70;
const MAX_PITCH_HZ: usize = 400;
const VOICED_CORRELATION: f32 = 0.55;
/// Speech is this far above the quietest frames, or a third of the way to the
/// loudest.
const SPEECH_MARGIN_DB: f32 = 6.0;
const SPEECH_SHARE_OF_RANGE: f32 = 0.3;
const FLOOR_PERCENTILE: f32 = 0.1;
const PEAK_PERCENTILE: f32 = 0.95;
/// A syllable is a rise and a fall of the vowel band by this much.
const SYLLABLE_PROMINENCE_DB: f32 = 3.0;

/// Utterances the running medians are taken over.
const BASELINE_LEN: usize = 50;
/// Medians from fewer utterances than this are not trusted.
const MIN_BASELINE: usize = 5;
/// Only clearly spoken utterances this long teach the baseline.
const MIN_LEARN_SPEECH_MS: u32 = 500;

const WHISPER_VOICED_PCT: f32 = 20.0;
/// How far above the user's median tilt a whisper is.
const WHISPER_TILT_DB: f32 = 8.0;
const MAX_NOISE_DB: f32 = -45.0;
const MIN_SNR_DB: f32 = 10.0;
/// Speech rate over the user's median that counts as fast.
const FAST_RATE: f32 = 1.25;
const SPEED_MIN: f32 = 0.9;
const SPEED_MAX: f32 = 1.15;
/// The reply follows the user's tempo half way.
const SPEED_FOLLOW: f32 = 0.5;
const SPEED_DEAD_BAND: f32 = 0.02;

const NOISY_HINT: &str = "Вокруг шумно: ответь одной короткой фразой.";
const FAST_HINT: &str = "Пользователь говорит быстро: ответь коротко и по делу.";
pub(crate) const REASK: &str = "Не расслышала, повторите?";

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct Features {
    speech_ms: u32,
    /// Share of speech frames with a pitch, percent.
    voiced_pct: f32,
    /// Energy of 2–6 kHz over 0.1–1 kHz in speech, dB; whispering raises it.
    tilt_db: f32,
    /// The louder of the pauses before and after speech, dBFS.
    noise_db: f32,
    snr_db: f32,
    /// Syllable-like peaks per second of speech.
    rate: f32,
}

/// Energies of the frames in three bands, and the vowel band itself for the
/// pitch.
struct Bands {
    full: Vec<f32>,
    low: Vec<f32>,
    high: Vec<f32>,
    vowels: Vec<f32>,
}

impl Bands {
    fn of(pcm: &[i16]) -> Self {
        let full = [high_pass(80.0)];
        let low = [high_pass(100.0), low_pass(1_000.0)];
        let high = [high_pass(2_000.0), low_pass(6_000.0)];
        let vowels = filtered(pcm, low);
        Self {
            full: energies(&filtered(pcm, full)),
            low: energies(&vowels),
            high: energies(&filtered(pcm, high)),
            vowels,
        }
    }
}

fn high_pass(hz: f64) -> Biquad {
    Biquad::high_pass(f64::from(MIC_RATE), hz, FRAC_1_SQRT_2)
}

fn low_pass(hz: f64) -> Biquad {
    Biquad::low_pass(f64::from(MIC_RATE), hz, FRAC_1_SQRT_2)
}

fn filtered<const N: usize>(pcm: &[i16], mut filters: [Biquad; N]) -> Vec<f32> {
    pcm.iter()
        .map(|s| {
            let x = f64::from(*s) / 32_768.0;
            filters.iter_mut().fold(x, |x, f| f.run(x)) as f32
        })
        .collect()
}

fn energies(x: &[f32]) -> Vec<f32> {
    let (frames, _) = x.as_chunks::<FRAME>();
    let energy = |f: &[f32; FRAME]| f.iter().map(|s| s * s).sum::<f32>() / FRAME as f32;
    frames.iter().map(energy).collect()
}

/// Measures 16 kHz mono `pcm`.
pub(crate) fn analyze(pcm: &[i16]) -> Features {
    let bands = Bands::of(pcm);
    let level: Vec<f32> = bands.full.iter().map(|e| db(*e)).collect();
    let floor = percentile(&level, FLOOR_PERCENTILE);
    let peak = percentile(&level, PEAK_PERCENTILE);
    let threshold = floor + SPEECH_MARGIN_DB.max(SPEECH_SHARE_OF_RANGE * (peak - floor));
    let speech: Vec<bool> = level.iter().map(|l| *l > threshold).collect();
    let first = speech.iter().position(|s| *s);
    let last = speech.iter().rposition(|s| *s);
    let (Some(first), Some(last)) = (first, last) else {
        return Features {
            noise_db: floor,
            ..Features::default()
        };
    };
    let spoken = speech.iter().filter(|s| **s).count();
    let in_speech = |energies: &[f32]| -> f32 {
        let spoken = energies.iter().zip(&speech).filter(|(_, s)| **s);
        spoken.map(|(e, _)| e).sum()
    };
    let around = [&bands.full[..first], &bands.full[last + 1..]];
    let pauses = around.iter().filter(|p| !p.is_empty());
    let noise_db = pauses
        .map(|p| db(p.iter().sum::<f32>() / p.len() as f32))
        .reduce(f32::max)
        .unwrap_or(floor);
    let vowels: Vec<f32> = bands.low[first..=last]
        .iter()
        .zip(&speech[first..=last])
        .map(|(e, s)| if *s { db(*e) } else { floor.min(db(*e)) })
        .collect();
    let span_s = (last - first + 1) as f32 * FRAME_MS as f32 / 1_000.0;
    Features {
        speech_ms: u32::try_from(spoken).unwrap_or(u32::MAX) * FRAME_MS,
        voiced_pct: 100.0 * voiced(&bands.vowels, &speech) as f32 / spoken as f32,
        tilt_db: db(in_speech(&bands.high)) - db(in_speech(&bands.low)),
        noise_db,
        snr_db: db(in_speech(&bands.full) / spoken as f32) - noise_db,
        rate: syllables(&smooth(&vowels)) as f32 / span_s,
    }
}

/// The speech frames with a pitch.
fn voiced(vowels: &[f32], speech: &[bool]) -> usize {
    let decimated: Vec<f32> = vowels.iter().step_by(PITCH_DECIMATION).copied().collect();
    let pitched = |i: usize| {
        let window = decimated.get(i * FRAME / PITCH_DECIMATION..);
        window.is_some_and(|w| has_pitch(&w[..PITCH_WINDOW.min(w.len())]))
    };
    let frames = speech.iter().enumerate();
    frames.filter(|(i, s)| **s && pitched(*i)).count()
}

/// Whether `w` repeats itself 70 to 400 times a second.
fn has_pitch(w: &[f32]) -> bool {
    let rate = MIC_RATE as usize / PITCH_DECIMATION;
    (rate / MAX_PITCH_HZ..=rate / MIN_PITCH_HZ)
        .filter(|lag| *lag < w.len())
        .any(|lag| {
            let (a, b) = (&w[..w.len() - lag], &w[lag..]);
            let cross: f32 = a.iter().zip(b).map(|(p, q)| p * q).sum();
            let power = |x: &[f32]| x.iter().map(|p| p * p).sum::<f32>();
            let norm = (power(a) * power(b)).sqrt();
            norm > 0.0 && cross / norm >= VOICED_CORRELATION
        })
}

/// Peaks that rise and fall by [`SYLLABLE_PROMINENCE_DB`].
fn syllables(env: &[f32]) -> usize {
    let mut count = 0;
    let mut valley = f32::INFINITY;
    let mut top: Option<f32> = None;
    for v in env.iter().copied() {
        match top {
            None => {
                valley = valley.min(v);
                if v - valley >= SYLLABLE_PROMINENCE_DB {
                    top = Some(v);
                }
            }
            Some(t) if t - v >= SYLLABLE_PROMINENCE_DB => {
                count += 1;
                top = None;
                valley = v;
            }
            Some(t) => top = Some(t.max(v)),
        }
    }
    count + usize::from(top.is_some())
}

fn smooth(v: &[f32]) -> Vec<f32> {
    (0..v.len())
        .map(|i| {
            let w = &v[i.saturating_sub(1)..(i + 2).min(v.len())];
            w.iter().sum::<f32>() / w.len() as f32
        })
        .collect()
}

/// The user's normal speech, as running medians.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct Medians {
    tilt_db: Option<f32>,
    rate: Option<f32>,
}

/// How to answer one phrase.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Style {
    pub whisper: bool,
    pub noisy: bool,
    pub fast: bool,
    /// Multiplies the voice's own speed.
    pub speed: Option<f64>,
}

impl Style {
    /// Added to the user's message, not kept in the history.
    pub fn hints(&self) -> impl Iterator<Item = &'static str> {
        let hints = [(self.noisy, NOISY_HINT), (self.fast, FAST_HINT)];
        hints.into_iter().filter(|(on, _)| *on).map(|(_, h)| h)
    }
}

/// A whisper cannot be told from a hum before there is a baseline.
pub(crate) fn judge(on: UserVoice, f: &Features, m: &Medians) -> Style {
    let tilted = m.tilt_db.is_some_and(|t| f.tilt_db >= t + WHISPER_TILT_DB);
    let noisy = f.speech_ms > 0 && (f.noise_db > MAX_NOISE_DB || f.snr_db < MIN_SNR_DB);
    let median = m.rate.filter(|r| *r > 0.0 && f.rate > 0.0 && on.tempo);
    let tempo = median.map(|median| f.rate / median);
    let speed = tempo
        .map(|t| (1.0 + (t - 1.0) * SPEED_FOLLOW).clamp(SPEED_MIN, SPEED_MAX))
        .filter(|s| (s - 1.0).abs() > SPEED_DEAD_BAND);
    Style {
        whisper: on.whisper && tilted && f.voiced_pct < WHISPER_VOICED_PCT,
        noisy: on.noise && noisy,
        fast: tempo.is_some_and(|t| t >= FAST_RATE),
        speed: speed.map(f64::from),
    }
}

/// Whether recognition of `text` looks unreliable: next to nothing, or no
/// Russian letters at all, as recognizers make up from noise.
pub(crate) fn unsure(text: &str) -> bool {
    let letters = text.chars().filter(|c| c.is_alphabetic()).count();
    let russian = text
        .chars()
        .any(|c| matches!(c, 'а'..='я' | 'А'..='Я' | 'ё' | 'Ё'));
    letters < 4 || !russian
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Baseline {
    tilt_db: VecDeque<f32>,
    rate: VecDeque<f32>,
}

/// The user's medians, kept on disk across restarts.
pub(crate) struct Tracker {
    path: PathBuf,
    baseline: Mutex<Baseline>,
}

impl Tracker {
    pub fn load(path: PathBuf) -> Self {
        let kept = std::fs::read(&path).ok();
        let baseline = kept.and_then(|b| serde_json::from_slice(&b).ok());
        Self {
            path,
            baseline: Mutex::new(baseline.unwrap_or_default()),
        }
    }

    pub fn medians(&self) -> Medians {
        let baseline = lock(&self.baseline);
        Medians {
            tilt_db: median(&baseline.tilt_db),
            rate: median(&baseline.rate),
        }
    }

    /// Adds normal speech to the medians and saves them.
    pub fn learn(&self, f: &Features) -> std::io::Result<()> {
        if f.speech_ms < MIN_LEARN_SPEECH_MS || f.voiced_pct < WHISPER_VOICED_PCT {
            return Ok(());
        }
        let json = {
            let mut baseline = lock(&self.baseline);
            let Baseline { tilt_db, rate } = &mut *baseline;
            for (list, value) in [(tilt_db, f.tilt_db), (rate, f.rate)] {
                list.push_back(value);
                if list.len() > BASELINE_LEN {
                    list.pop_front();
                }
            }
            serde_json::to_vec(&*baseline)?
        };
        write_atomic(&self.path, &json, false)
    }
}

fn median(v: &VecDeque<f32>) -> Option<f32> {
    let v: Vec<f32> = v.iter().copied().collect();
    (v.len() >= MIN_BASELINE).then(|| percentile(&v, 0.5))
}

#[cfg(test)]
mod tests {
    use super::*;
    use stationd_helpers::testing::temp_dir;

    const SECOND: usize = MIC_RATE as usize;
    const ON: UserVoice = UserVoice {
        whisper: true,
        noise: true,
        tempo: true,
    };

    struct Noise(u64);

    impl Noise {
        fn next(&mut self) -> f32 {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            ((self.0 >> 40) as f32 / (1u64 << 24) as f32) * 2.0 - 1.0
        }
    }

    /// `pause` of faint noise, `speech` seconds of `voice` in syllables at
    /// `rate`, `pause` again.
    fn utterance(
        pause: f32,
        speech: f32,
        rate: f32,
        voice: impl Fn(usize, &mut Noise) -> f32,
    ) -> Vec<i16> {
        let mut noise = Noise(7);
        let p = (pause * SECOND as f32) as usize;
        let s = (speech * SECOND as f32) as usize;
        (0..2 * p + s)
            .map(|i| {
                let hiss = 0.001 * noise.next();
                let v = if (p..p + s).contains(&i) {
                    let t = (i - p) as f32 / SECOND as f32;
                    let syllable = (std::f32::consts::PI * rate * t).sin().abs();
                    0.3 * syllable * voice(i, &mut noise)
                } else {
                    0.0
                };
                ((hiss + v) * 32_767.0) as i16
            })
            .collect()
    }

    fn hummed(i: usize, _: &mut Noise) -> f32 {
        let t = i as f32 / SECOND as f32;
        (1..=10)
            .map(|k| (std::f32::consts::TAU * 150.0 * k as f32 * t).sin() / k as f32)
            .sum::<f32>()
            / 2.0
    }

    fn whispered(_: usize, n: &mut Noise) -> f32 {
        n.next()
    }

    #[test]
    fn spoken_and_whispered_speech_differ_in_pitch_and_tilt() {
        let spoken = analyze(&utterance(0.4, 2.0, 4.0, hummed));
        let whisper = analyze(&utterance(0.4, 2.0, 4.0, whispered));
        assert!(spoken.voiced_pct > 70.0, "{spoken:?}");
        assert!(whisper.voiced_pct < 10.0, "{whisper:?}");
        assert!(
            whisper.tilt_db > spoken.tilt_db + 15.0,
            "{spoken:?} {whisper:?}"
        );
        assert!((1_500..=2_000).contains(&spoken.speech_ms), "{spoken:?}");
    }

    #[test]
    fn noise_snr_and_rate_are_measured() {
        let f = analyze(&utterance(0.4, 2.0, 4.0, hummed));
        assert!((-70.0..-55.0).contains(&f.noise_db), "{f:?}");
        assert!(f.snr_db > 40.0, "{f:?}");
        assert!((3.0..=5.0).contains(&f.rate), "{f:?}");
        let fast = analyze(&utterance(0.4, 2.0, 6.0, hummed));
        assert!(fast.rate > f.rate + 1.0, "{fast:?}");
    }

    #[test]
    fn silence_has_no_speech() {
        let f = analyze(&utterance(1.0, 0.0, 4.0, hummed));
        assert_eq!((f.speech_ms, f.voiced_pct, f.rate), (0, 0.0, 0.0));
        assert_eq!(analyze(&[]).speech_ms, 0);
    }

    fn medians() -> Medians {
        Medians {
            tilt_db: Some(-25.0),
            rate: Some(4.0),
        }
    }

    fn normal() -> Features {
        Features {
            speech_ms: 1_500,
            voiced_pct: 60.0,
            tilt_db: -24.0,
            noise_db: -70.0,
            snr_db: 40.0,
            rate: 4.0,
        }
    }

    #[test]
    fn normal_speech_changes_nothing() {
        assert_eq!(judge(ON, &normal(), &medians()), Style::default());
    }

    #[test]
    fn a_whisper_needs_few_voiced_frames_and_a_raised_tilt() {
        let whisper = Features {
            voiced_pct: 5.0,
            tilt_db: -10.0,
            ..normal()
        };
        assert!(judge(ON, &whisper, &medians()).whisper);
        let flat = Features {
            tilt_db: -20.0,
            ..whisper
        };
        assert!(!judge(ON, &flat, &medians()).whisper);
        assert!(!judge(ON, &whisper, &Medians::default()).whisper);
        let off = UserVoice {
            whisper: false,
            ..ON
        };
        assert!(!judge(off, &whisper, &medians()).whisper);
    }

    #[test]
    fn noise_asks_for_a_short_answer() {
        let loud = Features {
            noise_db: -30.0,
            snr_db: 20.0,
            ..normal()
        };
        let style = judge(ON, &loud, &medians());
        assert_eq!(style.hints().collect::<Vec<_>>(), [NOISY_HINT]);
    }

    #[test]
    fn the_reply_follows_the_tempo_within_bounds() {
        let at = |rate| Features { rate, ..normal() };
        let fast = judge(ON, &at(6.0), &medians());
        assert_eq!(fast.speed, Some(f64::from(SPEED_MAX)));
        assert_eq!(fast.hints().collect::<Vec<_>>(), [FAST_HINT]);
        let slow = judge(ON, &at(3.4), &medians());
        assert!((slow.speed.unwrap() - 0.925).abs() < 1e-3 && !slow.fast);
        assert_eq!(judge(ON, &at(6.0), &Medians::default()).speed, None);
    }

    #[test]
    fn odd_or_tiny_transcripts_are_unsure() {
        assert!(unsure("а?") && unsure("Thank you.") && unsure(""));
        assert!(!unsure("Включи свет"));
    }

    #[test]
    fn the_baseline_learns_normal_speech_only_and_survives_a_restart() {
        let dir = temp_dir("tone");
        let path = dir.join("voice.json");
        let t = Tracker::load(path.clone());
        for i in 0..MIN_BASELINE {
            assert_eq!(t.medians(), Medians::default());
            let f = Features {
                tilt_db: -20.0 - i as f32,
                ..normal()
            };
            t.learn(&f).unwrap();
        }
        let whisper = Features {
            voiced_pct: 3.0,
            tilt_db: 0.0,
            ..normal()
        };
        t.learn(&whisper).unwrap();
        let again = Tracker::load(path).medians();
        assert_eq!((again.tilt_db, again.rate), (Some(-22.0), Some(4.0)));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
