//! What the user's voice says beyond the words: how long and how voiced the
//! utterance is, its spectral tilt, the noise around it and the speech rate.
//!
//! The level of `vqe_0` depends on distance and the speaker's own processing,
//! so whisper and tempo are judged against a running median of the user's
//! normal speech rather than against absolute values.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use serde::{Deserialize, Serialize};

/// Analysis rate: enough for the 2–6 kHz band, a third of the decoding cost of 48 kHz.
pub const RATE: u32 = 16_000;
const FRAME: usize = 320;
const FRAME_MS: u32 = 20;
/// Pitch is searched at half the rate, on the 0.1–1 kHz band only.
const PITCH_DECIMATION: usize = 2;
const PITCH_WINDOW: usize = 2 * FRAME / PITCH_DECIMATION;
const MIN_PITCH_HZ: usize = 70;
const MAX_PITCH_HZ: usize = 400;
const VOICED_CORRELATION: f32 = 0.55;
/// Speech is this far above the quietest frames, or a third of the way to the loudest.
const SPEECH_MARGIN_DB: f32 = 6.0;
const SPEECH_SHARE_OF_RANGE: f32 = 0.3;
const FLOOR_PERCENTILE: f32 = 0.1;
const PEAK_PERCENTILE: f32 = 0.95;
/// A syllable is a rise and a fall of the vowel band by this much.
const SYLLABLE_PROMINENCE_DB: f32 = 3.0;
const SILENCE_DB: f32 = -120.0;

/// Utterances the running medians are taken over.
const BASELINE_LEN: usize = 50;
/// Medians from fewer utterances than this are not trusted.
const MIN_BASELINE: usize = 5;
/// Only clearly spoken utterances this long teach the baseline.
const MIN_LEARN_SPEECH_MS: u32 = 500;
const RECENT_LEN: usize = 20;
const SPEED_MIN: f32 = 0.9;
const SPEED_MAX: f32 = 1.15;
/// The reply follows the user's tempo half way.
const SPEED_FOLLOW: f32 = 0.5;
const SPEED_DEAD_BAND: f32 = 0.02;
const KEEP_AUDIO: usize = 30;

pub const NOISY_HINT: &str = "Вокруг шумно: ответь одной короткой фразой.";
pub const FAST_HINT: &str = "Пользователь говорит быстро: ответь коротко и по делу.";
pub const REASK: &str = "Не расслышала, повторите?";

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct Features {
    pub dur_ms: u32,
    pub speech_ms: u32,
    /// Share of speech frames with a pitch, percent.
    pub voiced_pct: f32,
    /// Energy of 2–6 kHz over 0.1–1 kHz in speech, dB; whispering raises it.
    pub tilt_db: f32,
    /// The louder of the pauses before and after speech, dBFS.
    pub noise_db: f32,
    pub snr_db: f32,
    /// Syllable-like peaks per second of speech.
    pub rate: f32,
}

/// Measures 16 kHz mono `pcm`.
pub fn analyze(pcm: &[i16]) -> Features {
    let x: Vec<f32> = pcm.iter().map(|s| f32::from(*s) / 32_768.0).collect();
    let full = Biquad::highpass(80.0).run(&x);
    let low = Biquad::lowpass(1_000.0).run(&Biquad::highpass(100.0).run(&x));
    let high = Biquad::lowpass(6_000.0).run(&Biquad::highpass(2_000.0).run(&x));
    let frames = x.len() / FRAME;
    let dur_ms = u32::try_from(x.len() * 1_000 / RATE as usize).unwrap_or(u32::MAX);
    let energy = |s: &[f32], i: usize| mean_square(&s[i * FRAME..(i + 1) * FRAME]);
    let full_e: Vec<f32> = (0..frames).map(|i| energy(&full, i)).collect();
    let low_e: Vec<f32> = (0..frames).map(|i| energy(&low, i)).collect();
    let high_e: Vec<f32> = (0..frames).map(|i| energy(&high, i)).collect();
    let level: Vec<f32> = full_e.iter().map(|e| db(*e)).collect();
    let floor = percentile(&level, FLOOR_PERCENTILE);
    let peak = percentile(&level, PEAK_PERCENTILE);
    let threshold = floor + SPEECH_MARGIN_DB.max(SPEECH_SHARE_OF_RANGE * (peak - floor));
    let speech: Vec<bool> = level.iter().map(|l| *l > threshold).collect();
    let (Some(first), Some(last)) = (
        speech.iter().position(|s| *s),
        speech.iter().rposition(|s| *s),
    ) else {
        return Features {
            dur_ms,
            noise_db: floor,
            ..Features::default()
        };
    };
    let in_speech = |e: &[f32]| -> f32 {
        e.iter()
            .zip(&speech)
            .filter(|(_, s)| **s)
            .map(|(e, _)| e)
            .sum()
    };
    let spoken = speech.iter().filter(|s| **s).count();
    let pause = |range: &[f32]| (!range.is_empty()).then(|| db(mean(range)));
    let noise_db = match (pause(&full_e[..first]), pause(&full_e[last + 1..])) {
        (Some(a), Some(b)) => a.max(b),
        (Some(a), None) | (None, Some(a)) => a,
        (None, None) => floor,
    };
    let speech_db = db(in_speech(&full_e) / spoken as f32);
    let decimated: Vec<f32> = low.iter().step_by(PITCH_DECIMATION).copied().collect();
    let voiced = (0..frames)
        .filter(|i| speech[*i] && voiced_at(&decimated, i * FRAME / PITCH_DECIMATION))
        .count();
    let vowel_band: Vec<f32> = low_e[first..=last]
        .iter()
        .zip(&speech[first..=last])
        .map(|(e, s)| if *s { db(*e) } else { floor.min(db(*e)) })
        .collect();
    let span_s = (last - first + 1) as f32 * FRAME_MS as f32 / 1_000.0;
    Features {
        dur_ms,
        speech_ms: u32::try_from(spoken).unwrap_or(u32::MAX) * FRAME_MS,
        voiced_pct: 100.0 * voiced as f32 / spoken as f32,
        tilt_db: db(in_speech(&high_e)) - db(in_speech(&low_e)),
        noise_db,
        snr_db: speech_db - noise_db,
        rate: syllables(&smooth(&vowel_band)) as f32 / span_s,
    }
}

/// Whether the window at `start` has a pitch between 70 and 400 Hz.
fn voiced_at(y: &[f32], start: usize) -> bool {
    let rate = RATE as usize / PITCH_DECIMATION;
    let Some(w) = y.get(start..(start + PITCH_WINDOW).min(y.len())) else {
        return false;
    };
    let best = (rate / MAX_PITCH_HZ..=rate / MIN_PITCH_HZ)
        .filter(|lag| *lag < w.len())
        .map(|lag| {
            let (a, b) = (&w[..w.len() - lag], &w[lag..]);
            let cross: f32 = a.iter().zip(b).map(|(p, q)| p * q).sum();
            let power: f32 =
                a.iter().map(|p| p * p).sum::<f32>() * b.iter().map(|q| q * q).sum::<f32>();
            if power > 0.0 {
                cross / power.sqrt()
            } else {
                0.0
            }
        })
        .fold(0.0, f32::max);
    best >= VOICED_CORRELATION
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

fn mean(v: &[f32]) -> f32 {
    v.iter().sum::<f32>() / v.len().max(1) as f32
}

fn mean_square(v: &[f32]) -> f32 {
    v.iter().map(|s| s * s).sum::<f32>() / v.len().max(1) as f32
}

pub(crate) fn db(power: f32) -> f32 {
    if power > 0.0 {
        (10.0 * power.log10()).max(SILENCE_DB)
    } else {
        SILENCE_DB
    }
}

pub(crate) fn percentile(v: &[f32], p: f32) -> f32 {
    let mut sorted = v.to_vec();
    sorted.sort_by(f32::total_cmp);
    let i = ((sorted.len().saturating_sub(1)) as f32 * p).round() as usize;
    sorted.get(i).copied().unwrap_or(SILENCE_DB)
}

fn median(v: &VecDeque<f32>) -> Option<f32> {
    (v.len() >= MIN_BASELINE).then(|| {
        let v: Vec<f32> = v.iter().copied().collect();
        percentile(&v, 0.5)
    })
}

/// Second-order section, RBJ cookbook, Q = 1/√2.
struct Biquad {
    b: [f32; 3],
    a: [f32; 2],
}

impl Biquad {
    fn new(hz: f32, high: bool) -> Self {
        let w = std::f32::consts::TAU * hz / RATE as f32;
        let (sin, cos) = w.sin_cos();
        let alpha = sin / std::f32::consts::SQRT_2;
        let a0 = 1.0 + alpha;
        let (b0, b1) = if high {
            ((1.0 + cos) / 2.0, -(1.0 + cos))
        } else {
            ((1.0 - cos) / 2.0, 1.0 - cos)
        };
        Self {
            b: [b0 / a0, b1 / a0, b0 / a0],
            a: [-2.0 * cos / a0, (1.0 - alpha) / a0],
        }
    }

    fn lowpass(hz: f32) -> Self {
        Self::new(hz, false)
    }

    fn highpass(hz: f32) -> Self {
        Self::new(hz, true)
    }

    fn run(&self, x: &[f32]) -> Vec<f32> {
        let (mut x1, mut x2, mut y1, mut y2) = (0.0, 0.0, 0.0, 0.0);
        x.iter()
            .map(|&x0| {
                let y0 = self.b[0] * x0 + self.b[1] * x1 + self.b[2] * x2
                    - self.a[0] * y1
                    - self.a[1] * y2;
                (x2, x1, y2, y1) = (x1, x0, y1, y0);
                y0
            })
            .collect()
    }
}

/// How a feature acts on requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Off,
    /// Only noted in the log, to calibrate before it acts.
    Log,
    On,
}

/// The `user_voice` config section.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    pub whisper: Mode,
    /// The false-trigger filter.
    pub filter: Mode,
    pub noise: Mode,
    pub rate: Mode,
    /// Whisper all night while night mode is on.
    pub whisper_at_night: bool,
    /// Loudness of whispered replies, percent of normal.
    pub whisper_gain_percent: u8,
    /// Logs every utterance's measurements.
    pub calibration: bool,
    /// While calibrating, keeps the last utterances as Ogg in `debug/`.
    pub save_audio: bool,
    pub whisper_voiced_pct: f32,
    /// How far above the user's median tilt a whisper is.
    pub whisper_tilt_db: f32,
    pub min_dur_ms: u32,
    pub min_speech_ms: u32,
    pub min_voiced_pct: f32,
    pub max_noise_db: f32,
    pub min_snr_db: f32,
    /// Speech rate over the user's median that counts as fast.
    pub fast_rate: f32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            whisper: Mode::Log,
            filter: Mode::Log,
            noise: Mode::On,
            rate: Mode::On,
            whisper_at_night: false,
            whisper_gain_percent: 70,
            calibration: false,
            save_audio: false,
            whisper_voiced_pct: 20.0,
            whisper_tilt_db: 8.0,
            min_dur_ms: 300,
            min_speech_ms: 150,
            min_voiced_pct: 1.0,
            max_noise_db: -45.0,
            min_snr_db: 10.0,
            fast_rate: 1.25,
        }
    }
}

impl Settings {
    pub fn validate(&self) -> Result<(), String> {
        if !(1..=100).contains(&self.whisper_gain_percent) {
            return Err("user_voice: whisper_gain_percent must be 1 to 100".into());
        }
        let numbers = [
            self.whisper_voiced_pct,
            self.whisper_tilt_db,
            self.min_voiced_pct,
            self.max_noise_db,
            self.min_snr_db,
            self.fast_rate,
        ];
        if numbers.iter().any(|n| !n.is_finite()) || self.fast_rate <= 0.0 {
            return Err("user_voice: thresholds must be numbers, fast_rate above 0".into());
        }
        Ok(())
    }

    pub fn whisper_gain(&self) -> f32 {
        f32::from(self.whisper_gain_percent) / 100.0
    }
}

/// The user's normal speech, as running medians.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize)]
pub struct Medians {
    pub tilt_db: Option<f32>,
    pub rate: Option<f32>,
}

/// What to do with one request.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Verdict {
    pub whisper: bool,
    /// Why the request is dropped unanswered.
    pub drop: Option<&'static str>,
    pub noisy: bool,
    pub fast: bool,
    pub speed: Option<f32>,
    /// What was found, including what only the log hears of.
    pub notes: Vec<String>,
}

/// How to answer one request.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Style {
    pub whisper: bool,
    /// Multiplies the voice's own speed.
    pub speed: Option<f32>,
    /// Added to the user's message, not kept in the history.
    pub hints: Vec<&'static str>,
}

impl Verdict {
    pub fn style(&self) -> Style {
        let hints = [(self.noisy, NOISY_HINT), (self.fast, FAST_HINT)];
        Style {
            whisper: self.whisper,
            speed: self.speed,
            hints: hints
                .iter()
                .filter(|(on, _)| *on)
                .map(|(_, h)| *h)
                .collect(),
        }
    }
}

/// Whether a finding acts, noting it either way.
fn gate(mode: Mode, found: bool, note: String, notes: &mut Vec<String>) -> bool {
    match (found, mode) {
        (false, _) | (true, Mode::Off) => false,
        (true, Mode::Log) => {
            notes.push(format!("{note} (log only)"));
            false
        }
        (true, Mode::On) => {
            notes.push(note);
            true
        }
    }
}

pub fn judge(s: &Settings, f: &Features, m: &Medians) -> Verdict {
    let mut v = Verdict::default();
    let tilted = m
        .tilt_db
        .is_some_and(|t| f.tilt_db >= t + s.whisper_tilt_db);
    let whispered = tilted && f.voiced_pct < s.whisper_voiced_pct;
    v.whisper = gate(s.whisper, whispered, "whisper".into(), &mut v.notes);
    // A whisper has few voiced frames too; without a baseline it cannot be told apart.
    let unvoiced = f.voiced_pct < s.min_voiced_pct && m.tilt_db.is_some() && !tilted;
    let reason = if f.dur_ms < s.min_dur_ms {
        Some("too short")
    } else if f.speech_ms < s.min_speech_ms {
        Some("little speech")
    } else if unvoiced {
        Some("unvoiced")
    } else {
        None
    };
    if let Some(r) = reason
        && gate(s.filter, true, format!("drop: {r}"), &mut v.notes)
    {
        v.drop = Some(r);
    }
    let noisy = f.speech_ms > 0 && (f.noise_db > s.max_noise_db || f.snr_db < s.min_snr_db);
    v.noisy = gate(s.noise, noisy, "noisy".into(), &mut v.notes);
    if let Some(median) = m.rate.filter(|r| *r > 0.0)
        && f.rate > 0.0
    {
        let ratio = f.rate / median;
        let speed = (1.0 + (ratio - 1.0) * SPEED_FOLLOW).clamp(SPEED_MIN, SPEED_MAX);
        let changed = (speed - 1.0).abs() > SPEED_DEAD_BAND;
        if gate(s.rate, changed, format!("speed {speed:.2}"), &mut v.notes) {
            v.speed = Some(speed);
        }
        v.fast = gate(s.rate, ratio >= s.fast_rate, "fast".into(), &mut v.notes);
    }
    v
}

/// Whether `f` is the user's normal speech, to learn the medians from.
fn typical(s: &Settings, f: &Features) -> bool {
    f.speech_ms >= MIN_LEARN_SPEECH_MS && f.voiced_pct >= s.whisper_voiced_pct
}

/// Whether recognition of `text` looks unreliable: next to nothing, or no
/// Russian letters at all, as recognizers make up from noise.
pub fn unsure(text: &str) -> bool {
    let letters = text.chars().filter(|c| c.is_alphabetic()).count();
    let russian = text
        .chars()
        .any(|c| matches!(c, 'а'..='я' | 'А'..='Я' | 'ё' | 'Ё'));
    letters < 4 || !russian
}

/// One utterance as measured, for the panel.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Heard {
    pub request_id: String,
    pub at: String,
    #[serde(flatten)]
    pub features: Features,
    pub took_ms: u64,
    pub notes: Vec<String>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Baseline {
    tilt_db: VecDeque<f32>,
    rate: VecDeque<f32>,
}

#[derive(Default)]
struct State {
    baseline: Baseline,
    recent: VecDeque<Heard>,
}

/// The user's medians, kept on disk across restarts, and the last
/// utterances measured.
pub struct Tracker {
    path: PathBuf,
    state: Mutex<State>,
}

impl Tracker {
    pub fn load(path: PathBuf) -> Self {
        let baseline = std::fs::read(&path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        Self {
            path,
            state: Mutex::new(State {
                baseline,
                recent: VecDeque::new(),
            }),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn medians(&self) -> Medians {
        let state = self.state();
        Medians {
            tilt_db: median(&state.baseline.tilt_db),
            rate: median(&state.baseline.rate),
        }
    }

    /// Adds normal speech to the medians and saves them.
    pub fn learn(&self, s: &Settings, f: &Features) -> std::io::Result<()> {
        if !typical(s, f) {
            return Ok(());
        }
        let json = {
            let mut state = self.state();
            let b = &mut state.baseline;
            for (list, value) in [(&mut b.tilt_db, f.tilt_db), (&mut b.rate, f.rate)] {
                list.push_back(value);
                if list.len() > BASELINE_LEN {
                    list.pop_front();
                }
            }
            serde_json::to_vec(b).map_err(std::io::Error::other)?
        };
        std::fs::write(&self.path, json)
    }

    pub fn record(&self, heard: Heard) {
        let mut state = self.state();
        state.recent.push_front(heard);
        state.recent.truncate(RECENT_LEN);
    }

    pub fn status(&self) -> serde_json::Value {
        let state = self.state();
        serde_json::json!({
            "recent": state.recent,
            "medians": {
                "tilt_db": median(&state.baseline.tilt_db),
                "rate": median(&state.baseline.rate),
                "samples": state.baseline.tilt_db.len(),
            },
        })
    }
}

/// Saves `ogg` as `<name>.ogg` in `dir`, keeping only the newest files.
pub fn keep_audio(dir: &Path, name: &str, ogg: &[u8]) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let safe: String = name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
        .collect();
    std::fs::write(dir.join(format!("{safe}.ogg")), ogg)?;
    let mut saved: Vec<(std::time::SystemTime, PathBuf)> = std::fs::read_dir(dir)?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "ogg"))
        .filter_map(|p| Some((std::fs::metadata(&p).ok()?.modified().ok()?, p)))
        .collect();
    saved.sort();
    let extra = saved.len().saturating_sub(KEEP_AUDIO);
    for (_, path) in saved.into_iter().take(extra) {
        std::fs::remove_file(path)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECOND: usize = RATE as usize;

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

    /// `pause` of faint noise, `speech` seconds of `voice` in syllables at `rate`, `pause` again.
    fn utterance(
        pause: f32,
        speech: f32,
        rate: f32,
        voice: impl Fn(usize, &mut Noise) -> f32,
    ) -> Vec<i16> {
        let mut noise = Noise(7);
        let (p, s) = (
            (pause * SECOND as f32) as usize,
            (speech * SECOND as f32) as usize,
        );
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

    fn voiced(i: usize, _: &mut Noise) -> f32 {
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
        let spoken = analyze(&utterance(0.4, 2.0, 4.0, voiced));
        let whisper = analyze(&utterance(0.4, 2.0, 4.0, whispered));
        assert!(spoken.voiced_pct > 70.0, "{spoken:?}");
        assert!(whisper.voiced_pct < 10.0, "{whisper:?}");
        assert!(
            whisper.tilt_db > spoken.tilt_db + 15.0,
            "{spoken:?} {whisper:?}"
        );
        assert!((2_700..=2_900).contains(&spoken.dur_ms));
        assert!((1_500..=2_000).contains(&spoken.speech_ms), "{spoken:?}");
    }

    #[test]
    fn noise_snr_and_rate_are_measured() {
        let f = analyze(&utterance(0.4, 2.0, 4.0, voiced));
        assert!((-70.0..-55.0).contains(&f.noise_db), "{f:?}");
        assert!(f.snr_db > 40.0, "{f:?}");
        assert!((3.0..=5.0).contains(&f.rate), "{f:?}");
        let fast = analyze(&utterance(0.4, 2.0, 6.0, voiced));
        assert!(fast.rate > f.rate + 1.0, "{fast:?}");
    }

    #[test]
    fn silence_has_no_speech() {
        let f = analyze(&utterance(1.0, 0.0, 4.0, voiced));
        assert_eq!((f.speech_ms, f.voiced_pct, f.rate), (0, 0.0, 0.0));
        assert_eq!(analyze(&[]).dur_ms, 0);
    }

    #[test]
    #[cfg_attr(
        debug_assertions,
        ignore = "timing means something only in a release build"
    )]
    fn five_seconds_take_little_time() {
        let pcm = utterance(0.5, 4.0, 4.0, voiced);
        let started = std::time::Instant::now();
        analyze(&pcm);
        let took = started.elapsed();
        println!("analysis of 5 s: {took:?}");
        assert!(took < std::time::Duration::from_millis(500));
    }

    fn medians() -> Medians {
        Medians {
            tilt_db: Some(-25.0),
            rate: Some(4.0),
        }
    }

    fn normal() -> Features {
        Features {
            dur_ms: 2_000,
            speech_ms: 1_500,
            voiced_pct: 60.0,
            tilt_db: -24.0,
            noise_db: -70.0,
            snr_db: 40.0,
            rate: 4.0,
        }
    }

    fn on() -> Settings {
        Settings {
            whisper: Mode::On,
            filter: Mode::On,
            ..Settings::default()
        }
    }

    #[test]
    fn normal_speech_changes_nothing() {
        assert_eq!(judge(&on(), &normal(), &medians()), Verdict::default());
    }

    #[test]
    fn a_whisper_needs_few_voiced_frames_and_a_raised_tilt() {
        let whisper = Features {
            voiced_pct: 5.0,
            tilt_db: -10.0,
            ..normal()
        };
        let v = judge(&on(), &whisper, &medians());
        assert!(v.whisper && v.drop.is_none(), "{v:?}");
        let flat = Features {
            tilt_db: -20.0,
            ..whisper
        };
        assert!(!judge(&on(), &flat, &medians()).whisper);
        assert!(!judge(&on(), &whisper, &Medians::default()).whisper);
        let logged = judge(&Settings::default(), &whisper, &medians());
        assert!(!logged.whisper);
        assert_eq!(logged.notes, ["whisper (log only)"]);
    }

    #[test]
    fn false_triggers_are_dropped_only_when_on() {
        let short = Features {
            dur_ms: 200,
            ..normal()
        };
        assert_eq!(judge(&on(), &short, &medians()).drop, Some("too short"));
        let mumble = Features {
            speech_ms: 60,
            ..normal()
        };
        assert_eq!(
            judge(&on(), &mumble, &medians()).drop,
            Some("little speech")
        );
        let hiss = Features {
            voiced_pct: 0.0,
            ..normal()
        };
        assert_eq!(judge(&on(), &hiss, &medians()).drop, Some("unvoiced"));
        assert_eq!(judge(&on(), &hiss, &Medians::default()).drop, None);
        let logged = judge(&Settings::default(), &short, &medians());
        assert_eq!(logged.drop, None);
        assert_eq!(logged.notes, ["drop: too short (log only)"]);
    }

    #[test]
    fn noise_asks_for_a_short_answer() {
        let loud = Features {
            noise_db: -30.0,
            snr_db: 20.0,
            ..normal()
        };
        let style = judge(&on(), &loud, &medians()).style();
        assert_eq!(style.hints, [NOISY_HINT]);
    }

    #[test]
    fn the_reply_follows_the_tempo_within_bounds() {
        let fast = Features {
            rate: 6.0,
            ..normal()
        };
        let v = judge(&on(), &fast, &medians());
        assert_eq!(v.speed, Some(SPEED_MAX));
        assert!(v.fast);
        assert_eq!(v.style().hints, [FAST_HINT]);
        let slow = Features {
            rate: 3.4,
            ..normal()
        };
        let v = judge(&on(), &slow, &medians());
        assert!((v.speed.unwrap() - 0.925).abs() < 1e-3 && !v.fast, "{v:?}");
        assert_eq!(judge(&on(), &fast, &Medians::default()).speed, None);
    }

    #[test]
    fn odd_or_tiny_transcripts_are_unsure() {
        assert!(unsure("а?") && unsure("Thank you.") && unsure(""));
        assert!(!unsure("Включи свет"));
    }

    #[test]
    fn the_baseline_learns_normal_speech_only_and_survives_a_restart() {
        let path =
            std::env::temp_dir().join(format!("stationd-voice-{}.json", uuid::Uuid::new_v4()));
        let s = Settings::default();
        let t = Tracker::load(path.clone());
        for i in 0..MIN_BASELINE {
            assert_eq!(t.medians(), Medians::default());
            let f = Features {
                tilt_db: -20.0 - i as f32,
                ..normal()
            };
            t.learn(&s, &f).unwrap();
        }
        let whisper = Features {
            voiced_pct: 3.0,
            tilt_db: 0.0,
            ..normal()
        };
        t.learn(&s, &whisper).unwrap();
        let again = Tracker::load(path.clone());
        assert_eq!(again.medians().tilt_db, Some(-22.0));
        assert_eq!(again.medians().rate, Some(4.0));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn saved_audio_is_bounded() {
        let dir = std::env::temp_dir().join(format!("stationd-debug-{}", uuid::Uuid::new_v4()));
        for i in 0..KEEP_AUDIO + 3 {
            keep_audio(&dir, &format!("r{i}/../x"), b"OggS").unwrap();
        }
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), KEEP_AUDIO);
        assert!(!dir.join("..").join("x.ogg").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
