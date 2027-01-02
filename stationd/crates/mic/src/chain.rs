//! What the speaker's library did with a preset: frames of microphones and
//! references in, 16 kHz mono without the echo out.

use std::f64::consts::PI;

use stationd_core::MIC_RATE;
use stationd_helpers::dsp::bessel_i0;
use stationd_helpers::journal::log;

use crate::aec::{Aec, BLOCK};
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

pub struct Chain {
    preset: &'static Preset,
    fir: Vec<f32>,
    /// The mean of the microphones, then the references.
    input: Vec<Vec<f32>>,
    /// The same at 16 kHz, short of a block.
    pending: Vec<Vec<f32>>,
    /// One per filtered signal, the microphones first.
    high_pass: Vec<HighPass>,
    level: Vec<f32>,
    /// `level` in order, kept to not allocate it for every chunk.
    sorted: Vec<f32>,
    in_use: Vec<bool>,
    healthiest: Option<HealthiestMic>,
    aec: Aec,
}

impl Chain {
    pub fn new(preset: &'static Preset) -> Self {
        let signals = 1 + preset.refs();
        let filtered = if preset.library_dsp { signals } else { 1 };
        Self {
            preset,
            fir: low_pass(preset.factor()),
            input: vec![Vec::new(); signals],
            pending: vec![Vec::new(); signals],
            high_pass: (0..filtered).map(|_| HighPass::new(preset)).collect(),
            level: vec![0.0; preset.mics],
            sorted: vec![0.0; preset.mics],
            in_use: vec![true; preset.mics],
            healthiest: preset
                .omni_mic
                .map(|mic| HealthiestMic::new(preset.mics, mic)),
            aec: Aec::new(preset),
        }
    }

    /// The frames to push at once: a block of the output.
    pub fn frames(&self) -> usize {
        BLOCK * self.preset.factor()
    }

    /// Takes interleaved frames and appends the blocks they complete.
    pub fn push(&mut self, pcm: &[i16], out: &mut Vec<i16>) {
        self.pick_microphones(pcm);
        self.mix(pcm);
        self.decimate();
        while self.pending[0].len() >= BLOCK {
            self.block(out);
        }
    }

    /// Takes the healthiest one where the preset wants a single microphone, else
    /// leaves out microphones whose power is far from the median: a dead or
    /// noisy one would spoil the sum. The median itself is always near one.
    fn pick_microphones(&mut self, pcm: &[i16]) {
        if let Some(healthiest) = &mut self.healthiest {
            let picked = healthiest.pick(pcm, self.preset.channels());
            let used = self.in_use.iter_mut().enumerate();
            used.for_each(|(mic, used)| *used = mic == picked);
            return;
        }
        let frames = || pcm.chunks_exact(self.preset.channels());
        let n = frames().len() as f64;
        if n == 0.0 {
            return;
        }
        for (c, level) in self.level.iter_mut().enumerate() {
            let (sum, squares) = frames().fold((0.0, 0.0), |(sum, squares), f| {
                let v = f64::from(f[c]);
                (sum + v, squares + v * v)
            });
            // The variance: the DC offsets of the microphones differ.
            let power = (squares / n - (sum / n).powi(2)).max(0.0) as f32;
            *level += LEVEL_RATE * (power - *level);
        }
        self.sorted.copy_from_slice(&self.level);
        self.sorted.sort_unstable_by(f32::total_cmp);
        // The dead ones, under the lowest bit, may be the most of them.
        let dead = self.sorted.partition_point(|&level| level < 1.0);
        let sorted = match &self.sorted[dead..] {
            [] => &self.sorted[..],
            live => live,
        };
        let count = sorted.len();
        let median = (sorted[(count - 1) / 2] + sorted[count / 2]) / 2.0;
        let mut changed = false;
        for (used, &level) in self.in_use.iter_mut().zip(&self.level) {
            let limit = if *used { ODD_LEVEL } else { BACK_LEVEL };
            let near = level <= limit * median && limit * level >= median;
            changed |= near != *used;
            *used = near;
        }
        if changed {
            let used = &self.in_use;
            log(format_args!("capture: microphones in use: {used:?}"));
        }
    }

    fn mix(&mut self, pcm: &[i16]) {
        let used = self.in_use.iter().filter(|u| **u).count();
        let share = 1.0 / used as f32;
        let start = self.input[0].len();
        let end = start + pcm.len() / self.preset.channels();
        for signal in &mut self.input {
            signal.resize(end, 0.0);
        }
        let sample = |s: &i16| f32::from(*s) / 32768.0;
        for (n, frame) in (start..).zip(pcm.chunks_exact(self.preset.channels())) {
            let (mics, speakers) = frame.split_at(self.preset.mics);
            let used = mics.iter().zip(&self.in_use).filter(|(_, used)| **used);
            self.input[0][n] = used.map(|(s, _)| sample(s)).sum::<f32>() * share;
            for (s, group) in speakers.iter().zip(self.preset.speakers) {
                if let Ok(group) = usize::try_from(*group) {
                    self.input[1 + group][n] += sample(s);
                }
            }
        }
    }

    fn decimate(&mut self) {
        let (factor, taps) = (self.preset.factor(), self.fir.len());
        let ready = (self.input[0].len() + factor).saturating_sub(taps) / factor;
        for (signal, pending) in self.input.iter_mut().zip(&mut self.pending) {
            pending.extend((0..ready).map(|n| {
                let span = &signal[n * factor..][..taps];
                self.fir.iter().zip(span).map(|(a, b)| a * b).sum::<f32>()
            }));
            signal.drain(..ready * factor);
        }
    }

    fn block(&mut self, out: &mut Vec<i16>) {
        for (signal, filter) in self.pending.iter_mut().zip(&mut self.high_pass) {
            for s in &mut signal[..BLOCK] {
                *s = filter.run(*s);
            }
        }
        let clean = self.aec.process(&self.pending);
        let gain = self.preset.gain;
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
            chain.push(chunk, &mut out);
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
            chain.push(chunk, &mut out);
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
    fn the_lite_hears_one_microphone() {
        let lite = Preset::named("yandexmicro").unwrap();
        // Of the mean only half would be left.
        let out = level_of(lite, &[-2000.0, 2000.0, 2000.0, 2000.0]);
        let alone = level_of(lite, &[2000.0; 4]);
        assert!((out - alone).abs() < 0.1, "{out:.1} dB, not {alone:.1}");
    }

    #[test]
    fn a_microphone_comes_back_only_well_inside_the_edge() {
        let mut chain = Chain::new(midi());
        let mut used_at = |amplitude: f32| {
            feed(
                &mut chain,
                &tone(midi(), 3, &[100.0, amplitude, 100.0, 100.0]),
            );
            chain.in_use[1]
        };
        // 12 dB up: out; 8 dB: still out; 4 dB: back; 8 dB: still in.
        assert!(!used_at(400.0));
        assert!(!used_at(250.0));
        assert!(used_at(160.0));
        assert!(used_at(250.0));
    }

    #[test]
    fn every_channel_layout_passes_a_tone_at_its_gain() {
        for preset in Preset::all() {
            let mut out = Vec::new();
            let pcm = tone(preset, 2, &[300.0; 8][..preset.mics]);
            Chain::new(preset).push(&pcm, &mut out);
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
