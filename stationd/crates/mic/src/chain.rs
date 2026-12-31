//! What the speaker's library did with a preset: frames of microphones and
//! references in, 16 kHz mono without the echo out.

use std::collections::VecDeque;
use std::f64::consts::PI;

use stationd_core::MIC_RATE;
use stationd_helpers::dsp::bessel_i0;
use stationd_helpers::journal::log;

use crate::aec::{Aec, BLOCK};
use crate::chebyshev::Chebyshev16;
use crate::health::HealthiestMic;
use crate::high_pass::HighPass;
use crate::presets::Preset;

const KAISER_BETA: f64 = 5.65;
/// A microphone this far from the others in power, 10 dB, is left out...
const ODD_LEVEL: f32 = 10.0;
/// ...and taken back within 7 dB: a level near the edge does not switch
/// the echo path back and forth.
const BACK_LEVEL: f32 = 5.0;
/// Per block of 16 ms: the levels follow about a second.
const LEVEL_RATE: f32 = 0.02;

enum Decimator {
    Fir(Vec<f32>),
    Chebyshev(Vec<Chebyshev16>),
}

enum MicSelector {
    Average {
        level: Vec<f32>,
        /// `level` in order, kept to not allocate it for every chunk.
        sorted: Vec<f32>,
        in_use: Vec<bool>,
    },
    Healthiest(HealthiestMic),
}

pub struct Chain {
    preset: &'static Preset,
    decimator: Decimator,
    /// The selected (or mean) microphone, then the references.
    input: Vec<Vec<f32>>,
    /// The same at 16 kHz, short of a block.
    pending: Vec<Vec<f32>>,
    /// Static hardware alignment delay (`hwStaticShift`) on each reference at 16 kHz.
    ref_delay: Vec<VecDeque<f32>>,
    /// One per filtered signal, the microphones first.
    high_pass: Vec<HighPass>,
    selector: MicSelector,
    aec: Aec,
}

impl Chain {
    pub fn new(preset: &'static Preset) -> Self {
        let signals = 1 + preset.refs();
        let filtered = if preset.library_dsp { signals } else { 1 };
        let decimator = if preset.chebyshev_decimate && preset.factor() > 1 {
            Decimator::Chebyshev(
                (0..signals)
                    .map(|_| Chebyshev16::decimation(preset.factor()))
                    .collect(),
            )
        } else {
            Decimator::Fir(low_pass(preset.factor()))
        };
        let selector = match preset.default_omni_mic {
            Some(default_mic) => {
                MicSelector::Healthiest(HealthiestMic::new(preset.mics, default_mic))
            }
            None => MicSelector::Average {
                level: vec![0.0; preset.mics],
                sorted: vec![0.0; preset.mics],
                in_use: vec![true; preset.mics],
            },
        };
        let ref_delay = (0..preset.refs())
            .map(|_| VecDeque::from(vec![0.0; preset.hw_static_shift]))
            .collect();
        Self {
            preset,
            decimator,
            input: vec![Vec::new(); signals],
            pending: vec![Vec::new(); signals],
            ref_delay,
            high_pass: (0..filtered).map(|_| HighPass::new(preset)).collect(),
            selector,
            aec: Aec::new(preset),
        }
    }

    /// The frames to push at once: a block of the output.
    pub fn frames(&self) -> usize {
        BLOCK * self.preset.factor()
    }

    /// Takes interleaved frames and appends the blocks they complete. When
    /// `raw` is `Some`, also appends the corresponding 16 kHz pre-HPF/pre-AEC
    /// selected microphone blocks (`raw-mic`).
    pub fn push(&mut self, pcm: &[i16], out: &mut Vec<i16>, mut raw: Option<&mut Vec<i16>>) {
        self.pick_microphones(pcm);
        self.mix(pcm);
        self.decimate();
        while self.pending[0].len() >= BLOCK {
            self.block(out, raw.as_deref_mut());
        }
    }

    /// Updates microphone selection (healthiest single mic for presets with
    /// `default_omni_mic`, otherwise variance-based outlier exclusion).
    fn pick_microphones(&mut self, pcm: &[i16]) {
        let channels = self.preset.channels();
        match &mut self.selector {
            MicSelector::Healthiest(chooser) => {
                if chooser.update(pcm, channels) {
                    self.aec = Aec::new(self.preset);
                }
            }
            MicSelector::Average {
                level,
                sorted,
                in_use,
            } => {
                let frames = || pcm.chunks_exact(channels);
                let n = frames().len() as f64;
                if n == 0.0 {
                    return;
                }
                for (c, lvl) in level.iter_mut().enumerate() {
                    let (sum, squares) = frames().fold((0.0, 0.0), |(sum, squares), f| {
                        let v = f64::from(f[c]);
                        (sum + v, squares + v * v)
                    });
                    // The variance: the DC offsets of the microphones differ.
                    let power = (squares / n - (sum / n).powi(2)).max(0.0) as f32;
                    *lvl += LEVEL_RATE * (power - *lvl);
                }
                sorted.copy_from_slice(level);
                sorted.sort_unstable_by(f32::total_cmp);
                let count = sorted.len();
                let mut median = (sorted[(count - 1) / 2] + sorted[count / 2]) / 2.0;
                if median == 0.0 {
                    let live: Vec<f32> = sorted.iter().copied().filter(|&l| l > 0.0).collect();
                    if !live.is_empty() {
                        let m = live.len();
                        median = (live[(m - 1) / 2] + live[m / 2]) / 2.0;
                    }
                }
                let mut changed = false;
                for (used, &lvl) in in_use.iter_mut().zip(level.iter()) {
                    let limit = if *used { ODD_LEVEL } else { BACK_LEVEL };
                    let near = lvl <= limit * median && limit * lvl >= median;
                    changed |= near != *used;
                    *used = near;
                }
                if changed {
                    self.aec = Aec::new(self.preset);
                    log(format_args!("capture: microphones in use: {in_use:?}"));
                }
            }
        }
    }

    fn mix(&mut self, pcm: &[i16]) {
        let start = self.input[0].len();
        let end = start + pcm.len() / self.preset.channels();
        for signal in &mut self.input {
            signal.resize(end, 0.0);
        }
        let sample = |s: &i16| f32::from(*s) / 32768.0;
        match &self.selector {
            MicSelector::Healthiest(chooser) => {
                let picked = chooser.selected();
                for (n, frame) in (start..).zip(pcm.chunks_exact(self.preset.channels())) {
                    let (mics, speakers) = frame.split_at(self.preset.mics);
                    self.input[0][n] = sample(&mics[picked]);
                    for (s, group) in speakers.iter().zip(self.preset.speakers) {
                        if let Ok(group) = usize::try_from(*group) {
                            self.input[1 + group][n] += sample(s);
                        }
                    }
                }
            }
            MicSelector::Average { in_use, .. } => {
                let used = in_use.iter().filter(|u| **u).count().max(1);
                let share = 1.0 / used as f32;
                for (n, frame) in (start..).zip(pcm.chunks_exact(self.preset.channels())) {
                    let (mics, speakers) = frame.split_at(self.preset.mics);
                    let active = mics.iter().zip(in_use).filter(|(_, used)| **used);
                    self.input[0][n] = active.map(|(s, _)| sample(s)).sum::<f32>() * share;
                    for (s, group) in speakers.iter().zip(self.preset.speakers) {
                        if let Ok(group) = usize::try_from(*group) {
                            self.input[1 + group][n] += sample(s);
                        }
                    }
                }
            }
        }
    }

    fn decimate(&mut self) {
        let factor = self.preset.factor();
        let shift = self.preset.hw_static_shift;
        match &mut self.decimator {
            Decimator::Fir(fir) => {
                let taps = fir.len();
                let ready = (self.input[0].len() + factor).saturating_sub(taps) / factor;
                for (idx, (signal, pending)) in
                    self.input.iter_mut().zip(&mut self.pending).enumerate()
                {
                    let delay = (idx > 0 && shift > 0).then(|| &mut self.ref_delay[idx - 1]);
                    match delay {
                        Some(ring) => {
                            for n in 0..ready {
                                let span = &signal[n * factor..][..taps];
                                let y = fir.iter().zip(span).map(|(a, b)| a * b).sum::<f32>();
                                ring.push_back(y);
                                pending.push(ring.pop_front().unwrap_or(0.0));
                            }
                        }
                        None => {
                            pending.extend((0..ready).map(|n| {
                                let span = &signal[n * factor..][..taps];
                                fir.iter().zip(span).map(|(a, b)| a * b).sum::<f32>()
                            }));
                        }
                    }
                    signal.drain(..ready * factor);
                }
            }
            Decimator::Chebyshev(filters) => {
                let ready = self.input[0].len() / factor;
                for (idx, ((signal, pending), filter)) in self
                    .input
                    .iter_mut()
                    .zip(&mut self.pending)
                    .zip(filters.iter_mut())
                    .enumerate()
                {
                    let delay = (idx > 0 && shift > 0).then(|| &mut self.ref_delay[idx - 1]);
                    match delay {
                        Some(ring) => {
                            for chunk in signal[..ready * factor].chunks_exact(factor) {
                                let mut y = 0.0;
                                for &x in chunk {
                                    y = filter.run(x);
                                }
                                ring.push_back(y);
                                pending.push(ring.pop_front().unwrap_or(0.0));
                            }
                        }
                        None => {
                            for chunk in signal[..ready * factor].chunks_exact(factor) {
                                let mut y = 0.0;
                                for &x in chunk {
                                    y = filter.run(x);
                                }
                                pending.push(y);
                            }
                        }
                    }
                    signal.drain(..ready * factor);
                }
            }
        }
    }

    fn block(&mut self, out: &mut Vec<i16>, raw: Option<&mut Vec<i16>>) {
        let gain = self.preset.gain;
        if let Some(raw_out) = raw {
            raw_out.extend(
                self.pending[0][..BLOCK]
                    .iter()
                    .map(|&s| (s * gain * 32768.0).round().clamp(-32768.0, 32767.0) as i16),
            );
        }
        for (signal, filter) in self.pending.iter_mut().zip(&mut self.high_pass) {
            for s in &mut signal[..BLOCK] {
                *s = filter.run(*s);
            }
        }
        let clean = self.aec.process(&self.pending);
        out.extend(clean.map(|s| (s * gain * 32768.0).round().clamp(-32768.0, 32767.0) as i16));
        for signal in &mut self.pending {
            signal.drain(..BLOCK);
        }
    }
}

/// Kaiser-windowed sinc, 60 dB down from 8.8 kHz: nothing above 8 kHz
/// folds under 7.2 kHz.
fn low_pass(factor: usize) -> Vec<f32> {
    if factor == 1 {
        return vec![1.0];
    }
    let cutoff = 8000.0 / (factor as f64 * f64::from(MIC_RATE));
    let taps = 36 * factor + 1;
    let mid = (taps - 1) as f64 / 2.0;
    (0..taps)
        .map(|k| {
            let t = k as f64 - mid;
            let sinc = if t == 0.0 {
                2.0 * cutoff
            } else {
                (2.0 * PI * cutoff * t).sin() / (PI * t)
            };
            let window = bessel_i0(KAISER_BETA * (1.0 - (t / mid).powi(2)).sqrt());
            (sinc * window / bessel_i0(KAISER_BETA)) as f32
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: usize = MIC_RATE as usize;

    fn midi() -> &'static Preset {
        Preset::named("cucumber").unwrap()
    }

    fn db(x: &[i16]) -> f32 {
        let power = x.iter().map(|s| f32::from(*s).powi(2)).sum::<f32>() / x.len() as f32;
        10.0 * (power / 32768f32.powi(2) + 1e-20).log10()
    }

    /// A 1 kHz tone on the microphones, each at its own amplitude, with the
    /// speakers silent.
    fn tone(preset: &Preset, seconds: u32, amplitude: &[f32]) -> Vec<i16> {
        (0..seconds * preset.rate)
            .flat_map(|n| {
                let s = (2.0 * PI * 1000.0 * f64::from(n) / f64::from(preset.rate)).sin() as f32;
                (0..preset.channels()).map(move |c| amplitude.get(c).map_or(0, |a| (a * s) as i16))
            })
            .collect()
    }

    fn feed(chain: &mut Chain, pcm: &[i16]) -> Vec<i16> {
        let mut out = Vec::new();
        for chunk in pcm.chunks(chain.frames() * chain.preset.channels()) {
            chain.push(chunk, &mut out, None);
        }
        out
    }

    /// The level of the last two seconds of a tone of four.
    fn level_of(preset: &'static Preset, amplitude: &[f32]) -> f32 {
        let out = feed(&mut Chain::new(preset), &tone(preset, 4, amplitude));
        db(&out[2 * RATE..])
    }

    #[test]
    fn a_block_comes_out_of_every_chunk_but_the_first() {
        let mut chain = Chain::new(midi());
        let mut out = Vec::new();
        for (n, chunk) in tone(midi(), 1, &[100.0; 4])
            .chunks_exact(chain.frames() * midi().channels())
            .enumerate()
        {
            chain.push(chunk, &mut out, None);
            assert_eq!(out.len(), n * BLOCK);
        }
    }

    #[test]
    fn the_odd_microphones_are_left_out() {
        let healthy = level_of(midi(), &[100.0; 4]);
        let dead = level_of(midi(), &[100.0, 100.0, 0.0, 100.0]);
        let loud = level_of(midi(), &[100.0, 2000.0, 100.0, 100.0]);
        assert!((dead - healthy).abs() < 0.5, "a dead one: {dead:.1} dB");
        assert!((loud - healthy).abs() < 0.5, "a loud one: {loud:.1} dB");
        let close = level_of(midi(), &[100.0, 200.0, 100.0, 100.0]);
        assert!(close - healthy > 1.5, "6 dB apart is kept: {close:.1} dB");

        let plum = Preset::named("plum").unwrap();
        let change = level_of(plum, &[0.0, 100.0]) - level_of(plum, &[100.0; 2]);
        assert!(change.abs() < 0.5, "one of two dead: {change:.1} dB");

        let one_alive = level_of(midi(), &[0.0, 0.0, 100.0, 0.0]);
        assert!(
            (one_alive - healthy).abs() < 0.5,
            "one of four alive: {one_alive:.1} dB"
        );
    }

    #[test]
    fn a_microphone_comes_back_only_well_inside_the_edge() {
        let mut chain = Chain::new(midi());
        let mut used_at = |amplitude: f32| {
            feed(
                &mut chain,
                &tone(midi(), 3, &[100.0, amplitude, 100.0, 100.0]),
            );
            match &chain.selector {
                MicSelector::Average { in_use, .. } => in_use[1],
                MicSelector::Healthiest(_) => unreachable!(),
            }
        };
        // 12 dB up: out; 8 dB: still out; 4 dB: back; 8 dB: still in.
        assert!(!used_at(400.0));
        assert!(!used_at(250.0));
        assert!(used_at(160.0));
        assert!(used_at(250.0));
    }

    #[test]
    fn yandexmicro_picks_single_healthiest_mic_without_comb_filtering_and_emits_raw() {
        let lite = Preset::named("yandexmicro").unwrap();
        let mut chain = Chain::new(lite);
        // Feed a 4 kHz tone inverted on mics 0..2 vs mic 3: averaging would
        // cancel 50%+ of the signal, while picking default mic 3 preserves it.
        let pcm: Vec<i16> = (0..2 * lite.rate)
            .flat_map(|n| {
                let s = (2.0 * PI * 4000.0 * f64::from(n) / f64::from(lite.rate)).sin() as f32;
                let a = (2000.0 * s) as i16;
                [-a, -a, -a, a, 0, 0]
            })
            .collect();
        let (mut out, mut raw) = (Vec::new(), Vec::new());
        for chunk in pcm.chunks(chain.frames() * lite.channels()) {
            chain.push(chunk, &mut out, Some(&mut raw));
        }
        assert_eq!(out.len(), raw.len());
        let expected = 20.0 * (2000.0 / 32768.0 / 2f32.sqrt()).log10();
        let got = db(&out[RATE..]);
        assert!(
            (got - expected).abs() < 1.0,
            "got {got:.1} dB, want {expected:.1}"
        );
        let raw_got = db(&raw[RATE..]);
        assert!((raw_got - expected).abs() < 1.0, "raw {raw_got:.1} dB");
    }

    #[test]
    fn yandexmicro_static_shift_aligns_delayed_loopback_echo() {
        let lite = Preset::named("yandexmicro").unwrap();
        assert_eq!(lite.hw_static_shift, 94);
        let mut chain = Chain::new(lite);
        // Generate 6 s of broadband noise on speaker 0, arriving at mic 3
        // delayed by 94 * 3 = 282 samples at 48 kHz (94 samples at 16 kHz).
        let len = 6 * lite.rate as usize;
        let mut state = 12345u64;
        let spk: Vec<i16> = (0..len)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                (((state >> 40) as f32 / (1u64 << 23) as f32 - 1.0) * 6000.0) as i16
            })
            .collect();
        let delay_48k = lite.hw_static_shift * lite.factor() + 15;
        let mut pcm = Vec::with_capacity(len * lite.channels());
        for n in 0..len {
            let echo = if n >= delay_48k {
                spk[n - delay_48k] / 2
            } else {
                0
            };
            pcm.extend_from_slice(&[echo, echo, echo, echo, spk[n], 0]);
        }
        let mut out = Vec::new();
        let mut raw = Vec::new();
        for chunk in pcm.chunks(chain.frames() * lite.channels()) {
            chain.push(chunk, &mut out, Some(&mut raw));
        }
        let tail = 4 * RATE;
        let erle = db(&raw[tail..]) - db(&out[tail..]);
        assert!(erle > 25.0, "yandexmicro aligned ERLE {erle:.1} dB");
    }

    #[test]
    fn every_channel_layout_passes_a_tone_at_its_gain() {
        for preset in Preset::all() {
            let mut out = Vec::new();
            let pcm = tone(preset, 2, &[300.0; 8][..preset.mics]);
            Chain::new(preset).push(&pcm, &mut out, None);
            let expected = 20.0 * (300.0 * preset.gain / 32768.0 / 2f32.sqrt()).log10();
            let level = db(&out[RATE..]);
            assert!(
                (level - expected).abs() < 1.0,
                "{:?}: {level:.1} dB, not {expected:.1}",
                preset.names
            );
        }
    }

    /// Radio at +10 dB on the speaker, 8 s of a recording of Station Midi:
    /// the three signals of the chain after its decimation.
    #[test]
    fn cancels_recorded_music() {
        /// The fixture keeps each signal louder than it is, to use its 16 bits.
        const SCALE: [f32; 3] = [1.0 / 8.0, 1.0 / 4.0, 1.0 / 16.0];
        let samples: Vec<f32> = include_bytes!("fixtures/radio.s16")
            .as_chunks::<2>()
            .0
            .iter()
            .zip(SCALE.iter().cycle())
            .map(|(b, scale)| f32::from(i16::from_le_bytes(*b)) / 32768.0 * scale)
            .collect();
        let lite = Preset {
            speakers: midi().speakers,
            ..*Preset::named("yandexmicro").unwrap()
        };
        for preset in [midi(), &lite] {
            let filtered = if preset.library_dsp { 3 } else { 1 };
            let mut high_pass: Vec<_> = (0..filtered).map(|_| HighPass::new(preset)).collect();
            let mut aec = Aec::new(preset);
            let (mut before, mut after) = (0.0, 0.0);
            for (k, block) in samples.as_chunks::<{ 3 * BLOCK }>().0.iter().enumerate() {
                let mut signals: [Vec<f32>; 3] =
                    std::array::from_fn(|c| block.iter().skip(c).step_by(3).copied().collect());
                for (signal, filter) in signals.iter_mut().zip(&mut high_pass) {
                    signal.iter_mut().for_each(|s| *s = filter.run(*s));
                }
                let out = aec.process(&signals);
                // The room is quiet in the last three seconds.
                if k * BLOCK >= 5 * RATE {
                    before += signals[0].iter().map(|s| s * s).sum::<f32>();
                    after += out.iter().map(|s| s * s).sum::<f32>();
                }
            }
            let erle = 10.0 * (before / after).log10();
            assert!(erle > 28.0, "{:?}: ERLE {erle:.1} dB", preset.names);
        }
    }
}
