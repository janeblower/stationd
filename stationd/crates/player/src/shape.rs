//! What the player does to a stream's sound: its speed, loudness and the
//! equalizer.

use stationd_helpers::audio::Resampler;
use stationd_helpers::dsp::Biquad;
use tokio::sync::watch;

/// Of the shaped sound, interleaved stereo.
pub(crate) const RATE: u32 = 48_000;
pub(crate) const CHANNELS: usize = 2;

/// Centres and bandwidths of the 5-band equalizer (Yandex app / GStreamer
/// `equalizer-nbands`), Hz. Band 0 is a low-shelf, bands 1..4 are peaking,
/// and band 4 is a high-shelf.
const BANDS_HZ: [f64; 5] = [60.0, 230.0, 910.0, 3_600.0, 14_000.0];
const BANDS_WIDTH_HZ: [f64; 5] = [90.0, 340.0, 1_340.0, 5_200.0, 13_000.0];
const MAX_BAND_DB: f64 = 12.0;
const GAIN_DB: std::ops::RangeInclusive<f64> = -24.0..=20.0;
/// `yio_mono_attenuator` scales mono media by 0.707 (-3.01 dB) before
/// upmixing to stereo so perceived loudness matches stereo streams.
const MONO_ATTENUATION: f64 = 0.707;
const SPEED: std::ops::RangeInclusive<f64> = 0.5..=2.0;
const LOWEST_RATE: u32 = 4_000;

/// What the user sets while a stream plays.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Settings {
    /// dB.
    pub bands: [f64; 5],
    pub speed: f64,
}

pub(crate) struct Shaper {
    settings: watch::Receiver<Settings>,
    gain: f64,
    speed: f64,
    /// `None` when flat; `(preamp, bands)` matches `maind`'s
    /// `equalizer-preamp` + GStreamer `equalizer-nbands`.
    equalizer: Option<(f64, [[Biquad; 5]; CHANNELS])>,
    resamplers: Option<(u32, [Resampler; CHANNELS])>,
}

impl Shaper {
    /// `gain_db` normalises the loudness of the stream.
    pub fn new(gain_db: f64, mut settings: watch::Receiver<Settings>) -> Self {
        settings.mark_changed();
        Self {
            settings,
            gain: 10f64.powf(gain_db.clamp(*GAIN_DB.start(), *GAIN_DB.end()) / 20.0),
            speed: 1.0,
            equalizer: None,
            resamplers: None,
        }
    }

    /// Takes `pcm` interleaved over `channels` to stereo at [`RATE`]; mono
    /// goes to both sides attenuated by [`MONO_ATTENUATION`], channels past
    /// two are dropped.
    pub fn run(&mut self, pcm: &[i16], rate: u32, channels: usize) -> Vec<i16> {
        if self.settings.has_changed().unwrap_or(false) {
            let Settings { bands, speed } = *self.settings.borrow_and_update();
            self.speed = speed.clamp(*SPEED.start(), *SPEED.end());
            self.equalizer = equalizer(bands);
        }
        let mut stereo = self.stereo(pcm, at_speed(rate, self.speed), channels);
        let mono_scale = if channels == 1 { MONO_ATTENUATION } else { 1.0 };
        self.filter(&mut stereo, mono_scale);
        stereo
    }

    fn stereo(&mut self, pcm: &[i16], rate: u32, channels: usize) -> Vec<i16> {
        if self.resamplers.as_ref().is_none_or(|(r, _)| *r != rate) {
            let new = std::array::from_fn(|_| Resampler::new(rate, RATE));
            self.resamplers = Some((rate, new));
        }
        let Some((_, resamplers)) = &mut self.resamplers else {
            return Vec::new();
        };
        let mut side = 0;
        let [left, right] = resamplers.each_mut().map(|resampler| {
            let plane = pcm.iter().skip(side).step_by(channels);
            side = (side + 1).min(channels - 1);
            resampler.push(&plane.copied().collect::<Vec<_>>())
        });
        left.into_iter()
            .zip(right)
            .flat_map(|(l, r)| [l, r])
            .collect()
    }

    fn filter(&mut self, stereo: &mut [i16], mono_scale: f64) {
        let preamp = self.equalizer.as_ref().map_or(1.0, |(p, _)| *p);
        let scale = self.gain * mono_scale * preamp;
        if self.equalizer.is_none() && scale == 1.0 {
            return;
        }
        for frame in stereo.as_chunks_mut::<CHANNELS>().0 {
            for (side, sample) in frame.iter_mut().enumerate() {
                let mut x = f64::from(*sample) * scale;
                if let Some((_, sides)) = &mut self.equalizer {
                    for band in &mut sides[side] {
                        x = band.run(x);
                    }
                }
                *sample = x.round().clamp(f64::from(i16::MIN), f64::from(i16::MAX)) as i16;
            }
        }
    }
}

/// The rate at which `rate` plays `speed` times as fast; the pitch moves too.
fn at_speed(rate: u32, speed: f64) -> u32 {
    if speed == 1.0 {
        return rate;
    }
    // A whole hundred keeps the resampler on its table of taps: computed for
    // each sample they are too slow for the speaker.
    let hundreds = (f64::from(rate) * speed / 100.0).round() as u32;
    (hundreds * 100).max(LOWEST_RATE)
}

/// `maind`'s `preventClipping` preamp: `1.0 / mean(10^(gain_i / 20))` when
/// the average linear band gain exceeds unity.
fn equalizer_preamp(bands: [f64; 5]) -> f64 {
    let sum: f64 = bands
        .iter()
        .map(|&db| 10f64.powf(db.clamp(-MAX_BAND_DB, MAX_BAND_DB) / 20.0))
        .sum();
    let avg = sum / bands.len() as f64;
    if avg > 1.0 { 1.0 / avg } else { 1.0 }
}

fn equalizer(bands: [f64; 5]) -> Option<(f64, [[Biquad; 5]; CHANNELS])> {
    let audible = bands.iter().any(|db| db.abs() >= 1e-3);
    audible.then(|| {
        let rate = f64::from(RATE);
        let preamp = equalizer_preamp(bands);
        let filters = std::array::from_fn(|i| {
            let db = bands[i].clamp(-MAX_BAND_DB, MAX_BAND_DB);
            let (freq, width) = (BANDS_HZ[i], BANDS_WIDTH_HZ[i]);
            match i {
                0 => Biquad::gst_low_shelf(rate, freq, width, db),
                4 => Biquad::gst_high_shelf(rate, freq, width, db),
                _ => Biquad::gst_peaking(rate, freq, width, db),
            }
        });
        (preamp, [filters; CHANNELS])
    })
}

#[cfg(test)]
mod tests {
    use std::f64::consts::TAU;

    use super::*;

    const FLAT: Settings = Settings {
        bands: [0.0; 5],
        speed: 1.0,
    };

    fn shaper(gain_db: f64) -> (Shaper, watch::Sender<Settings>) {
        let (tx, settings) = watch::channel(FLAT);
        (Shaper::new(gain_db, settings), tx)
    }

    fn peak(pcm: &[i16]) -> i32 {
        let half = &pcm[pcm.len() / 2..];
        half.iter()
            .map(|s| i32::from(s.unsigned_abs()))
            .max()
            .unwrap()
    }

    #[test]
    fn every_channel_layout_becomes_stereo() {
        let (mut shaper, _tx) = shaper(0.0);
        // Mono is attenuated by yio_mono_attenuator (0.707) before stereo duplication.
        assert_eq!(
            shaper.run(&[1_000, 2_000, 3_000], RATE, 1),
            [707, 707, 1_414, 1_414, 2_121, 2_121]
        );
        assert_eq!(shaper.run(&[1, 2, 3, 4], RATE, 2), [1, 2, 3, 4]);
        assert_eq!(shaper.run(&[1, 2, 9, 3, 4, 9], RATE, 3), [1, 2, 3, 4]);
    }

    #[test]
    fn loudness_and_the_equalizer_change_a_tone() {
        let tone: Vec<i16> = (0..RATE)
            .flat_map(|i| {
                let s = ((TAU * 230.0 * f64::from(i) / f64::from(RATE)).sin() * 4_000.0) as i16;
                [s, s]
            })
            .collect();
        let (mut quiet, _tx) = shaper(-6.0);
        assert!((peak(&quiet.run(&tone, RATE, 2)) - 2_005).abs() < 10);
        let (mut live, tx) = shaper(0.0);
        assert!((peak(&live.run(&tone, RATE, 2)) - 4_000).abs() < 10);
        tx.send_modify(|s| s.bands[1] = 6.0);
        // With maind's preventClipping preamp: avg = (4*1 + 10^(6/20))/5 ~= 1.199,
        // preamp ~= 0.834, so net boost at 230 Hz is 10^(6/20) * 0.834 ~= 1.664x (~6656).
        let boosted = peak(&live.run(&tone, RATE, 2));
        assert!((6_400..6_900).contains(&boosted), "boosted={boosted}");
        tx.send_modify(|s| s.bands[1] = 0.0);
        assert_eq!(live.run(&[1_000, -1_000], RATE, 2), [1_000, -1_000]);
    }

    #[test]
    fn equalizer_preamp_matches_maind_prevent_clipping() {
        assert!((equalizer_preamp([0.0; 5]) - 1.0).abs() < 1e-12);
        assert!((equalizer_preamp([-6.0, -3.0, 0.0, -3.0, -6.0]) - 1.0).abs() < 1e-12);
        // All bands at +6 dB: avg = 10^(6/20), preamp = 10^(-6/20) -> unity net gain.
        let p = equalizer_preamp([6.0; 5]);
        assert!((p - 10f64.powf(-6.0 / 20.0)).abs() < 1e-12);
    }

    #[test]
    fn a_speed_takes_effect_live() {
        let (mut shaper, tx) = shaper(0.0);
        let second = vec![0; 44_100];
        for (speed, want) in [(1.0, 1.0), (2.0, 0.5), (0.5, 2.0), (9.0, 0.5), (1.1, 0.909)] {
            tx.send_modify(|s| s.speed = speed);
            let frames = shaper.run(&second, 44_100, 1).len() / CHANNELS;
            let played = frames as f64 / f64::from(RATE);
            assert!((played - want).abs() < 0.01, "x{speed}: {played} s");
        }
        assert_eq!(at_speed(22_050, 1.0), 22_050);
        assert_eq!(at_speed(44_100, 1.1), 48_500);
    }

    #[test]
    fn a_loud_track_saturates_instead_of_wrapping() {
        let square: Vec<i16> = (0..4_410)
            .map(|i| if i / 50 % 2 == 0 { i16::MAX } else { i16::MIN })
            .collect();
        let (mut shaper, _tx) = shaper(6.0);
        let out = shaper.run(&square, 44_100, 1);
        assert!(out.contains(&i16::MAX) && out.contains(&i16::MIN));
        for (i, frame) in out.chunks(CHANNELS).enumerate().take(4_000).skip(100) {
            let at = i * 44_100 / RATE as usize;
            let near = &square[at - 3..=at + 3];
            if near.iter().all(|&x| x == near[0]) {
                assert_eq!(frame[0].signum(), near[0].signum(), "frame {i}");
            }
        }
    }
}
