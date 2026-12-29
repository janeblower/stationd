//! The own microphone chain, in place of the speaker's library: multi-channel
//! raw capture frames (microphones followed by speaker references, matching
//! any of the 63 stock `libyandex_evil.so` device presets) to the 16 kHz mono
//! stream the stock firmware calls `vqe_0` or `vqe_gain`.

pub mod aec;
pub mod capture;
mod pcm;
pub mod presets;

use std::f32::consts::PI;

use aec::{Aec, BLOCK};
pub use presets::{
    AecPreset, AgcPreset, CUCUMBER_PRESET, OutputChannel, PRESETS, Preset, SpeakerChannel,
    YANDEXMICRO_PRESET,
};

use stationd_core::{Mic, Profile};
use stationd_helpers::journal::log;

/// Feeds the stream it returns from the microphones for good, on a thread of
/// its own, also while they are switched off.
pub fn start(_p: &'static Profile) -> Mic {
    let mic = Mic::new();
    capture::start(mic.clone());
    mic
}

pub const CHANNELS: usize = 8;
pub const IN_RATE: u32 = 96_000;
pub const OUT_RATE: u32 = 16_000;
const KAISER_BETA: f64 = 5.65;
/// A microphone this far from the others in power, 10 dB, is left out...
const ODD_LEVEL: f32 = 10.0;
/// ...and taken back within 7 dB: a level near the edge does not switch
/// the echo path back and forth.
const BACK_LEVEL: f32 = 5.0;
/// Per block of 16 ms: the levels follow about a second.
const LEVEL_RATE: f32 = 0.02;

/// First-order RC high-pass section from `libyandex_evil.so` (`RCFilterDesign`):
/// `H(z) = ((1 + alpha) / 2) * (1 - z^-1) / (1 - alpha * z^-1)`, normalized to
/// unity high-frequency gain and cascaded `order` times.
#[derive(Clone, Copy, Default)]
struct RcSection {
    alpha: f32,
    gain: f32,
    prev_x: f32,
    prev_y: f32,
}

impl RcSection {
    fn new(cutoff_hz: f32, sample_rate: u32) -> Self {
        let alpha = if cutoff_hz <= 0.0 {
            1.0
        } else {
            let dt = 1.0 / sample_rate as f32;
            let rc = 1.0 / (2.0 * PI * cutoff_hz);
            rc / (rc + dt)
        };
        Self {
            alpha,
            gain: 0.5 * (1.0 + alpha),
            prev_x: 0.0,
            prev_y: 0.0,
        }
    }

    fn run(&mut self, x: f32) -> f32 {
        let y = self.alpha * self.prev_y + self.gain * (x - self.prev_x);
        self.prev_x = x;
        self.prev_y = y;
        y
    }
}

/// Cascaded RC high-pass filter (4th-order in the stock presets), normalized
/// so the combined -3 dB point lands at `cutoff_hz`.
#[derive(Clone)]
pub struct RcHighPass {
    sections: Vec<RcSection>,
}

impl RcHighPass {
    pub fn new(cutoff_hz: f32, order: u8, sample_rate: u32) -> Self {
        let n = usize::from(order.max(1));
        // Scale per-section pole so N cascaded 1st-order HPFs have -3 dB at `cutoff_hz`.
        let scale = (2.0f32.powf(1.0 / n as f32) - 1.0).sqrt();
        let section_fc = cutoff_hz * scale;
        Self {
            sections: vec![RcSection::new(section_fc, sample_rate); n],
        }
    }

    pub fn run(&mut self, mut x: f32) -> f32 {
        for s in &mut self.sections {
            x = s.run(x);
        }
        x
    }
}

#[derive(Clone, Copy, Default)]
struct Biquad {
    b: [f32; 3],
    a: [f32; 2],
    z: [f32; 2],
}

impl Biquad {
    fn high_pass(cutoff_hz: f32, q: f32) -> Self {
        let w = 2.0 * PI * cutoff_hz / OUT_RATE as f32;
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

enum HighPass {
    Rc(RcHighPass),
    /// Butterworth of order 4.
    Butterworth([Biquad; 2]),
}

impl HighPass {
    fn for_preset(preset: &Preset) -> Self {
        if preset.library_dsp {
            Self::Rc(RcHighPass::new(preset.hpf_hz, preset.hpf_order, OUT_RATE))
        } else {
            Self::Butterworth([0.541_196_1, 1.306_563].map(|q| Biquad::high_pass(preset.hpf_hz, q)))
        }
    }

    fn run(&mut self, x: f32) -> f32 {
        match self {
            Self::Rc(rc) => rc.run(x),
            Self::Butterworth([first, second]) => second.run(first.run(x)),
        }
    }
}

/// Optional call-mode Automatic Gain Control + peak limiter matching
/// `libyandex_evil.so`'s `agcConfig` (`regularCallConfig`).
#[derive(Clone)]
pub struct AgcLimiter {
    cfg: AgcPreset,
    gain_db: f32,
    noise_db: f32,
    limiter_gain: f32,
}

impl AgcLimiter {
    pub fn new(cfg: AgcPreset) -> Self {
        Self {
            cfg,
            gain_db: 0.0,
            noise_db: cfg.noise_init_db,
            limiter_gain: 1.0,
        }
    }

    /// Processes a 16 kHz block in-place.
    pub fn process(&mut self, block: &mut [f32]) {
        if block.is_empty() {
            return;
        }
        let pre = self.cfg.pre_amplify_gain;
        let energy = block.iter().map(|&s| (s * pre).powi(2)).sum::<f32>() / block.len() as f32;
        let rms_db = 10.0 * (energy + 1e-12).log10();

        let noise_alpha = if rms_db > self.noise_db {
            self.cfg.noise_alpha_attack
        } else {
            self.cfg.noise_alpha_release
        };
        self.noise_db = (self.noise_db + noise_alpha * (rms_db - self.noise_db))
            .clamp(self.cfg.noise_db_min, self.cfg.noise_db_max);

        if rms_db > self.noise_db + self.cfg.speech_margin_db {
            let desired =
                (self.cfg.target_rms_db - rms_db).clamp(self.cfg.min_gain_db, self.cfg.max_gain_db);
            let frames = if desired < self.gain_db {
                self.cfg.attack_frames
            } else {
                self.cfg.release_frames
            };
            let coeff = (block.len() as f32 / frames.max(1) as f32).min(1.0);
            self.gain_db += coeff * (desired - self.gain_db);
        }

        let gain = pre * 10.0f32.powf(self.gain_db / 20.0);
        let lim_attack = 1.0 / self.cfg.limiter_attack_frames.max(1) as f32;
        let lim_release = 1.0 / self.cfg.limiter_release_frames.max(1) as f32;
        for s in block.iter_mut() {
            let mut v = *s * gain;
            if self.cfg.limiter_enabled {
                let mag = v.abs();
                let target_lim = if mag > self.cfg.limiter_threshold {
                    self.cfg.limiter_threshold / mag
                } else {
                    1.0
                };
                let coeff = if target_lim < self.limiter_gain {
                    lim_attack
                } else {
                    lim_release
                };
                self.limiter_gain += coeff * (target_lim - self.limiter_gain);
                v *= self.limiter_gain;
            }
            if self.cfg.hard_clip {
                v = v.clamp(-1.0, 1.0);
            }
            *s = v;
        }
    }
}

/// Kaiser-windowed sinc, 60 dB down from 8.8 kHz: nothing above 8 kHz
/// folds under 7.2 kHz.
fn low_pass(in_rate: u32, taps: usize) -> Vec<f32> {
    if taps <= 1 {
        return vec![1.0];
    }
    let bessel = |v: f64| {
        let (mut sum, mut term) = (1.0, 1.0);
        for k in 1..30 {
            term *= (v / 2.0 / f64::from(k)).powi(2);
            sum += term;
        }
        sum
    };
    let cutoff = 8000.0 / f64::from(in_rate);
    let mid = (taps - 1) as f64 / 2.0;
    (0..taps)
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

/// Stock `maind` `BrokenMicDetector` (`broken_mic_detector.cpp`, `quasar.cfg`
/// `audiod.brokenMicDetector`): checks pairwise RMS ratios across all raw
/// microphones (`|rms[i] - rms[j]| / max(rms[i], rms[j]) >= threshold`) for
/// `exceeded_count` consecutive blocks to flag a dead or clogged microphone.
#[derive(Clone, Debug)]
pub struct BrokenMicDetector {
    rms_ratio_threshold: f32,
    exceeded_count: usize,
    consecutive: usize,
    detected: Option<usize>,
    last_max_ratio: f32,
}

impl Default for BrokenMicDetector {
    fn default() -> Self {
        Self::new(0.80, 25)
    }
}

impl BrokenMicDetector {
    pub fn new(rms_ratio_threshold: f32, exceeded_count: usize) -> Self {
        Self {
            rms_ratio_threshold: rms_ratio_threshold.clamp(0.1, 0.999),
            exceeded_count: exceeded_count.max(1),
            consecutive: 0,
            detected: None,
            last_max_ratio: 0.0,
        }
    }

    /// Evaluates one block's per-microphone RMS values; returns `Some(true)`
    /// when a broken mic transitions to detected, `Some(false)` when cleared.
    pub fn observe(&mut self, mic_rms: &[f32]) -> Option<bool> {
        if mic_rms.len() < 2 {
            return None;
        }
        let mut max_ratio = 0.0f32;
        for i in 0..mic_rms.len() {
            for j in (i + 1)..mic_rms.len() {
                let a = mic_rms[i];
                let b = mic_rms[j];
                let peak = a.max(b);
                let ratio = if peak >= f32::EPSILON {
                    (a - b).abs() / peak
                } else {
                    0.0
                };
                if ratio > max_ratio {
                    max_ratio = ratio;
                }
            }
        }
        self.last_max_ratio = max_ratio;
        if max_ratio >= self.rms_ratio_threshold {
            self.consecutive = self.consecutive.saturating_add(1);
            if self.consecutive >= self.exceeded_count && self.detected.is_none() {
                let worst = mic_rms
                    .iter()
                    .enumerate()
                    .min_by(|a, b| a.1.total_cmp(b.1))
                    .map(|(idx, _)| idx)
                    .unwrap_or(0);
                self.detected = Some(worst);
                return Some(true);
            }
        } else {
            self.consecutive = 0;
            if self.detected.take().is_some() {
                return Some(false);
            }
        }
        None
    }

    pub fn broken_channel(&self) -> Option<usize> {
        self.detected
    }

    pub fn last_max_ratio(&self) -> f32 {
        self.last_max_ratio
    }
}

pub struct Chain {
    preset: &'static Preset,
    output_channel: OutputChannel,
    fir: Vec<f32>,
    /// Index 0 is the mic sum, indices `1..=refs` are speaker reference groups.
    input: Vec<Vec<f32>>,
    /// The same at 16 kHz, short of a block.
    pending: Vec<Vec<f32>>,
    /// One per filtered stream, the microphones first.
    high_pass: Vec<HighPass>,
    level: Vec<f32>,
    in_use: Vec<bool>,
    broken_mic: BrokenMicDetector,
    aec: Aec,
    agc: Option<AgcLimiter>,
}

impl Default for Chain {
    fn default() -> Self {
        Self::new()
    }
}

impl Chain {
    pub fn new() -> Self {
        Self::for_preset(&CUCUMBER_PRESET)
    }

    pub fn for_preset(preset: &'static Preset) -> Self {
        let refs = preset.ref_count().max(1);
        let streams = 1 + refs;
        Self {
            preset,
            output_channel: preset.default_output,
            fir: low_pass(preset.in_rate, preset.fir_taps()),
            input: vec![Vec::new(); streams],
            pending: vec![Vec::new(); streams],
            high_pass: (0..if preset.library_dsp { streams } else { 1 })
                .map(|_| HighPass::for_preset(preset))
                .collect(),
            level: vec![0.0; preset.mics],
            in_use: vec![true; preset.mics],
            broken_mic: BrokenMicDetector::default(),
            aec: Aec::for_preset(preset, refs),
            agc: None,
        }
    }

    pub fn broken_mic(&self) -> Option<usize> {
        self.broken_mic.broken_channel()
    }

    pub fn with_output_channel(mut self, channel: OutputChannel) -> Self {
        self.output_channel = channel;
        self
    }

    pub fn with_agc(mut self, enabled: bool) -> Self {
        self.agc = enabled.then(|| AgcLimiter::new(self.preset.call_agc));
        self
    }

    pub fn preset(&self) -> &'static Preset {
        self.preset
    }

    /// Takes interleaved frames and appends what they complete of the
    /// output: 256 samples for every `256 * factor` frames.
    pub fn push(&mut self, pcm: &[i16], out: &mut Vec<i16>) {
        let channels = self.preset.channels();
        let mics = self.preset.mics;
        let factor = self.preset.factor();
        let fir_taps = self.fir.len();
        let gain = self.preset.gain_for(self.output_channel);
        let refs = self.input.len() - 1;

        self.pick_microphones(pcm, channels);
        let share = 1.0 / self.in_use.iter().filter(|u| **u).count().max(1) as f32;

        let mut ref_acc = vec![0.0f32; refs];
        for f in pcm.chunks_exact(channels) {
            let s = |c: usize| f32::from(f[c]) / 32768.0;
            let mic_sum: f32 = (0..mics).filter(|c| self.in_use[*c]).map(s).sum();
            self.input[0].push(mic_sum * share);
            ref_acc.fill(0.0);
            for (idx, spk) in self.preset.speakers.iter().enumerate() {
                if spk.feedback_id >= 0 {
                    let gid = spk.feedback_id as usize;
                    if gid < refs {
                        ref_acc[gid] += s(mics + idx) * spk.weight;
                    }
                }
            }
            for (r, &v) in ref_acc.iter().enumerate() {
                self.input[1 + r].push(v);
            }
        }

        if factor == 1 {
            for (signal, pending) in self.input.iter_mut().zip(&mut self.pending) {
                pending.append(signal);
            }
        } else {
            let ready = (self.input[0].len() + factor).saturating_sub(fir_taps) / factor;
            for (signal, pending) in self.input.iter_mut().zip(&mut self.pending) {
                pending.extend((0..ready).map(|n| {
                    let taps = &signal[n * factor..][..fir_taps];
                    self.fir.iter().zip(taps).map(|(a, b)| a * b).sum::<f32>()
                }));
                signal.drain(..ready * factor);
            }
        }

        while self.pending[0].len() >= BLOCK {
            for (stream, hp) in self.pending.iter_mut().zip(&mut self.high_pass) {
                for s in &mut stream[..BLOCK] {
                    *s = hp.run(*s);
                }
            }
            let (mic_slice, ref_slices) = self.pending.split_at(1);
            let ref_ptrs: Vec<&[f32]> = ref_slices.iter().map(|r| &r[..BLOCK]).collect();
            let mut clean = self.aec.process_refs(&mic_slice[0][..BLOCK], &ref_ptrs);
            if let Some(agc) = &mut self.agc {
                agc.process(&mut clean);
                out.extend(
                    clean
                        .iter()
                        .map(|s| (s * 32768.0).clamp(-32768.0, 32767.0) as i16),
                );
            } else {
                out.extend(
                    clean
                        .iter()
                        .map(|s| (s * gain * 32768.0).clamp(-32768.0, 32767.0) as i16),
                );
            }
            for signal in &mut self.pending {
                signal.drain(..BLOCK);
            }
        }
    }

    /// Leaves out microphones whose power is far from the median: a dead or
    /// noisy one would spoil the sum. Works for any 2..8 microphone array.
    fn pick_microphones(&mut self, pcm: &[i16], channels: usize) {
        let count = pcm.len() / channels;
        if count == 0 || self.level.is_empty() {
            return;
        }
        let n = count as f64;
        let mut rms_now = Vec::with_capacity(self.level.len());
        for (c, level) in self.level.iter_mut().enumerate() {
            let (sum, squares) =
                pcm.chunks_exact(channels)
                    .fold((0.0, 0.0), |(sum, squares), f| {
                        let v = f64::from(f[c]);
                        (sum + v, squares + v * v)
                    });
            // The variance: the DC offsets of the microphones differ.
            let power = (squares / n - (sum / n).powi(2)).max(0.0) as f32;
            *level += LEVEL_RATE * (power - *level);
            rms_now.push(power.sqrt() / 32768.0);
        }
        match self.broken_mic.observe(&rms_now) {
            Some(true) => log(format_args!(
                "capture: broken mic detected on ch {} (max rms ratio {:.2})",
                self.broken_mic.broken_channel().unwrap_or(0),
                self.broken_mic.last_max_ratio()
            )),
            Some(false) => log(format_args!("capture: broken mic condition cleared")),
            None => {}
        }
        let mut sorted = self.level.clone();
        sorted.sort_by(f32::total_cmp);
        let mid = sorted.len() / 2;
        let median = if sorted.len().is_multiple_of(2) {
            (sorted[mid - 1] + sorted[mid]) / 2.0
        } else {
            sorted[mid]
        };
        let mut in_use: Vec<bool> = (0..self.level.len())
            .map(|c| {
                let limit = if self.in_use[c] {
                    ODD_LEVEL
                } else {
                    BACK_LEVEL
                };
                let l = self.level[c];
                l <= limit * median && limit * l >= median
            })
            .collect();
        // Never leave all mics disabled (e.g. 2-mic array where one dies).
        if !in_use.iter().any(|&u| u) {
            let fallback = self.preset.default_omni_mic.min(in_use.len() - 1);
            in_use[fallback] = true;
        }
        if in_use != self.in_use {
            log(format_args!("capture: microphones in use: {in_use:?}"));
            self.in_use = in_use;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MICS: usize = 4;
    const GAIN: f32 = 50.0;
    const FACTOR: usize = CUCUMBER_PRESET.factor();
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

    #[test]
    fn kbd4_window_satisfies_princen_bradley() {
        let w = aec::kbd_window(512, 4.0);
        assert_eq!(w.len(), 512);
        for i in 0..256 {
            let sum = w[i] * w[i] + w[i + 256] * w[i + 256];
            assert!((sum - 1.0).abs() < 1e-4, "bin {i}: {sum}");
        }
    }

    #[test]
    fn rc_high_pass_blocks_dc_and_passes_voice() {
        let mut hp = RcHighPass::new(196.0, 4, OUT_RATE);
        let mut dc_out = 0.0;
        for _ in 0..4000 {
            dc_out = hp.run(1.0);
        }
        assert!(dc_out.abs() < 1e-4, "DC leaked: {dc_out}");

        let mut hp = RcHighPass::new(196.0, 4, OUT_RATE);
        let mut power = 0.0;
        for n in 0..4000 {
            let y = hp.run((2.0 * PI * 1000.0 * n as f32 / OUT_RATE as f32).sin());
            if n >= 2000 {
                power += y * y;
            }
        }
        let gain_db = 10.0 * (power / 2000.0 / 0.5).log10();
        assert!(
            gain_db > -0.5 && gain_db < 0.1,
            "1 kHz gain: {gain_db:.2} dB"
        );
    }

    #[test]
    fn agc_limiter_boosts_quiet_speech_and_clamps_peaks() {
        let mut agc = AgcLimiter::new(YANDEXMICRO_PRESET.call_agc);
        let mut quiet = vec![0.002f32; BLOCK];
        for _ in 0..20 {
            for (i, s) in quiet.iter_mut().enumerate() {
                *s = 0.002 * (2.0 * PI * 500.0 * i as f32 / OUT_RATE as f32).sin();
            }
            agc.process(&mut quiet);
        }
        let peak = quiet.iter().map(|s| s.abs()).fold(0.0f32, f32::max);
        assert!(peak > 0.05 && peak <= 1.0, "AGC peak: {peak}");
    }

    #[test]
    fn the_limiter_holds_a_loud_signal() {
        // Without the clip, the limiter alone keeps the peaks.
        let mut agc = AgcLimiter::new(AgcPreset {
            hard_clip: false,
            ..YANDEXMICRO_PRESET.call_agc
        });
        let mut peak = 0.0f32;
        for block in 0..60 {
            let mut loud: Vec<f32> = (0..BLOCK)
                .map(|i| {
                    let n = (block * BLOCK + i) as f32;
                    0.9 * (2.0 * PI * 500.0 * n / OUT_RATE as f32).sin()
                })
                .collect();
            agc.process(&mut loud);
            if block >= 30 {
                peak = loud.iter().map(|s| s.abs()).fold(peak, f32::max);
            }
        }
        assert!(peak > 0.5 && peak < 1.5, "peak {peak}");

        let mut clipped = vec![0.9; BLOCK];
        AgcLimiter::new(YANDEXMICRO_PRESET.call_agc).process(&mut clipped);
        assert!(clipped.iter().all(|s| s.abs() <= 1.0));
    }

    /// Two seconds of a 1 kHz tone on the microphones, with the speakers
    /// silent, must come out at the gain of the preset.
    #[test]
    fn every_channel_layout_passes_a_tone_at_its_gain() {
        for (i, preset) in PRESETS.iter().enumerate() {
            let layout = |p: &Preset| (p.mics, p.speakers.len(), p.in_rate, p.library_dsp);
            if PRESETS[..i].iter().any(|p| layout(p) == layout(preset)) {
                continue;
            }
            let pcm: Vec<i16> = (0..2 * preset.in_rate)
                .flat_map(|n| {
                    let s = (2.0 * PI * 1000.0 * n as f32 / preset.in_rate as f32).sin();
                    (0..preset.channels()).map(move |c| {
                        if c < preset.mics {
                            (300.0 * s) as i16
                        } else {
                            0
                        }
                    })
                })
                .collect();
            let mut out = Vec::new();
            Chain::for_preset(preset).push(&pcm, &mut out);
            let gain = preset.gain_for(preset.default_output);
            let expected = 20.0 * (300.0 * gain / 32768.0 / 2f32.sqrt()).log10();
            let level = db(&out[16_000..]);
            assert!(
                (level - expected).abs() < 1.0,
                "{}: {level:.1} dB, not {expected:.1}",
                preset.name
            );
        }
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
        for preset in [&CUCUMBER_PRESET, &YANDEXMICRO_PRESET] {
            let filtered = if preset.library_dsp { 3 } else { 1 };
            let mut high_pass: Vec<_> = (0..filtered)
                .map(|_| HighPass::for_preset(preset))
                .collect();
            let mut aec = Aec::for_preset(preset, 2);
            let (mut before, mut after) = (0.0, 0.0);
            for (k, block) in samples.as_chunks::<{ 3 * BLOCK }>().0.iter().enumerate() {
                let mut signals: [Vec<f32>; 3] =
                    std::array::from_fn(|c| block.iter().skip(c).step_by(3).copied().collect());
                for (signal, hp) in signals.iter_mut().zip(&mut high_pass) {
                    signal.iter_mut().for_each(|s| *s = hp.run(*s));
                }
                let [mic, left, right] = &signals;
                let out = aec.process(mic, [left, right]);
                // The room is quiet in the last three seconds.
                if k * BLOCK >= 5 * 16_000 {
                    before += mic.iter().map(|s| s * s).sum::<f32>();
                    after += out.iter().map(|s| s * s).sum::<f32>();
                }
            }
            let erle = 10.0 * (before / after).log10();
            assert!(erle > FIXTURE_ERLE, "{}: ERLE {erle:.1} dB", preset.name);
        }
    }

    /// The fixture keeps each signal louder than it is, to use its 16 bits.
    const FIXTURE_SCALE: [f32; 3] = [1.0 / 8.0, 1.0 / 4.0, 1.0 / 16.0];
    const FIXTURE_ERLE: f32 = 28.0;

    #[test]
    fn broken_mic_detector_flags_and_clears_after_consecutive_ratio_exceedance() {
        let mut det = BrokenMicDetector::new(0.80, 3);
        assert_eq!(det.observe(&[0.10, 0.11, 0.09, 0.10]), None);
        assert_eq!(det.broken_channel(), None);
        assert_eq!(det.observe(&[0.10, 0.10, 0.01, 0.10]), None);
        assert_eq!(det.observe(&[0.10, 0.10, 0.01, 0.10]), None);
        assert_eq!(det.observe(&[0.10, 0.10, 0.01, 0.10]), Some(true));
        assert_eq!(det.broken_channel(), Some(2));
        assert_eq!(det.observe(&[0.10, 0.10, 0.01, 0.10]), None);
        assert_eq!(det.observe(&[0.10, 0.10, 0.09, 0.10]), Some(false));
        assert_eq!(det.broken_channel(), None);
    }
}
