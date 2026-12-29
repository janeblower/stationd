//! Filters and measures of a signal.

use std::f64::consts::TAU;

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
}
