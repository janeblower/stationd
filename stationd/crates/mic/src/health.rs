//! Stock `HealthiestMicChooser` (`RMS_CORRELATION` mode) from
//! `libyandex_evil.so`: selects one healthy omni microphone (defaulting to the
//! preset's `defaultOmniMicIndex`) instead of averaging all microphones,
//! avoiding off-axis spatial comb filtering.

use std::collections::VecDeque;

use stationd_helpers::journal::log;

const ALPHA: f32 = 0.99;
const HISTORY_SIZE: usize = 35;
const MIN_SURE_MEDIAN: f32 = 0.002_136_23;
const MIN_SURE_MAX_CORR: f32 = 0.30;
const MIC_SWITCH_THRESHOLD: f32 = 0.20;
/// Relative RMS bounds around the median to treat a microphone as alive and
/// unsaturated (20 dB below to 20 dB above median RMS).
const MIN_RMS_RATIO: f32 = 0.1;
const MAX_RMS_RATIO: f32 = 10.0;

pub struct HealthiestMic {
    mics: usize,
    selected: usize,
    seeded: bool,
    ema_rms: Vec<f32>,
    /// Row-major `mics * mics` smoothed pairwise Pearson correlation.
    ema_corr: Vec<f32>,
    history: VecDeque<usize>,
    sorted: Vec<f32>,
    // Scratch buffers reused across chunks.
    means: Vec<f64>,
    vars: Vec<f64>,
    covs: Vec<f64>,
}

impl HealthiestMic {
    pub fn new(mics: usize, default_mic: usize) -> Self {
        let selected = default_mic.min(mics.saturating_sub(1));
        Self {
            mics,
            selected,
            seeded: false,
            ema_rms: vec![0.0; mics],
            ema_corr: vec![0.0; mics * mics],
            history: VecDeque::with_capacity(HISTORY_SIZE),
            sorted: vec![0.0; mics],
            means: vec![0.0; mics],
            vars: vec![0.0; mics],
            covs: vec![0.0; mics * mics],
        }
    }

    pub fn selected(&self) -> usize {
        self.selected
    }

    /// Updates RMS and pairwise correlations from interleaved `pcm` frames of
    /// `channels` samples (`mics` microphones first). Returns `true` when the
    /// chosen microphone changed so the caller can reset AEC.
    pub fn update(&mut self, pcm: &[i16], channels: usize) -> bool {
        let frames = pcm.len() / channels;
        if frames == 0 || self.mics <= 1 {
            return false;
        }
        let n = frames as f64;
        self.means.fill(0.0);
        for frame in pcm.chunks_exact(channels) {
            for (m, mean) in self.means.iter_mut().enumerate() {
                *mean += f64::from(frame[m]) / 32768.0;
            }
        }
        for mean in &mut self.means {
            *mean /= n;
        }

        self.vars.fill(0.0);
        self.covs.fill(0.0);
        for frame in pcm.chunks_exact(channels) {
            for i in 0..self.mics {
                let xi = f64::from(frame[i]) / 32768.0 - self.means[i];
                self.vars[i] += xi * xi;
                for j in (i + 1)..self.mics {
                    let xj = f64::from(frame[j]) / 32768.0 - self.means[j];
                    self.covs[i * self.mics + j] += xi * xj;
                }
            }
        }

        let mut rms = [0.0f32; 8];
        let mut any_signal = false;
        for (i, &var) in self.vars.iter().enumerate() {
            let r = (var / n).max(0.0).sqrt() as f32;
            rms[i] = r;
            any_signal |= r >= MIN_SURE_MEDIAN * 0.25;
        }
        if !any_signal {
            return false;
        }

        let alpha = if self.seeded { ALPHA } else { 0.0 };
        self.seeded = true;
        for (ema, &r) in self.ema_rms.iter_mut().zip(&rms[..self.mics]) {
            *ema = alpha * *ema + (1.0 - alpha) * r;
        }
        for i in 0..self.mics {
            self.ema_corr[i * self.mics + i] = 1.0;
            for j in (i + 1)..self.mics {
                let denom = (self.vars[i] * self.vars[j]).sqrt();
                let corr = if denom > 1e-12 {
                    (self.covs[i * self.mics + j] / denom).clamp(-1.0, 1.0) as f32
                } else {
                    0.0
                };
                let idx_ij = i * self.mics + j;
                let idx_ji = j * self.mics + i;
                let smoothed = alpha * self.ema_corr[idx_ij] + (1.0 - alpha) * corr;
                self.ema_corr[idx_ij] = smoothed;
                self.ema_corr[idx_ji] = smoothed;
            }
        }

        self.sorted.copy_from_slice(&self.ema_rms);
        self.sorted.sort_unstable_by(f32::total_cmp);
        let median = (self.sorted[(self.mics - 1) / 2] + self.sorted[self.mics / 2]) / 2.0;
        let max_rms = self.sorted[self.mics - 1];
        if median < MIN_SURE_MEDIAN && max_rms < MIN_SURE_MEDIAN {
            return false;
        }

        let mut valid = [false; 8];
        let mut valid_count = 0usize;
        for (i, &r) in self.ema_rms.iter().enumerate() {
            let ok = if median >= MIN_SURE_MEDIAN {
                r >= median * MIN_RMS_RATIO && r <= median * MAX_RMS_RATIO
            } else {
                r >= MIN_SURE_MEDIAN
            };
            valid[i] = ok;
            valid_count += usize::from(ok);
        }
        if valid_count == 0 {
            return false;
        }

        let mut scores = [-1.0f32; 8];
        for i in 0..self.mics {
            if !valid[i] {
                continue;
            }
            if valid_count == 1 {
                scores[i] = 1.0;
                continue;
            }
            let mut max_corr = -1.0f32;
            for (j, &v) in valid[..self.mics].iter().enumerate() {
                if i != j && v {
                    max_corr = max_corr.max(self.ema_corr[i * self.mics + j]);
                }
            }
            scores[i] = max_corr;
        }

        let (best, best_score) = scores[..self.mics]
            .iter()
            .enumerate()
            .max_by(|(_, a), (_, b)| a.total_cmp(b))
            .map(|(i, &s)| (i, s))
            .unwrap_or((self.selected, -1.0));

        let current_score = scores[self.selected];
        let candidate = if !valid[self.selected]
            || (best != self.selected
                && best_score >= MIN_SURE_MAX_CORR
                && best_score > current_score + MIC_SWITCH_THRESHOLD)
        {
            best
        } else {
            self.selected
        };

        if self.history.len() == HISTORY_SIZE {
            self.history.pop_front();
        }
        self.history.push_back(candidate);

        if self.history.len() == HISTORY_SIZE
            && candidate != self.selected
            && self.history.iter().all(|&m| m == candidate)
        {
            self.selected = candidate;
            self.history.clear();
            log(format_args!(
                "capture: healthiest microphone -> {candidate}"
            ));
            return true;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use std::f64::consts::TAU;

    use super::*;

    fn chunk(mics: usize, amps: &[f32], offset: usize) -> Vec<i16> {
        (0..768)
            .flat_map(|n| {
                let s = (TAU * 1000.0 * (offset + n) as f64 / 48_000.0).sin() as f32;
                (0..mics).map(move |m| (amps[m] * s) as i16)
            })
            .collect()
    }

    #[test]
    fn keeps_default_mic_when_healthy_and_switches_when_dead() {
        let mut chooser = HealthiestMic::new(4, 3);
        assert_eq!(chooser.selected(), 3);
        for k in 0..80 {
            let pcm = chunk(4, &[2000.0; 4], k * 768);
            assert!(!chooser.update(&pcm, 4));
        }
        assert_eq!(chooser.selected(), 3);

        // Kill mic 3: chooser must switch away after hysteresis window.
        let mut switched = false;
        for k in 80..600 {
            let pcm = chunk(4, &[2000.0, 2000.0, 2000.0, 0.0], k * 768);
            if chooser.update(&pcm, 4) {
                switched = true;
                break;
            }
        }
        assert!(switched);
        assert_ne!(chooser.selected(), 3);
    }

    #[test]
    fn ignores_brief_glitch_shorter_than_history() {
        let mut chooser = HealthiestMic::new(4, 3);
        for k in 0..40 {
            chooser.update(&chunk(4, &[2000.0; 4], k * 768), 4);
        }
        for k in 40..50 {
            assert!(!chooser.update(&chunk(4, &[2000.0, 2000.0, 2000.0, 0.0], k * 768), 4));
        }
        assert_eq!(chooser.selected(), 3);
    }
}
