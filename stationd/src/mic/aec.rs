//! The echo canceller of the own microphone chain: a partitioned-block
//! frequency-domain Kalman filter (Enzner & Vary 2006, Kuech et al. 2014)
//! and a Wiener postfilter for the echo it leaves.

use std::f32::consts::PI;

use num_complex::Complex32;

/// New samples a block; a transform spans two.
pub const BLOCK: usize = 256;
const N: usize = 2 * BLOCK;
const BINS: usize = BLOCK + 1;
/// The woofer with the left tweeter and the right tweeter, as the stock
/// preset pairs them.
pub const REFS: usize = 2;
/// Blocks of echo the filter spans: 160 ms.
const PARTS: usize = 10;
const TAPS: usize = REFS * PARTS;
/// Share of a weight's power that drifts away each block.
const DRIFT: f32 = 2e-3;
const ERROR_SMOOTH: f32 = 0.9;
/// How much of the last frame's echo is still expected in this one.
const ECHO_TAIL: f32 = 0.6;
/// The postfilter never cuts deeper: -20 dB.
const FLOOR: f32 = 0.1;
/// Weight of the previous frame in the decision-directed SNR.
const DECISION: f32 = 0.9;

struct Fft {
    twiddle: Vec<Complex32>,
    work: Vec<Complex32>,
}

impl Fft {
    fn new() -> Self {
        Self {
            twiddle: (0..N / 2)
                .map(|k| Complex32::from_polar(1.0, -2.0 * PI * k as f32 / N as f32))
                .collect(),
            work: vec![Complex32::ZERO; N],
        }
    }

    fn forward(&mut self, time: &[f32], spectrum: &mut [Complex32]) {
        for (w, t) in self.work.iter_mut().zip(time) {
            *w = Complex32::new(*t, 0.0);
        }
        self.run();
        spectrum.copy_from_slice(&self.work[..BINS]);
    }

    fn inverse(&mut self, spectrum: &[Complex32], time: &mut [f32]) {
        // The inverse of a real signal's spectrum is the real part of the
        // forward transform of its conjugate.
        self.work[0] = Complex32::new(spectrum[0].re, 0.0);
        self.work[BLOCK] = Complex32::new(spectrum[BLOCK].re, 0.0);
        for k in 1..BLOCK {
            self.work[k] = spectrum[k].conj();
            self.work[N - k] = spectrum[k];
        }
        self.run();
        for (t, w) in time.iter_mut().zip(&self.work) {
            *t = w.re / N as f32;
        }
    }

    fn run(&mut self) {
        let bits = N.trailing_zeros();
        for i in 0..N {
            let j = i.reverse_bits() >> (usize::BITS - bits);
            if j > i {
                self.work.swap(i, j);
            }
        }
        let mut len = 2;
        while len <= N {
            let (half, step) = (len / 2, N / len);
            for start in (0..N).step_by(len) {
                for k in 0..half {
                    let odd = self.twiddle[k * step] * self.work[start + k + half];
                    let even = self.work[start + k];
                    self.work[start + k] = even + odd;
                    self.work[start + k + half] = even - odd;
                }
            }
            len *= 2;
        }
    }
}

pub struct Aec {
    fft: Fft,
    /// Per reference and partition, a weight per bin and the variance of
    /// its error. The spectrum of the near end is the observation noise, so
    /// speech over the echo slows the adaptation down by itself.
    weights: Vec<Vec<Complex32>>,
    variance: Vec<Vec<f32>>,
    /// Spectra of the last `PARTS` blocks of each reference, newest at `head`.
    far: Vec<Vec<Complex32>>,
    head: usize,
    far_time: Vec<Vec<f32>>,
    error_power: Vec<f32>,
    /// The next partition to cut back to one block of impulse response.
    constrained: usize,
    window: Vec<f32>,
    error_frame: Vec<f32>,
    echo_frame: Vec<f32>,
    smooth: Vec<f32>,
    echo_smooth: Vec<f32>,
    /// What the linear filter leaves of the echo, per bin: the amplifier
    /// and the drivers are not linear.
    share: Vec<f32>,
    late: Vec<f32>,
    noise: Vec<f32>,
    clean: Vec<f32>,
    overlap: Vec<f32>,
}

impl Default for Aec {
    fn default() -> Self {
        Self::new()
    }
}

impl Aec {
    pub fn new() -> Self {
        let bins = |v: f32| vec![v; BINS];
        Self {
            fft: Fft::new(),
            weights: vec![vec![Complex32::ZERO; BINS]; TAPS],
            variance: vec![bins(1.0); TAPS],
            far: vec![vec![Complex32::ZERO; BINS]; TAPS],
            head: 0,
            far_time: vec![vec![0.0; N]; REFS],
            error_power: bins(0.0),
            constrained: 0,
            window: (0..N)
                .map(|i| (PI * (i as f32 + 0.5) / N as f32).sin())
                .collect(),
            error_frame: vec![0.0; N],
            echo_frame: vec![0.0; N],
            smooth: bins(0.0),
            echo_smooth: bins(0.0),
            share: bins(0.05),
            late: bins(0.0),
            noise: bins(1e-12),
            clean: bins(0.0),
            overlap: vec![0.0; BLOCK],
        }
    }

    fn slot(&self, reference: usize, part: usize) -> usize {
        reference * PARTS + (self.head + part) % PARTS
    }

    /// One block of the microphone without the echo of `refs`, a block late.
    pub fn process(&mut self, mic: &[f32], refs: [&[f32]; REFS]) -> [f32; BLOCK] {
        let (echo, error, residual) = self.cancel(mic, refs);
        self.adapt(&error, &residual);
        self.postfilter(&echo, &error, &residual)
    }

    /// The echo estimate, the microphone without it and, per bin, the echo
    /// power the filter knows it has missed.
    fn cancel(&mut self, mic: &[f32], refs: [&[f32]; REFS]) -> ([f32; BLOCK], Vec<f32>, Vec<f32>) {
        self.head = (self.head + PARTS - 1) % PARTS;
        for (c, x) in refs.iter().enumerate() {
            self.far_time[c].copy_within(BLOCK.., 0);
            self.far_time[c][BLOCK..].copy_from_slice(x);
            let slot = self.slot(c, 0);
            self.fft.forward(&self.far_time[c], &mut self.far[slot]);
        }
        let mut spectrum = vec![Complex32::ZERO; BINS];
        let mut residual = vec![0.0; BINS];
        for c in 0..REFS {
            for part in 0..PARTS {
                let i = c * PARTS + part;
                let x = &self.far[self.slot(c, part)];
                for b in 0..BINS {
                    spectrum[b] += self.weights[i][b] * x[b];
                    residual[b] += 0.5 * self.variance[i][b] * x[b].norm_sqr();
                }
            }
        }
        let mut time = vec![0.0; N];
        self.fft.inverse(&spectrum, &mut time);
        let mut echo = [0.0; BLOCK];
        echo.copy_from_slice(&time[BLOCK..]);
        let mut error = vec![0.0; N];
        for i in 0..BLOCK {
            error[BLOCK + i] = mic[i] - echo[i];
        }
        (echo, error, residual)
    }

    fn adapt(&mut self, error: &[f32], residual: &[f32]) {
        let mut spectrum = vec![Complex32::ZERO; BINS];
        self.fft.forward(error, &mut spectrum);
        let mut step = vec![0.0; BINS];
        for b in 0..BINS {
            self.error_power[b] =
                ERROR_SMOOTH * self.error_power[b] + (1.0 - ERROR_SMOOTH) * spectrum[b].norm_sqr();
            step[b] = 1.0 / (residual[b] + self.error_power[b] + 1e-10);
        }
        for c in 0..REFS {
            for part in 0..PARTS {
                let i = c * PARTS + part;
                let x = &self.far[self.slot(c, part)];
                let (w, p) = (&mut self.weights[i], &mut self.variance[i]);
                for b in 0..BINS {
                    let mu = p[b] * step[b];
                    w[b] += x[b].conj() * spectrum[b] * mu;
                    let kept = p[b] * (1.0 - 0.5 * mu * x[b].norm_sqr());
                    p[b] = (1.0 - DRIFT) * kept + DRIFT * w[b].norm_sqr();
                }
            }
        }
        // Each cut costs two transforms: one partition of each reference a block.
        let mut time = vec![0.0; N];
        for _ in 0..REFS {
            let i = self.constrained;
            self.constrained = (i + 1) % TAPS;
            self.fft.inverse(&self.weights[i], &mut time);
            time[BLOCK..].fill(0.0);
            self.fft.forward(&time, &mut self.weights[i]);
        }
    }

    /// Wiener gains on frames of two blocks, half overlapped.
    fn postfilter(&mut self, echo: &[f32], error: &[f32], residual: &[f32]) -> [f32; BLOCK] {
        self.error_frame.copy_within(BLOCK.., 0);
        self.error_frame[BLOCK..].copy_from_slice(&error[BLOCK..]);
        self.echo_frame.copy_within(BLOCK.., 0);
        self.echo_frame[BLOCK..].copy_from_slice(echo);
        let windowed = |frame: &[f32]| -> Vec<f32> {
            frame.iter().zip(&self.window).map(|(a, b)| a * b).collect()
        };
        let (error_time, echo_time) = (windowed(&self.error_frame), windowed(&self.echo_frame));
        let mut spectrum = vec![Complex32::ZERO; BINS];
        let mut echo_spectrum = vec![Complex32::ZERO; BINS];
        self.fft.forward(&error_time, &mut spectrum);
        self.fft.forward(&echo_time, &mut echo_spectrum);
        for b in 0..BINS {
            let power = spectrum[b].norm_sqr();
            let echo_power = echo_spectrum[b].norm_sqr();
            self.smooth[b] = 0.8 * self.smooth[b] + 0.2 * power;
            self.echo_smooth[b] = 0.8 * self.echo_smooth[b] + 0.2 * echo_power;
            if self.echo_smooth[b] > 30.0 * self.noise[b] {
                let ratio = (self.smooth[b] - self.noise[b]).max(0.0) / self.echo_smooth[b];
                // Speech over the echo only raises the ratio: down fast, up
                // by 1.5 dB a second.
                self.share[b] = if ratio < self.share[b] {
                    0.7 * self.share[b] + 0.3 * ratio
                } else {
                    self.share[b] * 1.0055
                }
                .clamp(1e-4, 1.0);
            }
            self.late[b] = (self.share[b] * echo_power).max(ECHO_TAIL * self.late[b]);
            // The noise floor follows the minimum: down at once, up by 3 dB a second.
            self.noise[b] = if self.smooth[b] < self.noise[b] {
                self.smooth[b]
            } else {
                self.noise[b] * 1.011
            };
            let unwanted = residual[b] + self.late[b] + self.noise[b] + 1e-14;
            let snr = DECISION * self.clean[b] / unwanted
                + (1.0 - DECISION) * (power / unwanted - 1.0).max(0.0);
            let gain = (snr / (1.0 + snr)).max(FLOOR);
            self.clean[b] = gain * gain * power;
            spectrum[b] *= gain;
        }
        let mut frame = vec![0.0; N];
        self.fft.inverse(&spectrum, &mut frame);
        let mut out = [0.0; BLOCK];
        for i in 0..BLOCK {
            out[i] = self.overlap[i] + frame[i] * self.window[i];
            self.overlap[i] = frame[BLOCK + i] * self.window[BLOCK + i];
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// White noise in [-1, 1) from xorshift.
    pub(crate) fn noise(seed: u64) -> impl FnMut() -> f32 {
        let mut state = seed;
        move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 40) as f32 / (1u64 << 23) as f32 - 1.0
        }
    }

    fn db(x: &[f32]) -> f32 {
        10.0 * (x.iter().map(|s| s * s).sum::<f32>() / x.len() as f32 + 1e-20).log10()
    }

    /// A room: a direct path and a decaying tail of 100 ms.
    fn room(seed: u64, delay: usize) -> Vec<f32> {
        let mut rand = noise(seed);
        let mut h = vec![0.0; 1600];
        h[delay] = 0.5;
        for (i, tap) in h.iter_mut().enumerate().skip(delay + 1) {
            *tap = 0.2 * rand() * (-((i - delay) as f32) / 300.0).exp();
        }
        h
    }

    fn convolve(x: &[f32], h: &[f32]) -> Vec<f32> {
        (0..x.len())
            .map(|n| {
                h.iter()
                    .take(n + 1)
                    .enumerate()
                    .map(|(k, a)| a * x[n - k])
                    .sum()
            })
            .collect()
    }

    /// Bursts of a harmonic tone.
    fn speech(len: usize, amplitude: f32) -> Vec<f32> {
        (0..len)
            .map(|n| {
                let t = n as f32 / 16_000.0;
                let on = (t * 1.5).fract() < 0.6;
                let voice: f32 = (1..8)
                    .map(|k| (2.0 * PI * 180.0 * k as f32 * t).sin() / k as f32)
                    .sum();
                if on { amplitude * voice } else { 0.0 }
            })
            .collect()
    }

    fn run(mic: &[f32], refs: [&[f32]; REFS]) -> Vec<f32> {
        let mut aec = Aec::new();
        let mut out = Vec::new();
        for k in 0..mic.len() / BLOCK {
            let at = k * BLOCK..(k + 1) * BLOCK;
            out.extend(aec.process(&mic[at.clone()], [&refs[0][at.clone()], &refs[1][at]]));
        }
        out
    }

    #[test]
    fn transforms_there_and_back() {
        let mut fft = Fft::new();
        let mut rand = noise(1);
        let time: Vec<f32> = (0..N).map(|_| rand()).collect();
        let mut spectrum = vec![Complex32::ZERO; BINS];
        fft.forward(&time, &mut spectrum);
        let dc: f32 = time.iter().sum();
        assert!((spectrum[0].re - dc).abs() < 1e-3);
        let mut back = vec![0.0; N];
        fft.inverse(&spectrum, &mut back);
        for (a, b) in time.iter().zip(&back) {
            assert!((a - b).abs() < 1e-5);
        }
    }

    #[test]
    fn cancels_the_echo_of_two_speakers() {
        const SECONDS: usize = 8;
        let len = SECONDS * 16_000;
        let (mut left, mut right) = (noise(2), noise(3));
        let a: Vec<f32> = (0..len).map(|_| 0.1 * left()).collect();
        let b: Vec<f32> = (0..len).map(|_| 0.1 * right()).collect();
        let mic: Vec<f32> = convolve(&a, &room(4, 30))
            .iter()
            .zip(convolve(&b, &room(5, 40)))
            .map(|(x, y)| x + y)
            .collect();
        let out = run(&mic, [&a, &b]);
        let tail = len - 2 * 16_000;
        let erle = db(&mic[tail..]) - db(&out[tail..]);
        assert!(erle > 40.0, "ERLE {erle:.1} dB");
    }

    #[test]
    fn passes_speech_when_the_speakers_are_silent() {
        let said = speech(4 * 16_000, 0.004);
        let silent = vec![0.0; said.len()];
        let out = run(&said, [&silent, &silent]);
        let (from, to) = (16_000, said.len() - BLOCK);
        let delayed = &out[from + BLOCK..to + BLOCK];
        let change = db(delayed) - db(&said[from..to]);
        assert!(change.abs() < 1.0, "level changed by {change:.2} dB");
        let diff: Vec<f32> = delayed
            .iter()
            .zip(&said[from..to])
            .map(|(a, b)| a - b)
            .collect();
        let distortion = db(&diff) - db(&said[from..to]);
        assert!(distortion < -40.0, "distortion {distortion:.1} dB");
    }

    #[test]
    fn keeps_speech_over_the_echo() {
        let len = 10 * 16_000;
        let (mut left, mut right) = (noise(6), noise(7));
        let a: Vec<f32> = (0..len).map(|_| 0.1 * left()).collect();
        let b: Vec<f32> = (0..len).map(|_| 0.1 * right()).collect();
        let echo: Vec<f32> = convolve(&a, &room(8, 30))
            .iter()
            .zip(convolve(&b, &room(9, 40)))
            .map(|(x, y)| x + y)
            .collect();
        // The speech starts once the filter has converged, under the echo.
        let said: Vec<f32> = speech(len, 0.02)
            .iter()
            .enumerate()
            .map(|(n, s)| if n < 6 * 16_000 { 0.0 } else { *s })
            .collect();
        let mic: Vec<f32> = echo.iter().zip(&said).map(|(e, s)| e + s).collect();
        let out = run(&mic, [&a, &b]);
        // Bursts of 0.4 s every 2/3 s, heard a block late.
        let level = |on: bool| {
            let heard: Vec<f32> = (7 * 16_000..len - BLOCK)
                .filter(|n| ((*n as f32 / 16_000.0 * 1.5).fract() < 0.6) == on)
                .map(|n| out[n + BLOCK])
                .collect();
            db(&heard)
        };
        let (from, to) = (7 * 16_000, len - BLOCK);
        let said_level = db(&said[from..to]) + 10.0 * (1.0f32 / 0.6).log10();
        assert!(db(&echo[from..to]) - said_level > 15.0);
        assert!(
            (level(true) - said_level).abs() < 3.0,
            "speech at {:.1} dB",
            level(true)
        );
        assert!(
            level(true) - level(false) > 10.0,
            "pauses at {:.1} dB",
            level(false)
        );
    }
}
