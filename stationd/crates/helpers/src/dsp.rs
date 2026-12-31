//! Filters and measures of a signal.

use std::f64::consts::{PI, TAU};

/// The level of silence, for want of minus infinity.
const SILENCE_DB: f32 = -120.0;

pub fn db(power: f32) -> f32 {
    if power > 0.0 {
        (10.0 * power.log10()).max(SILENCE_DB)
    } else {
        SILENCE_DB
    }
}

pub fn percentile(v: &[f32], p: f32) -> f32 {
    let mut sorted = v.to_vec();
    sorted.sort_by(f32::total_cmp);
    let i = ((sorted.len().saturating_sub(1)) as f32 * p).round() as usize;
    sorted.get(i).copied().unwrap_or(SILENCE_DB)
}

/// A second-order section by the RBJ cookbook, for one channel.
#[derive(Debug, Clone, Copy)]
pub struct Biquad {
    b: [f64; 3],
    a: [f64; 2],
    z: [f64; 2],
}

impl Biquad {
    pub fn low_pass(rate: f64, hz: f64, q: f64) -> Self {
        let (cos, alpha) = angle(rate, hz, q);
        let edge = (1.0 - cos) / 2.0;
        Self::new(
            [edge, 2.0 * edge, edge],
            [1.0 + alpha, -2.0 * cos, 1.0 - alpha],
        )
    }

    pub fn high_pass(rate: f64, hz: f64, q: f64) -> Self {
        let (cos, alpha) = angle(rate, hz, q);
        let edge = (1.0 + cos) / 2.0;
        Self::new(
            [edge, -2.0 * edge, edge],
            [1.0 + alpha, -2.0 * cos, 1.0 - alpha],
        )
    }

    pub fn peaking(rate: f64, hz: f64, q: f64, gain_db: f64) -> Self {
        let (cos, alpha) = angle(rate, hz, q);
        let a = 10f64.powf(gain_db / 40.0);
        Self::new(
            [1.0 + alpha * a, -2.0 * cos, 1.0 - alpha * a],
            [1.0 + alpha / a, -2.0 * cos, 1.0 - alpha / a],
        )
    }

    /// Identity (pass-through) biquad.
    pub fn identity() -> Self {
        Self::new([1.0, 0.0, 0.0], [1.0, 0.0, 0.0])
    }

    /// Peaking EQ biquad matching GStreamer `equalizer-nbands` (`gstiirequalizer.c`).
    pub fn gst_peaking(rate: f64, freq: f64, width: f64, gain_db: f64) -> Self {
        let Some((cos, alpha)) = gst_cos_alpha(rate, freq, width) else {
            return Self::identity();
        };
        let a = 10f64.powf(gain_db / 40.0);
        Self::new(
            [1.0 + alpha * a, -2.0 * cos, 1.0 - alpha * a],
            [1.0 + alpha / a, -2.0 * cos, 1.0 - alpha / a],
        )
    }

    /// Low-shelf EQ biquad matching GStreamer `equalizer-nbands` (`gstiirequalizer.c`).
    pub fn gst_low_shelf(rate: f64, freq: f64, width: f64, gain_db: f64) -> Self {
        let Some((cos, alpha)) = gst_cos_alpha(rate, freq, width) else {
            return Self::identity();
        };
        let a = 10f64.powf(gain_db / 40.0);
        let alpha_s = 2.0 * a.sqrt() * alpha;
        Self::new(
            [
                a * ((a + 1.0) - (a - 1.0) * cos + alpha_s),
                2.0 * a * ((a - 1.0) - (a + 1.0) * cos),
                a * ((a + 1.0) - (a - 1.0) * cos - alpha_s),
            ],
            [
                (a + 1.0) + (a - 1.0) * cos + alpha_s,
                -2.0 * ((a - 1.0) + (a + 1.0) * cos),
                (a + 1.0) + (a - 1.0) * cos - alpha_s,
            ],
        )
    }

    /// High-shelf EQ biquad matching GStreamer `equalizer-nbands` (`gstiirequalizer.c`).
    pub fn gst_high_shelf(rate: f64, freq: f64, width: f64, gain_db: f64) -> Self {
        let Some((cos, alpha)) = gst_cos_alpha(rate, freq, width) else {
            return Self::identity();
        };
        let a = 10f64.powf(gain_db / 40.0);
        let alpha_s = 2.0 * a.sqrt() * alpha;
        Self::new(
            [
                a * ((a + 1.0) + (a - 1.0) * cos + alpha_s),
                -2.0 * a * ((a - 1.0) + (a + 1.0) * cos),
                a * ((a + 1.0) + (a - 1.0) * cos - alpha_s),
            ],
            [
                (a + 1.0) - (a - 1.0) * cos + alpha_s,
                2.0 * ((a - 1.0) - (a + 1.0) * cos),
                (a + 1.0) - (a - 1.0) * cos - alpha_s,
            ],
        )
    }

    fn new(b: [f64; 3], [a0, a1, a2]: [f64; 3]) -> Self {
        Self {
            b: b.map(|x| x / a0),
            a: [a1 / a0, a2 / a0],
            z: [0.0; 2],
        }
    }

    pub fn run(&mut self, x: f64) -> f64 {
        let y = self.b[0] * x + self.z[0];
        self.z[0] = self.b[1] * x - self.a[0] * y + self.z[1];
        self.z[1] = self.b[2] * x - self.a[1] * y;
        y
    }
}

fn angle(rate: f64, hz: f64, q: f64) -> (f64, f64) {
    let (sin, cos) = (TAU * hz / rate).sin_cos();
    (cos, sin / (2.0 * q))
}

/// `gstiirequalizer.c` `calculate_omega` / `calculate_bw` -> `(cos(omega), tan(bw / 2))`.
fn gst_cos_alpha(rate: f64, freq: f64, width: f64) -> Option<(f64, f64)> {
    if width <= 0.0 || rate <= 0.0 {
        return None;
    }
    let omega = if freq / rate >= 0.5 {
        PI
    } else if freq > 0.0 {
        TAU * freq / rate
    } else {
        0.0
    };
    let bw = if width / rate >= 0.5 {
        PI - 1e-8
    } else {
        TAU * width / rate
    };
    Some((omega.cos(), (bw / 2.0).tan()))
}

/// The modified Bessel function of order zero, of a Kaiser window.
pub fn bessel_i0(x: f64) -> f64 {
    let q = x * x / 4.0;
    let (mut term, mut sum) = (1.0, 1.0);
    for k in 1..50 {
        term *= q / f64::from(k * k);
        sum += term;
        if term < sum * 1e-12 {
            break;
        }
    }
    sum
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The filter's gain in dB at `hz`, once it has settled.
    fn gain_at(mut filter: Biquad, hz: f64) -> f64 {
        let power = |x: &[f64]| x.iter().map(|s| s * s).sum::<f64>();
        let x: Vec<f64> = (0..32_000)
            .map(|i| (TAU * hz * f64::from(i) / 16_000.0).sin())
            .collect();
        let y: Vec<f64> = x.iter().map(|&s| filter.run(s)).collect();
        10.0 * (power(&y[16_000..]) / power(&x[16_000..])).log10()
    }

    #[test]
    fn filters_pass_and_stop_what_their_names_say() {
        let q = std::f64::consts::FRAC_1_SQRT_2;
        let low = Biquad::low_pass(16_000.0, 1_000.0, q);
        assert!(gain_at(low, 100.0).abs() < 0.1 && gain_at(low, 5_000.0) < -25.0);
        assert!((gain_at(low, 1_000.0) + 3.0).abs() < 0.1);
        let high = Biquad::high_pass(16_000.0, 1_000.0, q);
        assert!(gain_at(high, 5_000.0).abs() < 0.1 && gain_at(high, 100.0) < -35.0);
        let peak = Biquad::peaking(16_000.0, 1_000.0, 1.0, 6.0);
        assert!((gain_at(peak, 1_000.0) - 6.0).abs() < 0.1 && gain_at(peak, 50.0).abs() < 0.1);
    }

    #[test]
    fn gstreamer_equalizer_biquads_match_shelf_and_peak_responses() {
        let low = Biquad::gst_low_shelf(16_000.0, 300.0, 400.0, 6.0);
        assert!((gain_at(low, 30.0) - 6.0).abs() < 0.3);
        assert!(gain_at(low, 6_000.0).abs() < 0.2);

        let peak = Biquad::gst_peaking(16_000.0, 1_000.0, 800.0, -6.0);
        assert!((gain_at(peak, 1_000.0) + 6.0).abs() < 0.1);
        assert!(gain_at(peak, 50.0).abs() < 0.2);

        let high = Biquad::gst_high_shelf(16_000.0, 4_000.0, 3_000.0, 6.0);
        assert!(gain_at(high, 100.0).abs() < 0.2);
        assert!((gain_at(high, 7_500.0) - 6.0).abs() < 0.4);

        let mut bypass = Biquad::gst_peaking(16_000.0, 1_000.0, 0.0, 12.0);
        assert_eq!(bypass.run(123.0), 123.0);
    }
}
