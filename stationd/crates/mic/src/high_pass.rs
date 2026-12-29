//! The fourth-order high-pass filters before the echo canceller.

use std::f32::consts::PI;

use stationd_core::MIC_RATE;

use crate::presets::Preset;

pub enum HighPass {
    /// Of the speaker's library, `RCFilterDesign`.
    Rc([Rc; 4]),
    Butterworth([Biquad; 2]),
}

impl HighPass {
    pub fn new(preset: &Preset) -> Self {
        let hz = preset.hpf_hz;
        if preset.library_dsp {
            Self::Rc([Rc::new(hz); 4])
        } else {
            Self::Butterworth([0.541_196_1, 1.306_563].map(|q| Biquad::new(hz, q)))
        }
    }

    pub fn run(&mut self, x: f32) -> f32 {
        match self {
            Self::Rc(sections) => sections.iter_mut().fold(x, |x, s| s.run(x)),
            Self::Butterworth(sections) => sections.iter_mut().fold(x, |x, s| s.run(x)),
        }
    }
}

/// `H(z) = (1 + alpha) / 2 * (1 - z^-1) / (1 - alpha * z^-1)`, one of four in
/// a row with -3 dB at the given frequency together.
#[derive(Clone, Copy)]
pub struct Rc {
    alpha: f32,
    gain: f32,
    x: f32,
    y: f32,
}

impl Rc {
    fn new(hz: f32) -> Self {
        let scale = (2f32.powf(1.0 / 4.0) - 1.0).sqrt();
        let rc = 1.0 / (2.0 * PI * (hz * scale));
        let alpha = rc / (rc + 1.0 / MIC_RATE as f32);
        Self {
            alpha,
            gain: 0.5 * (1.0 + alpha),
            x: 0.0,
            y: 0.0,
        }
    }

    fn run(&mut self, x: f32) -> f32 {
        self.y = self.alpha * self.y + self.gain * (x - self.x);
        self.x = x;
        self.y
    }
}

/// In `f32`, unlike the one of `helpers`: the canceller was tuned after it.
#[derive(Clone, Copy)]
pub struct Biquad {
    b: [f32; 3],
    a: [f32; 2],
    z: [f32; 2],
}

impl Biquad {
    fn new(hz: f32, q: f32) -> Self {
        let w = 2.0 * PI * hz / MIC_RATE as f32;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stops_dc_and_passes_voice() {
        for name in ["cucumber", "yandexmicro"] {
            let preset = Preset::named(name).unwrap();
            let mut filter = HighPass::new(preset);
            let dc = (0..4000).fold(0.0, |_, _| filter.run(1.0));
            assert!(dc.abs() < 1e-4, "{name}: DC leaked: {dc}");

            let mut filter = HighPass::new(preset);
            let voice: Vec<f32> = (0..4000)
                .map(|n| filter.run((2.0 * PI * 1000.0 * n as f32 / MIC_RATE as f32).sin()))
                .collect();
            let power = voice[2000..].iter().map(|y| y * y).sum::<f32>() / 2000.0;
            let gain = 10.0 * (power / 0.5).log10();
            assert!((-0.5..0.1).contains(&gain), "{name}: 1 kHz at {gain:.2} dB");
        }
    }
}
