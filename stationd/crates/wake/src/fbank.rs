//! Kaldi's log mel filterbank as the stock spotters are fed: 25 ms frames
//! every 10 ms, dither, DC removal, pre-emphasis 0.97, the povey window, a
//! 512-point power spectrum and 40 triangles from 20 Hz to Nyquist.

use std::collections::VecDeque;
use std::f64::consts::PI;

pub const BINS: usize = 40;
pub const SHIFT: usize = 160;
const LEN: usize = 400;
const FFT: usize = 512;
const RATE: f64 = 16_000.0;
const LOW_HZ: f64 = 20.0;
const PREEMPH: f32 = 0.97;

pub struct Fbank {
    window: Vec<f32>,
    mel: Vec<[f32; FFT / 2]>,
    twiddle: Vec<(f64, f64)>,
    dither: f32,
    rng: u64,
    pending: VecDeque<f32>,
}

impl Fbank {
    pub fn new(dither: f32) -> Self {
        let window = (0..LEN)
            .map(|n| (0.5 - 0.5 * (2.0 * PI * n as f64 / (LEN - 1) as f64).cos()).powf(0.85) as f32)
            .collect();
        let twiddle = (0..FFT / 2)
            .map(|k| {
                let a = -2.0 * PI * k as f64 / FFT as f64;
                (a.cos(), a.sin())
            })
            .collect();
        Self {
            window,
            mel: mel_banks(),
            twiddle,
            dither,
            rng: 0x9E37_79B9_7F4A_7C15,
            pending: VecDeque::with_capacity(LEN + SHIFT * 4),
        }
    }

    pub fn reset(&mut self) {
        self.pending.clear();
    }

    /// Appends samples and hands each complete frame's features to `out`.
    pub fn push(&mut self, pcm: &[i16], mut out: impl FnMut(&[f32; BINS])) {
        self.pending.extend(pcm.iter().map(|&s| f32::from(s)));
        while self.pending.len() >= LEN {
            let mut frame: Vec<f32> = self.pending.range(..LEN).copied().collect();
            self.pending.drain(..SHIFT);
            out(&self.features(&mut frame));
        }
    }

    fn features(&mut self, frame: &mut [f32]) -> [f32; BINS] {
        if self.dither != 0.0 {
            for x in frame.iter_mut() {
                *x += self.gauss() * self.dither;
            }
        }
        let mean = frame.iter().sum::<f32>() / LEN as f32;
        frame.iter_mut().for_each(|x| *x -= mean);
        for i in (1..LEN).rev() {
            frame[i] -= PREEMPH * frame[i - 1];
        }
        frame[0] -= PREEMPH * frame[0];
        let mut re = [0f64; FFT];
        let mut im = [0f64; FFT];
        for (r, (x, w)) in re.iter_mut().zip(frame.iter().zip(&self.window)) {
            *r = f64::from(x * w);
        }
        fft(&mut re, &mut im, &self.twiddle);
        let power: Vec<f32> = (0..FFT / 2)
            .map(|k| (re[k] * re[k] + im[k] * im[k]) as f32)
            .collect();
        let mut out = [0f32; BINS];
        for (o, bank) in out.iter_mut().zip(&self.mel) {
            let e: f32 = bank.iter().zip(&power).map(|(w, p)| w * p).sum();
            *o = e.max(f32::EPSILON).ln();
        }
        out
    }

    /// Standard normal, Box–Muller over xorshift.
    fn gauss(&mut self) -> f32 {
        let mut uniform = || {
            self.rng ^= self.rng << 13;
            self.rng ^= self.rng >> 7;
            self.rng ^= self.rng << 17;
            ((self.rng >> 11) as f64 + 1.0) / (1u64 << 53) as f64
        };
        let (u, v) = (uniform(), uniform());
        ((-2.0 * u.ln()).sqrt() * (2.0 * PI * v).cos()) as f32
    }
}

fn mel(hz: f64) -> f64 {
    1127.0 * (1.0 + hz / 700.0).ln()
}

fn mel_banks() -> Vec<[f32; FFT / 2]> {
    let (low, high) = (mel(LOW_HZ), mel(RATE / 2.0));
    let delta = (high - low) / (BINS + 1) as f64;
    let mut banks = vec![[0f32; FFT / 2]; BINS];
    for (b, bank) in banks.iter_mut().enumerate() {
        let left = low + b as f64 * delta;
        let (center, right) = (left + delta, left + 2.0 * delta);
        for (k, w) in bank.iter_mut().enumerate() {
            let m = mel(RATE / FFT as f64 * k as f64);
            let up = (m - left) / (center - left);
            let down = (right - m) / (right - center);
            *w = up.min(down).max(0.0) as f32;
        }
    }
    banks
}

/// In-place radix-2 FFT.
fn fft(re: &mut [f64; FFT], im: &mut [f64; FFT], twiddle: &[(f64, f64)]) {
    let bits = FFT.trailing_zeros();
    for i in 0..FFT {
        let j = i.reverse_bits() >> (usize::BITS - bits);
        if j > i {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let mut size = 2;
    while size <= FFT {
        let step = FFT / size;
        for start in (0..FFT).step_by(size) {
            for k in 0..size / 2 {
                let (c, s) = twiddle[k * step];
                let (a, b) = (start + k, start + k + size / 2);
                let tr = re[b] * c - im[b] * s;
                let ti = re[b] * s + im[b] * c;
                re[b] = re[a] - tr;
                im[b] = im[a] - ti;
                re[a] += tr;
                im[a] += ti;
            }
        }
        size *= 2;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_kaldi_without_dither() {
        // torchaudio.compliance.kaldi.fbank(dither=0) of the same chirp.
        let pcm: Vec<i16> = (0..1_000)
            .map(|n| {
                let t = n as f64 / RATE;
                (8_000.0 * (2.0 * PI * (300.0 + 2_000.0 * t) * t).sin()) as i16
            })
            .collect();
        let mut frames = Vec::new();
        Fbank::new(0.0).push(&pcm, |f| frames.push(*f));
        assert_eq!(frames.len(), 4);
        let want: &[(usize, usize, f32)] = include!("fixtures/fbank_chirp.in");
        for &(t, b, v) in want {
            assert!(
                (frames[t][b] - v).abs() < 2e-3,
                "{t} {b}: {} vs {v}",
                frames[t][b]
            );
        }
    }

    #[test]
    fn dither_is_standard_normal() {
        let mut f = Fbank::new(1.0);
        let xs: Vec<f32> = (0..20_000).map(|_| f.gauss()).collect();
        let mean = xs.iter().sum::<f32>() / xs.len() as f32;
        let var = xs.iter().map(|x| (x - mean).powi(2)).sum::<f32>() / xs.len() as f32;
        assert!(
            mean.abs() < 0.03 && (var - 1.0).abs() < 0.05,
            "{mean} {var}"
        );
    }
}
