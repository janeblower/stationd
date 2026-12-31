//! The echo canceller of the own microphone chain: a partitioned-block
//! frequency-domain Kalman filter (Enzner & Vary 2006, Kuech et al. 2014)
//! and a Wiener postfilter for the echo it leaves.

use std::f32::consts::PI;

use num_complex::Complex32;
use stationd_helpers::dsp::bessel_i0;

use crate::presets::Preset;

/// New samples a block; a transform spans two.
pub const BLOCK: usize = 256;
const N: usize = 2 * BLOCK;
const BINS: usize = BLOCK + 1;
/// Blocks of echo the filter spans: 160 ms.
const PARTS: usize = 10;
/// Share of a weight's power that drifts away each block.
const DRIFT: f32 = 2e-3;
const ERROR_SMOOTH: f32 = 0.9;
/// How much of the last frame's echo is still expected in this one.
const ECHO_TAIL: f32 = 0.6;
/// The postfilter never cuts deeper: -20 dB.
const FLOOR: f32 = 0.1;
/// Weight of the previous frame in the decision-directed SNR.
const DECISION: f32 = 0.9;

/// The Kaiser-Bessel derived window of the stock library's presets, its
/// squares half a window apart add up to one.
fn kbd_window() -> Vec<f32> {
    const BETA: f64 = 4.0;
    let mut total = 0.0;
    let sums: Vec<f64> = (0..=BLOCK)
        .map(|i| {
            let x = 2.0 * i as f64 / BLOCK as f64 - 1.0;
            total += bessel_i0(std::f64::consts::PI * BETA * (1.0 - x * x).sqrt());
            total
        })
        .collect();
    let rise = sums[..BLOCK].iter().map(|s| (s / total).sqrt() as f32);
    rise.clone().chain(rise.rev()).collect()
}

fn sine_window() -> Vec<f32> {
    (0..N)
        .map(|i| (PI * (i as f32 + 0.5) / N as f32).sin())
        .collect()
}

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

/// What the postfilter remembers of one frequency.
#[derive(Clone)]
struct Bin {
    smooth: f32,
    echo_smooth: f32,
    /// What the linear filter leaves of the echo: the amplifier and the
    /// drivers are not linear.
    share: f32,
    late: f32,
    noise: f32,
    clean: f32,
}

impl Bin {
    fn new() -> Self {
        Self {
            smooth: 0.0,
            echo_smooth: 0.0,
            share: 0.05,
            late: 0.0,
            noise: 1e-12,
            clean: 0.0,
        }
    }

    /// The Wiener gain by the powers of the canceller's output, of the echo it
    /// took out and of the echo it expects to have left.
    fn gain(&mut self, power: f32, echo_power: f32, residual: f32) -> f32 {
        self.smooth = 0.8 * self.smooth + 0.2 * power;
        self.echo_smooth = 0.8 * self.echo_smooth + 0.2 * echo_power;
        if self.echo_smooth > 30.0 * self.noise {
            let ratio = (self.smooth - self.noise).max(0.0) / self.echo_smooth;
            // Speech over the echo only raises the ratio: down fast, up
            // by 1.5 dB a second.
            self.share = if ratio < self.share {
                0.7 * self.share + 0.3 * ratio
            } else {
                self.share * 1.0055
            }
            .clamp(1e-4, 1.0);
        }
        self.late = (self.share * echo_power).max(ECHO_TAIL * self.late);
        // The noise floor follows the minimum: down at once, up by 3 dB a second.
        self.noise = if self.smooth < self.noise {
            self.smooth
        } else {
            self.noise * 1.011
        };
        // Only suppress estimated residual and late echo; suppressing stationary
        // room noise here pushes quiet gain=1.0 microphones below 1 LSB.
        let unwanted = residual + self.late + 1e-14;
        let snr =
            DECISION * self.clean / unwanted + (1.0 - DECISION) * (power / unwanted - 1.0).max(0.0);
        let gain = (snr / (1.0 + snr)).max(FLOOR);
        self.clean = gain * gain * power;
        gain
    }
}

pub struct Aec {
    fft: Fft,
    refs: usize,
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
    /// The last two blocks of the microphone without the echo, and of the echo.
    error: Vec<f32>,
    echo: Vec<f32>,
    /// The variance of the echo left in this block, per bin.
    residual: Vec<f32>,
    bins: Vec<Bin>,
    overlap: Vec<f32>,
    feedback_threshold: f32,
    new_kalman: bool,
    // Scratch, to not allocate for every block.
    time: Vec<f32>,
    spectrum: Vec<Complex32>,
    echo_spectrum: Vec<Complex32>,
}

impl Aec {
    pub fn new(preset: &Preset) -> Self {
        let refs = preset.refs();
        let taps = refs * PARTS;
        let spectrum = vec![Complex32::ZERO; BINS];
        Self {
            fft: Fft::new(),
            refs,
            weights: vec![spectrum.clone(); taps],
            variance: vec![vec![1.0; BINS]; taps],
            far: vec![spectrum.clone(); taps],
            head: 0,
            far_time: vec![vec![0.0; N]; refs],
            error_power: vec![0.0; BINS],
            constrained: 0,
            window: if preset.library_dsp {
                kbd_window()
            } else {
                sine_window()
            },
            error: vec![0.0; N],
            echo: vec![0.0; N],
            residual: vec![0.0; BINS],
            bins: vec![Bin::new(); BINS],
            overlap: vec![0.0; BLOCK],
            feedback_threshold: preset.feedback_threshold,
            new_kalman: preset.new_kalman,
            time: vec![0.0; N],
            spectrum: spectrum.clone(),
            echo_spectrum: spectrum,
        }
    }

    fn slot(&self, reference: usize, part: usize) -> usize {
        reference * PARTS + (self.head + part) % PARTS
    }

    /// The first block of the microphone, `signals[0]`, without the echo of
    /// the references after it; a block late.
    pub fn process(&mut self, signals: &[Vec<f32>]) -> [f32; BLOCK] {
        let (mic, refs) = (&signals[0][..BLOCK], &signals[1..]);
        debug_assert_eq!(refs.len(), self.refs);
        let loudest = self.listen(refs);
        self.cancel(mic);
        if loudest >= self.feedback_threshold {
            self.adapt();
        }
        self.postfilter()
    }

    /// Takes a block of the references; the RMS of the loudest.
    fn listen(&mut self, refs: &[Vec<f32>]) -> f32 {
        self.head = (self.head + PARTS - 1) % PARTS;
        let mut loudest = 0f32;
        for (c, x) in refs.iter().enumerate() {
            let x = &x[..BLOCK];
            loudest = loudest.max(x.iter().map(|s| s * s).sum::<f32>() / BLOCK as f32);
            let slot = self.slot(c, 0);
            shift_in(&mut self.far_time[c], x);
            self.fft.forward(&self.far_time[c], &mut self.far[slot]);
        }
        loudest.sqrt()
    }

    fn cancel(&mut self, mic: &[f32]) {
        self.spectrum.fill(Complex32::ZERO);
        self.residual.fill(0.0);
        for c in 0..self.refs {
            for part in 0..PARTS {
                let i = c * PARTS + part;
                let x = &self.far[self.slot(c, part)];
                for b in 0..BINS {
                    self.spectrum[b] += self.weights[i][b] * x[b];
                    self.residual[b] += 0.5 * self.variance[i][b] * x[b].norm_sqr();
                }
            }
        }
        self.fft.inverse(&self.spectrum, &mut self.time);
        shift_in(&mut self.echo, &self.time[BLOCK..]);
        shift_in(&mut self.error, mic);
        for (error, echo) in self.error[BLOCK..].iter_mut().zip(&self.echo[BLOCK..]) {
            *error -= echo;
        }
    }

    fn adapt(&mut self) {
        self.time[..BLOCK].fill(0.0);
        self.time[BLOCK..].copy_from_slice(&self.error[BLOCK..]);
        self.fft.forward(&self.time, &mut self.spectrum);
        let mut step = [0.0; BINS];
        for b in 0..BINS {
            let expected = if self.new_kalman {
                self.residual[b]
            } else {
                0.0
            };
            let innovation = self.spectrum[b].norm_sqr() + expected;
            self.error_power[b] =
                ERROR_SMOOTH * self.error_power[b] + (1.0 - ERROR_SMOOTH) * innovation;
            step[b] = 1.0 / (self.residual[b] + self.error_power[b] + 1e-10);
        }
        for c in 0..self.refs {
            for part in 0..PARTS {
                let i = c * PARTS + part;
                let x = &self.far[self.slot(c, part)];
                let (w, p) = (&mut self.weights[i], &mut self.variance[i]);
                for b in 0..BINS {
                    let mu = p[b] * step[b];
                    w[b] += x[b].conj() * self.spectrum[b] * mu;
                    let kept = p[b] * (1.0 - 0.5 * mu * x[b].norm_sqr());
                    p[b] = (1.0 - DRIFT) * kept + DRIFT * w[b].norm_sqr();
                }
            }
        }
        // Each cut costs two transforms: one partition of each reference a block.
        for _ in 0..self.refs {
            let i = self.constrained;
            self.constrained = (i + 1) % self.weights.len();
            self.fft.inverse(&self.weights[i], &mut self.time);
            self.time[BLOCK..].fill(0.0);
            self.fft.forward(&self.time, &mut self.weights[i]);
        }
    }

    /// Wiener gains on frames of two blocks, half overlapped.
    fn postfilter(&mut self) -> [f32; BLOCK] {
        for (frame, spectrum) in [
            (&self.error, &mut self.spectrum),
            (&self.echo, &mut self.echo_spectrum),
        ] {
            for ((t, x), w) in self.time.iter_mut().zip(frame).zip(&self.window) {
                *t = x * w;
            }
            self.fft.forward(&self.time, spectrum);
        }
        for (b, bin) in self.bins.iter_mut().enumerate() {
            let power = self.spectrum[b].norm_sqr();
            let echo_power = self.echo_spectrum[b].norm_sqr();
            self.spectrum[b] *= bin.gain(power, echo_power, self.residual[b]);
        }
        self.fft.inverse(&self.spectrum, &mut self.time);
        std::array::from_fn(|i| {
            let out = self.overlap[i] + self.time[i] * self.window[i];
            self.overlap[i] = self.time[BLOCK + i] * self.window[BLOCK + i];
            out
        })
    }
}

/// Drops the older of the two blocks `frame` holds for a new one.
fn shift_in(frame: &mut [f32], block: &[f32]) {
    frame.copy_within(BLOCK.., 0);
    frame[BLOCK..].copy_from_slice(block);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// White noise in [-1, 1) from xorshift.
    fn noise(seed: u64) -> impl FnMut() -> f32 {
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

    fn run(mic: &[f32], refs: [&[f32]; 2]) -> Vec<f32> {
        let mut aec = Aec::new(Preset::named("cucumber").unwrap());
        let mut signals = [mic, refs[0], refs[1]].map(<[f32]>::to_vec);
        let mut out = Vec::new();
        for _ in 0..mic.len() / BLOCK {
            out.extend(aec.process(&signals));
            for signal in &mut signals {
                signal.drain(..BLOCK);
            }
        }
        out
    }

    #[test]
    fn the_windows_add_up_to_one() {
        for w in [kbd_window(), sine_window()] {
            assert_eq!(w.len(), N);
            for i in 0..BLOCK {
                let sum = w[i] * w[i] + w[i + BLOCK] * w[i + BLOCK];
                assert!((sum - 1.0).abs() < 1e-4, "{i}: {sum}");
            }
        }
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
    fn preserves_quiet_room_floor_when_speakers_are_silent() {
        let len = 4 * 16_000;
        let mut rand = noise(42);
        // Stationary ambient noise around -60 dBFS.
        let ambient: Vec<f32> = (0..len).map(|_| 0.0017 * rand()).collect();
        let silent = vec![0.0; len];
        let out = run(&ambient, [&silent, &silent]);
        let (from, to) = (2 * 16_000, len - BLOCK);
        let change = db(&out[from + BLOCK..to + BLOCK]) - db(&ambient[from..to]);
        assert!(
            change.abs() < 1.5,
            "ambient floor changed by {change:.2} dB"
        );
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
