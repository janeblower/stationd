//! Ambient SPL adaptive volume (`smart_volume` in `quasar.cfg`).
//!
//! Measures ambient room noise from live 16 kHz microphone PCM frames using
//! the model's calibration ([`SmartVolumeSpec`]) and what all models share
//! (`splQuantile = 0.15`, `soundWindowSize = 256`, `skipFrames = 31`,
//! `volumeChangeDisableTimeout = 300s`), and recommends a target Alice TTS
//! volume level (0–10) via `percentThresholds` when enabled.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use stationd_core::legacy::profile::SmartVolumeSpec;

const SPL_CALIB_SILENCE: f64 = -150.0;
const SPL_QUANTILE: f64 = 0.15;
const SOUND_WINDOW_SIZE: usize = 256;
const MAX_SPL_HISTORY: usize = 64;
const MANUAL_DISABLE_TIMEOUT: Duration = Duration::from_secs(300);

struct Inner {
    enabled: bool,
    spls: VecDeque<f64>,
    manual_until: Option<Instant>,
}

/// Thread-safe ambient SPL tracker and adaptive volume recommender.
pub struct SmartVolume {
    spec: SmartVolumeSpec,
    inner: Mutex<Inner>,
}

impl SmartVolume {
    pub fn new(spec: SmartVolumeSpec, enabled: bool) -> Self {
        Self {
            spec,
            inner: Mutex::new(Inner {
                enabled,
                spls: VecDeque::with_capacity(MAX_SPL_HISTORY),
                manual_until: None,
            }),
        }
    }

    pub fn set_enabled(&self, enabled: bool) {
        if let Ok(mut g) = self.inner.lock() {
            g.enabled = enabled;
        }
    }

    /// Marks a manual volume change (suppresses adaptation for `300s`).
    pub fn note_manual_change(&self) {
        if let Ok(mut g) = self.inner.lock() {
            g.manual_until = Some(Instant::now() + MANUAL_DISABLE_TIMEOUT);
        }
    }

    /// Feeds 16 kHz mono PCM samples (e.g. from the microphone before a reply).
    pub fn observe_pcm(&self, pcm: &[i16]) {
        let Ok(mut g) = self.inner.lock() else {
            return;
        };
        for chunk in pcm.as_chunks::<SOUND_WINDOW_SIZE>().0 {
            let spl = frame_spl(&self.spec, chunk);
            if g.spls.len() >= MAX_SPL_HISTORY {
                g.spls.pop_front();
            }
            g.spls.push_back(spl);
        }
    }

    /// Recommends an adapted speaker volume level (`0..=10`) for `current_level`
    /// given the measured ambient SPL, or `None` if no change should be applied.
    pub fn recommend_level(&self, current_level: u8) -> Option<u8> {
        let g = self.inner.lock().ok()?;
        if !g.enabled || g.spls.is_empty() {
            return None;
        }
        if g.manual_until.is_some_and(|until| Instant::now() < until) {
            return None;
        }
        let mut sorted: Vec<f64> = g.spls.iter().copied().collect();
        sorted.sort_by(f64::total_cmp);
        let idx = ((sorted.len() as f64 - 1.0) * SPL_QUANTILE)
            .round()
            .clamp(0.0, (sorted.len() - 1) as f64) as usize;
        let spl = sorted[idx];
        recommend_from_table(&self.spec, current_level, spl)
    }
}

/// Computes calibrated SPL (dB) for a 256-sample 16-bit PCM window.
pub fn frame_spl(spec: &SmartVolumeSpec, samples: &[i16]) -> f64 {
    if samples.is_empty() {
        return SPL_CALIB_SILENCE + spec.spl_calib_shift;
    }
    let sum_sq: f64 = samples
        .iter()
        .map(|&s| {
            let n = f64::from(s) / 32768.0;
            n * n
        })
        .sum();
    let rms = (sum_sq / samples.len() as f64).sqrt();
    let dbfs = if rms > 1e-10 {
        20.0 * rms.log10()
    } else {
        SPL_CALIB_SILENCE
    };
    (dbfs + spec.spl_calib_shift).max(0.0)
}

/// Maps `(current_level 0..=10, ambient_spl_db)` -> optional target level `0..=10`
/// using the model's `percentThresholds` table.
pub fn recommend_from_table(spec: &SmartVolumeSpec, current_level: u8, spl_db: f64) -> Option<u8> {
    let cur_pct = f64::from(current_level.min(10)) * 10.0;
    let (_, rules) = spec
        .percent_thresholds
        .iter()
        .find(|(from, _)| cur_pct <= *from)
        .or_else(|| spec.percent_thresholds.last())?;
    for &(upper, target_pct) in *rules {
        if upper.is_none_or(|t| spl_db <= t) {
            return target_pct.map(|p| (p / 10).min(10));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use stationd_core::legacy::profile::{CUCUMBER, YANDEXMICRO};

    #[test]
    fn percent_threshold_table_matches_quasar_cfg() {
        let recommend = |level, spl| recommend_from_table(&YANDEXMICRO.smart_volume, level, spl);
        // Level 0 always boosts to level 1 (10%)
        assert_eq!(recommend(0, 20.0), Some(1));
        // Level 1 in quiet room (20 dB <= 27.85) stays unchanged; noisy (35 dB) -> level 3
        assert_eq!(recommend(1, 20.0), None);
        assert_eq!(recommend(1, 35.0), Some(3));
        // Level 10 in quiet room (40 dB <= 62.85) softens to level 8; loud (70 dB) stays 10
        assert_eq!(recommend(10, 40.0), Some(8));
        assert_eq!(recommend(10, 70.0), None);
    }

    #[test]
    fn midi_goes_by_its_own_calibration() {
        let recommend = |level, spl| recommend_from_table(&CUCUMBER.smart_volume, level, spl);
        assert_eq!(recommend(1, 35.0), None);
        assert_eq!(recommend(1, 37.0), Some(3));
        assert_eq!(recommend(8, 55.0), Some(6));
        assert_eq!(recommend(10, 69.0), Some(8));
        assert_eq!(recommend(10, 70.0), None);

        let full_scale = [i16::MIN; SOUND_WINDOW_SIZE];
        assert_eq!(frame_spl(&CUCUMBER.smart_volume, &full_scale), 121.8);
        assert_eq!(frame_spl(&YANDEXMICRO.smart_volume, &full_scale), 125.3);
    }

    #[test]
    fn smart_volume_observes_pcm_and_respects_manual_cooldown() {
        let sv = SmartVolume::new(YANDEXMICRO.smart_volume, true);
        // Very quiet room (~0) -> level 10 softens to 8
        sv.observe_pcm(&vec![2i16; SOUND_WINDOW_SIZE * 4]);
        assert_eq!(sv.recommend_level(10), Some(8));

        // Manual change disables adaptation for 300s
        sv.note_manual_change();
        assert_eq!(sv.recommend_level(10), None);
    }
}
