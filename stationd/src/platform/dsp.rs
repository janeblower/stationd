//! 5-band stereo peaking equalizer, ReplayGain normalization, and smooth
//! cosine fader for the audio player.

use std::f64::consts::PI;

/// Center frequencies (Hz) of the 5-band Yandex Station equalizer.
pub const EQ_BAND_FREQS: [f64; 5] = [60.0, 230.0, 910.0, 3_600.0, 14_000.0];

#[derive(Clone, Copy, Default)]
struct Biquad {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
    z1: [f64; 2],
    z2: [f64; 2],
}

impl Biquad {
    fn peaking(sample_rate: f64, freq: f64, q: f64, gain_db: f64) -> Self {
        if gain_db.abs() < 1e-3 || freq >= sample_rate * 0.49 {
            return Self {
                b0: 1.0,
                ..Self::default()
            };
        }
        let a = 10f64.powf(gain_db / 40.0);
        let w0 = 2.0 * PI * freq / sample_rate;
        let alpha = w0.sin() / (2.0 * q);
        let cos_w0 = w0.cos();
        let a0 = 1.0 + alpha / a;
        Self {
            b0: (1.0 + alpha * a) / a0,
            b1: (-2.0 * cos_w0) / a0,
            b2: (1.0 - alpha * a) / a0,
            a1: (-2.0 * cos_w0) / a0,
            a2: (1.0 - alpha / a) / a0,
            z1: [0.0; 2],
            z2: [0.0; 2],
        }
    }

    fn process(&mut self, ch: usize, x: f64) -> f64 {
        let y = self.b0 * x + self.z1[ch];
        self.z1[ch] = self.b1 * x - self.a1 * y + self.z2[ch];
        self.z2[ch] = self.b2 * x - self.a2 * y;
        y
    }
}

/// 5-band stereo peaking equalizer + ReplayGain normalization + smooth fader.
pub struct DspChain {
    bands: [Biquad; 5],
    eq_active: bool,
    gain: f64,
    fade_total: u64,
    fade_pos: u64,
    fade_in: bool,
}

impl Default for DspChain {
    fn default() -> Self {
        Self::new(48_000, [0.0; 5], 0.0, 0)
    }
}

impl DspChain {
    pub fn new(
        sample_rate: u32,
        band_gains_db: [f64; 5],
        norm_gain_db: f64,
        fade_in_ms: u32,
    ) -> Self {
        let sr = f64::from(sample_rate.max(8_000));
        let eq_active = band_gains_db.iter().any(|g| g.abs() >= 1e-3);
        let bands = std::array::from_fn(|i| {
            Biquad::peaking(
                sr,
                EQ_BAND_FREQS[i],
                1.2,
                band_gains_db[i].clamp(-12.0, 12.0),
            )
        });
        let gain = 10f64.powf(norm_gain_db.clamp(-24.0, 12.0) / 20.0);
        let fade_total = u64::from(fade_in_ms) * u64::from(sample_rate) / 1000;
        Self {
            bands,
            eq_active,
            gain,
            fade_total,
            fade_pos: 0,
            fade_in: fade_total > 0,
        }
    }

    pub fn set_eq(&mut self, sample_rate: u32, band_gains_db: [f64; 5], preamp_db: f64) {
        let sr = f64::from(sample_rate.max(8_000));
        self.eq_active = band_gains_db.iter().any(|g| g.abs() >= 1e-3);
        self.bands = std::array::from_fn(|i| {
            Biquad::peaking(
                sr,
                EQ_BAND_FREQS[i],
                1.2,
                band_gains_db[i].clamp(-12.0, 12.0),
            )
        });
        self.gain = 10f64.powf(preamp_db.clamp(-24.0, 12.0) / 20.0);
    }

    /// Computes ReplayGain linear dB adjustment from `normalization` metadata
    /// (`integrated_loudness`, `true_peak`, target `-14.0 LUFS`).
    pub fn normalization_db(integrated_loudness: f64, true_peak: f64) -> f64 {
        const TARGET_LUFS: f64 = -14.0;
        let mut db = TARGET_LUFS - integrated_loudness;
        if true_peak > 0.0 {
            let max_db = -20.0 * true_peak.log10();
            db = db.min(max_db);
        }
        db.clamp(-18.0, 6.0)
    }

    /// Processes interleaved stereo `i16` samples in place.
    pub fn process_stereo(&mut self, interleaved: &mut [i16]) {
        let identity_gain = (self.gain - 1.0).abs() < 1e-4;
        if !self.eq_active && identity_gain && !self.fade_in {
            return;
        }
        for frame in interleaved.as_chunks_mut::<2>().0 {
            let fade = if self.fade_in {
                if self.fade_pos >= self.fade_total {
                    self.fade_in = false;
                    1.0
                } else {
                    let t = self.fade_pos as f64 / self.fade_total as f64;
                    self.fade_pos += 1;
                    // Smooth half-cosine ramp
                    0.5 - 0.5 * (PI * t).cos()
                }
            } else {
                1.0
            };
            let g = self.gain * fade;
            for (ch, sample) in frame.iter_mut().enumerate() {
                let mut x = f64::from(*sample) * g;
                if self.eq_active {
                    for b in &mut self.bands {
                        x = b.process(ch, x);
                    }
                }
                *sample = x.round().clamp(f64::from(i16::MIN), f64::from(i16::MAX)) as i16;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dsp_chain_normalizes_fades_and_applies_5band_eq() {
        // Flat EQ + 0 dB gain + 0 fade is exact identity
        let mut dsp = DspChain::default();
        let orig = vec![1000i16, -1000, 4000, -4000];
        let mut buf = orig.clone();
        dsp.process_stereo(&mut buf);
        assert_eq!(buf, orig);

        // Fade-in starts at 0 and reaches full scale
        let mut fading = DspChain::new(48_000, [0.0; 5], 0.0, 10);
        let mut tone = vec![10_000i16; 960 * 2]; // 20 ms stereo
        fading.process_stereo(&mut tone);
        assert_eq!(tone[0], 0);
        assert!(tone[tone.len() - 1] >= 9_990);

        // ReplayGain calculation clamps safely
        let db = DspChain::normalization_db(-8.0, 0.9);
        assert!((db - (-6.0)).abs() < 0.01, "{db}");

        // 5-band boost changes energy on a 230 Hz tone
        let mut eq = DspChain::new(48_000, [0.0, 6.0, 0.0, 0.0, 0.0], 0.0, 0);
        let mut sine: Vec<i16> = (0..4800)
            .flat_map(|i| {
                let s = ((2.0 * PI * 230.0 * i as f64 / 48_000.0).sin() * 4000.0) as i16;
                [s, s]
            })
            .collect();
        eq.process_stereo(&mut sine);
        let peak = sine[2000..].iter().map(|s| s.unsigned_abs()).max().unwrap();
        assert!(peak > 6000, "230 Hz boosted: peak={peak}");
    }
}
