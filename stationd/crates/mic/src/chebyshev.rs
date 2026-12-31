//! 16th-order Chebyshev Type I anti-aliasing low-pass filter (`0.1 dB`
//! passband ripple) for decimation, matching `libyandex_evil.so`'s
//! `CHEBYSHEV_TYPE_I` downsampler.

use std::f64::consts::PI;

const ORDER: usize = 16;
const SECTIONS: usize = ORDER / 2;
const PASSBAND_RIPPLE_DB: f64 = 0.1;
/// Passband edge as a fraction of the output Nyquist frequency (`8 kHz` at
/// `16 kHz` output -> `7.2 kHz` passband, >60 dB stopband past `8 kHz`).
const PASSBAND_NYQUIST_RATIO: f64 = 0.90;

/// One second-order section in Direct Form II Transposed (`f64` state for
/// stability at 16th order).
#[derive(Clone, Copy)]
struct Sos {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
    z1: f64,
    z2: f64,
}

impl Sos {
    fn run(&mut self, x: f64) -> f64 {
        let y = self.b0 * x + self.z1;
        self.z1 = self.b1 * x - self.a1 * y + self.z2;
        self.z2 = self.b2 * x - self.a2 * y;
        y
    }
}

/// 8 cascaded biquads implementing a 16th-order Chebyshev Type I low-pass
/// filter for decimation by `factor` (e.g. `3` for `48 kHz -> 16 kHz`).
#[derive(Clone)]
pub struct Chebyshev16 {
    sections: [Sos; SECTIONS],
}

impl Chebyshev16 {
    pub fn decimation(factor: usize) -> Self {
        debug_assert!(factor >= 2);
        // Normalized cutoff fc / fs = (PASSBAND_NYQUIST_RATIO / 2) / factor.
        let fc_norm = PASSBAND_NYQUIST_RATIO / (2.0 * factor as f64);
        let wc = (PI * fc_norm).tan();
        let eps = (10f64.powf(PASSBAND_RIPPLE_DB / 10.0) - 1.0).sqrt();
        let v0 = (1.0 / eps).asinh() / ORDER as f64;
        let sinh_v0 = v0.sinh();
        let cosh_v0 = v0.cosh();
        // Even-order Chebyshev Type I has DC gain 1 / sqrt(1 + eps^2) so the
        // passband stays strictly in [-PASSBAND_RIPPLE_DB, 0.0] dB.
        let dc_gain = 1.0 / (1.0 + eps * eps).sqrt();

        let sections = std::array::from_fn(|k| {
            let theta = PI * (2 * k + 1) as f64 / (2 * ORDER) as f64;
            let re = -wc * sinh_v0 * theta.sin();
            let im = wc * cosh_v0 * theta.cos();
            let r2 = re * re + im * im;
            let a0 = 1.0 - 2.0 * re + r2;
            let scale = if k == 0 { dc_gain } else { 1.0 };
            Sos {
                b0: scale * r2 / a0,
                b1: scale * 2.0 * r2 / a0,
                b2: scale * r2 / a0,
                a1: 2.0 * (r2 - 1.0) / a0,
                a2: (1.0 + 2.0 * re + r2) / a0,
                z1: 0.0,
                z2: 0.0,
            }
        });
        Self { sections }
    }

    pub fn run(&mut self, x: f32) -> f32 {
        let mut y = f64::from(x);
        for s in &mut self.sections {
            y = s.run(y);
        }
        y as f32
    }
}

#[cfg(test)]
mod tests {
    use std::f64::consts::TAU;

    use super::*;

    fn gain_db(factor: usize, rate: f64, hz: f64) -> f64 {
        let mut filter = Chebyshev16::decimation(factor);
        let len = 24_000usize;
        let mut in_p = 0.0;
        let mut out_p = 0.0;
        for n in 0..len {
            let x = (TAU * hz * n as f64 / rate).sin();
            let y = f64::from(filter.run(x as f32));
            if n >= len / 2 {
                in_p += x * x;
                out_p += y * y;
            }
        }
        10.0 * ((out_p / in_p) + 1e-20).log10()
    }

    #[test]
    fn passband_is_flat_within_ripple_and_stopband_is_deep() {
        for hz in [100.0, 1_000.0, 3_000.0, 6_000.0, 7_000.0] {
            let g = gain_db(3, 48_000.0, hz);
            assert!((-0.15..=0.05).contains(&g), "passband {hz} Hz: {g:.2} dB");
        }
        for hz in [8_200.0, 10_000.0, 16_000.0, 22_000.0] {
            let g = gain_db(3, 48_000.0, hz);
            assert!(g < -55.0, "stopband {hz} Hz: {g:.2} dB");
        }
    }
}
