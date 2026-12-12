//! The own microphone chain, in place of the speaker's library: LOOPBACK-A
//! frames (S16, 96 kHz, 8 channels: microphones 0-3, then the speaker
//! references 4-7) to the 16 kHz mono maind serves as `vqe_gain`.

pub mod aec;
pub mod clips;
mod pcm;
pub mod serve;

use std::f32::consts::PI;

use aec::{Aec, BLOCK, REFS};

use crate::journal::log;

pub const CHANNELS: usize = 8;
pub const IN_RATE: u32 = 96_000;
pub const OUT_RATE: u32 = 16_000;
const FACTOR: usize = (IN_RATE / OUT_RATE) as usize;
const MICS: usize = 4;
/// Channel 4 is always silent; 5 is the woofer, 6 and 7 the tweeters.
const WOOFER: usize = 5;
const FIR_TAPS: usize = 217;
const KAISER_BETA: f64 = 5.65;
/// The stock chain cuts at 202 Hz.
const HIGH_PASS_HZ: f32 = 200.0;
/// The fixed gain of the stock chain's output.
const GAIN: f32 = 50.0;
/// A microphone this far from the others in power, 10 dB, is left out...
const ODD_LEVEL: f32 = 10.0;
/// ...and taken back within 7 dB: a level near the edge does not switch
/// the echo path back and forth.
const BACK_LEVEL: f32 = 5.0;
/// Per block of 16 ms: the levels follow about a second.
const LEVEL_RATE: f32 = 0.02;

#[derive(Clone, Copy, Default)]
struct Biquad {
    b: [f32; 3],
    a: [f32; 2],
    z: [f32; 2],
}

impl Biquad {
    fn high_pass(q: f32) -> Self {
        let w = 2.0 * PI * HIGH_PASS_HZ / OUT_RATE as f32;
        let alpha = w.sin() / (2.0 * q);
        let a0 = 1.0 + alpha;
        let edge = (1.0 + w.cos()) / 2.0 / a0;
        Self {
            b: [edge, -2.0 * edge, edge],
            a: [-2.0 * w.cos() / a0, (1.0 - alpha) / a0],
            z: [0.0; 2],
        }
    }

    fn run(&mut self, x: f32) -> f32 {
        let y = self.b[0] * x + self.z[0];
        self.z[0] = self.b[1] * x - self.a[0] * y + self.z[1];
        self.z[1] = self.b[2] * x - self.a[1] * y;
        y
    }
}

/// Butterworth of order 4.
struct HighPass([Biquad; 2]);

impl HighPass {
    fn new() -> Self {
        Self([Biquad::high_pass(0.541_196_1), Biquad::high_pass(1.306_563)])
    }

    fn run(&mut self, x: f32) -> f32 {
        let y = self.0[0].run(x);
        self.0[1].run(y)
    }
}

/// Kaiser-windowed sinc, 60 dB down from 8.8 kHz: nothing above 8 kHz
/// folds under 7.2 kHz.
fn low_pass() -> Vec<f32> {
    let bessel = |v: f64| {
        let (mut sum, mut term) = (1.0, 1.0);
        for k in 1..30 {
            term *= (v / 2.0 / f64::from(k)).powi(2);
            sum += term;
        }
        sum
    };
    let cutoff = 8000.0 / f64::from(IN_RATE);
    let mid = (FIR_TAPS - 1) as f64 / 2.0;
    (0..FIR_TAPS)
        .map(|k| {
            let t = k as f64 - mid;
            let sinc = if t == 0.0 {
                2.0 * cutoff
            } else {
                (2.0 * std::f64::consts::PI * cutoff * t).sin() / (std::f64::consts::PI * t)
            };
            let window =
                bessel(KAISER_BETA * (1.0 - (t / mid).powi(2)).sqrt()) / bessel(KAISER_BETA);
            (sinc * window) as f32
        })
        .collect()
}

pub struct Chain {
    fir: Vec<f32>,
    /// The mean of the microphones in use and the references, at 96 kHz.
    input: [Vec<f32>; 1 + REFS],
    /// The same at 16 kHz, short of a block.
    pending: [Vec<f32>; 1 + REFS],
    high_pass: HighPass,
    level: [f32; MICS],
    in_use: [bool; MICS],
    aec: Aec,
}

impl Default for Chain {
    fn default() -> Self {
        Self::new()
    }
}

impl Chain {
    pub fn new() -> Self {
        Self {
            fir: low_pass(),
            input: Default::default(),
            pending: Default::default(),
            high_pass: HighPass::new(),
            level: [0.0; MICS],
            in_use: [true; MICS],
            aec: Aec::new(),
        }
    }

    /// Takes interleaved frames and appends what they complete of the
    /// output: 256 samples for every 1536 frames.
    pub fn push(&mut self, pcm: &[i16], out: &mut Vec<i16>) {
        let frames = pcm.as_chunks::<CHANNELS>().0;
        self.pick_microphones(frames);
        let share = 1.0 / self.in_use.iter().filter(|u| **u).count() as f32;
        let [mic, left, right] = &mut self.input;
        for f in frames {
            let s = |c: usize| f32::from(f[c]) / 32768.0;
            mic.push((0..MICS).filter(|c| self.in_use[*c]).map(s).sum::<f32>() * share);
            left.push(s(WOOFER) + s(WOOFER + 1));
            right.push(s(WOOFER + 2));
        }
        let ready = (mic.len() + FACTOR).saturating_sub(FIR_TAPS) / FACTOR;
        for (signal, pending) in self.input.iter_mut().zip(&mut self.pending) {
            pending.extend((0..ready).map(|n| {
                let taps = &signal[n * FACTOR..][..FIR_TAPS];
                self.fir.iter().zip(taps).map(|(a, b)| a * b).sum::<f32>()
            }));
            signal.drain(..ready * FACTOR);
        }
        while self.pending[0].len() >= BLOCK {
            let [mic, left, right] = &mut self.pending;
            for s in &mut mic[..BLOCK] {
                *s = self.high_pass.run(*s);
            }
            let clean = self
                .aec
                .process(&mic[..BLOCK], [&left[..BLOCK], &right[..BLOCK]]);
            out.extend(
                clean
                    .iter()
                    .map(|s| (s * GAIN * 32768.0).clamp(-32768.0, 32767.0) as i16),
            );
            for signal in &mut self.pending {
                signal.drain(..BLOCK);
            }
        }
    }

    /// Leaves out the microphones whose level is far from the others': a
    /// dead or a noisy one would spoil the mean.
    fn pick_microphones(&mut self, frames: &[[i16; CHANNELS]]) {
        if frames.is_empty() {
            return;
        }
        let n = frames.len() as f64;
        for (c, level) in self.level.iter_mut().enumerate() {
            let (sum, squares) = frames.iter().fold((0.0, 0.0), |(sum, squares), f| {
                let v = f64::from(f[c]);
                (sum + v, squares + v * v)
            });
            // The variance: the offsets of the microphones differ.
            let power = (squares / n - (sum / n).powi(2)) as f32;
            *level += LEVEL_RATE * (power - *level);
        }
        let mut sorted = self.level;
        sorted.sort_by(f32::total_cmp);
        let median = (sorted[1] + sorted[2]) / 2.0;
        let in_use = std::array::from_fn(|c| {
            let limit = if self.in_use[c] {
                ODD_LEVEL
            } else {
                BACK_LEVEL
            };
            let l = self.level[c];
            l <= limit * median && limit * l >= median
        });
        if in_use != self.in_use {
            log(format_args!("capture: microphones in use: {in_use:?}"));
            self.in_use = in_use;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHUNK: usize = BLOCK * FACTOR;

    fn db(x: &[i16]) -> f32 {
        let power = x.iter().map(|s| f32::from(*s).powi(2)).sum::<f32>() / x.len() as f32;
        10.0 * (power / 32768f32.powi(2) + 1e-20).log10()
    }

    /// A 1 kHz tone on the microphones, each at its own amplitude.
    fn tone(seconds: usize, amplitude: [f32; MICS]) -> Vec<i16> {
        (0..seconds * IN_RATE as usize)
            .flat_map(|n| {
                let s = (2.0 * PI * 1000.0 * n as f32 / IN_RATE as f32).sin();
                let mut frame = [0i16; CHANNELS];
                for (f, a) in frame.iter_mut().zip(amplitude) {
                    *f = (a * s) as i16;
                }
                frame
            })
            .collect()
    }

    fn run(pcm: &[i16]) -> Vec<i16> {
        let mut chain = Chain::new();
        let mut out = Vec::new();
        for chunk in pcm.chunks(CHUNK * CHANNELS) {
            chain.push(chunk, &mut out);
        }
        out
    }

    #[test]
    fn a_block_comes_out_of_every_chunk_with_the_stock_gain() {
        let mut chain = Chain::new();
        let pcm = tone(2, [100.0; MICS]);
        let mut out = Vec::new();
        chain.push(&pcm[..CHUNK * CHANNELS], &mut out);
        assert_eq!(out.len(), 0);
        for chunk in pcm[CHUNK * CHANNELS..].chunks(CHUNK * CHANNELS) {
            let before = out.len();
            chain.push(chunk, &mut out);
            assert_eq!(out.len() - before, BLOCK);
        }
        // 100 of amplitude times 50.
        let expected = 20.0 * (100.0 * GAIN / 32768.0 / 2f32.sqrt()).log10();
        let level = db(&out[16_000..]);
        assert!(
            (level - expected).abs() < 0.5,
            "{level:.1} dB, not {expected:.1}"
        );
    }

    #[test]
    fn the_odd_microphones_are_left_out() {
        let healthy = db(&run(&tone(4, [100.0; MICS]))[2 * 16_000..]);
        let dead = db(&run(&tone(4, [100.0, 100.0, 0.0, 100.0]))[2 * 16_000..]);
        let loud = db(&run(&tone(4, [100.0, 2000.0, 100.0, 100.0]))[2 * 16_000..]);
        assert!((dead - healthy).abs() < 0.5, "a dead one: {dead:.1} dB");
        assert!((loud - healthy).abs() < 0.5, "a loud one: {loud:.1} dB");
        let close = db(&run(&tone(4, [100.0, 200.0, 100.0, 100.0]))[2 * 16_000..]);
        assert!(close - healthy > 1.5, "6 dB apart is kept: {close:.1} dB");
    }

    #[test]
    fn a_microphone_comes_back_only_well_inside_the_edge() {
        let mut chain = Chain::new();
        let mut feed = |amplitude: [f32; MICS]| {
            for chunk in tone(3, amplitude).chunks(CHUNK * CHANNELS) {
                chain.push(chunk, &mut Vec::new());
            }
            chain.in_use[1]
        };
        // 12 dB up: out; 8 dB: still out; 4 dB: back; 8 dB: still in.
        assert!(!feed([100.0, 400.0, 100.0, 100.0]));
        assert!(!feed([100.0, 250.0, 100.0, 100.0]));
        assert!(feed([100.0, 160.0, 100.0, 100.0]));
        assert!(feed([100.0, 250.0, 100.0, 100.0]));
    }

    /// Radio at +10 dB on the speaker, 8 s from 8 s into `rec_b` of the
    /// plan: the three signals of the chain after its decimation.
    #[test]
    fn cancels_recorded_music() {
        let fixture = include_bytes!("fixtures/radio.s16");
        let samples: Vec<f32> = fixture
            .as_chunks::<2>()
            .0
            .iter()
            .zip(FIXTURE_SCALE.iter().cycle())
            .map(|(b, scale)| f32::from(i16::from_le_bytes(*b)) / 32768.0 * scale)
            .collect();
        let mut high_pass = HighPass::new();
        let mut aec = Aec::new();
        let (mut before, mut after) = (0.0, 0.0);
        for (k, block) in samples.as_chunks::<{ 3 * BLOCK }>().0.iter().enumerate() {
            let signal =
                |c: usize| -> Vec<f32> { block.iter().skip(c).step_by(3).copied().collect() };
            let mic: Vec<f32> = signal(0).iter().map(|s| high_pass.run(*s)).collect();
            let out = aec.process(&mic, [&signal(1), &signal(2)]);
            // The room is quiet in the last three seconds.
            if k * BLOCK >= 5 * 16_000 {
                before += mic.iter().map(|s| s * s).sum::<f32>();
                after += out.iter().map(|s| s * s).sum::<f32>();
            }
        }
        let erle = 10.0 * (before / after).log10();
        assert!(erle > FIXTURE_ERLE, "ERLE {erle:.1} dB");
    }

    /// The fixture keeps each signal louder than it is, to use its 16 bits.
    const FIXTURE_SCALE: [f32; 3] = [1.0 / 8.0, 1.0 / 4.0, 1.0 / 16.0];
    const FIXTURE_ERLE: f32 = 28.0;
}
