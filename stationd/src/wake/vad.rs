//! Pure-Rust neural human-speech Voice Activity Detector (VAD) running the
//! stock Yandex `spotter_models/vad/acoustic_model.nnet`
//! (`vad-human-detector-20Oct23-50k-rt-split`, 100 KiB Kaldi nnet3).
//!
//! Runs directly on [`super::fbank::Fbank`] + [`super::nnet::Nnet`] with zero
//! external ML runtime (`libtflite.so` / `libyandex_evil.so` not required),
//! distinguishing real human speech from TV/music/clicks/ambient noise.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use super::fbank::Fbank;
use super::nnet::Nnet;

/// Stock default location of the VAD model on Yandex Station firmware.
pub const VAD_MODEL_DIR: &str = "/system/vendor/quasar/spotter_models/vad";

/// Transitions emitted by [`Vad::feed`] (matching stock `seam-vad-decoder`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VadEvent {
    SpeechStarted,
    SpeechFinished,
}

/// Configuration parsed from `spotter_models/vad/flags.txt` and `words.txt`.
#[derive(Debug, Clone)]
pub struct VadConfig {
    /// Output index of `<speech_finished>` (default `0`).
    pub finished_output: usize,
    /// Output index of `<speech_started>` (default `1`).
    pub started_output: usize,
    /// Posterior probability threshold (`threshold` in `flags.txt`, default `0.9`).
    pub threshold: f32,
    /// Moving-average smoothing window in 10 ms frames (`w-smooth`, default `1`).
    pub smooth: usize,
    /// Consecutive frames above `threshold` required to trigger `SpeechStarted`
    /// (`audio-length-model-threshold`, first value, default `20` = 200 ms).
    pub start_frames: usize,
    /// Consecutive frames above `threshold` required to trigger `SpeechFinished`
    /// (`audio-length-model-threshold`, second value, default `20` = 200 ms).
    pub finish_frames: usize,
    /// Gaussian dither fed to [`Fbank`] (`dither`, default `0.1`).
    pub dither: f32,
}

impl Default for VadConfig {
    fn default() -> Self {
        Self {
            finished_output: 0,
            started_output: 1,
            threshold: 0.9,
            smooth: 1,
            start_frames: 20,
            finish_frames: 20,
            dither: 0.1,
        }
    }
}

impl VadConfig {
    /// Parses stock `flags.txt` and `words.txt`.
    pub fn parse(flags: &str, words: &str) -> Self {
        let mut cfg = Self::default();
        let word_ids: HashMap<&str, usize> = words
            .lines()
            .filter_map(|l| {
                let mut parts = l.split_whitespace();
                let name = parts.next()?;
                let id = parts.next()?.parse().ok()?;
                Some((name, id))
            })
            .collect();
        if let Some(&id) = word_ids.get("<speech_finished>") {
            cfg.finished_output = id;
        }
        if let Some(&id) = word_ids.get("<speech_started>") {
            cfg.started_output = id;
        }

        let flag = |key: &str| {
            flags
                .lines()
                .find_map(|l| l.strip_prefix(key)?.strip_prefix(' '))
                .map(str::trim)
        };
        if let Some(v) = flag("threshold").and_then(|v| v.split(':').next()?.parse::<f32>().ok()) {
            cfg.threshold = v.clamp(0.05, 0.999);
        }
        if let Some(v) = flag("w-smooth").and_then(|v| v.split(':').next()?.parse::<usize>().ok()) {
            cfg.smooth = v.max(1);
        }
        if let Some(v) = flag("dither").and_then(|v| v.parse::<f32>().ok()) {
            cfg.dither = v.max(0.0);
        }
        if let Some(v) = flag("audio-length-model-threshold") {
            let mut nums = v.split(':').filter_map(|p| p.parse::<usize>().ok());
            if let Some(a) = nums.next() {
                cfg.start_frames = a.max(1);
                cfg.finish_frames = nums.next().unwrap_or(a).max(1);
            }
        }
        cfg
    }
}

/// Pure-Rust neural human-speech VAD.
pub struct Vad {
    cfg: VadConfig,
    fbank: Fbank,
    net: Nnet,
    start_window: VecDeque<f32>,
    finish_window: VecDeque<f32>,
    speaking: bool,
    streak: usize,
    last_speech_prob: f32,
}

impl Vad {
    /// Loads a VAD model from `dir` (`acoustic_model.nnet`, `flags.txt`, `words.txt`).
    pub fn load(dir: &Path) -> Result<Self> {
        let read = |name: &str| {
            let p = dir.join(name);
            std::fs::read(&p).with_context(|| format!("{}", p.display()))
        };
        let net = Nnet::parse(&read("acoustic_model.nnet")?)
            .with_context(|| format!("{}", dir.display()))?;
        let flags = String::from_utf8_lossy(&read("flags.txt")?).into_owned();
        let words = String::from_utf8_lossy(&read("words.txt")?).into_owned();
        let cfg = VadConfig::parse(&flags, &words);
        Ok(Self::from_parts(net, cfg))
    }

    /// Loads the speaker's stock VAD model, preferring any OTA update in
    /// `/data/quasar/data/spotter.json` (`type == "vad"`) before falling back
    /// to [`VAD_MODEL_DIR`].
    pub fn load_speaker() -> Result<Self> {
        let dir = super::lookup_custom_spotter(Path::new("/data/quasar/data/spotter.json"), "vad")
            .unwrap_or_else(|| PathBuf::from(VAD_MODEL_DIR));
        Self::load(&dir)
    }

    fn from_parts(net: Nnet, cfg: VadConfig) -> Self {
        let smooth = cfg.smooth.max(1);
        Self {
            fbank: Fbank::new(cfg.dither),
            net,
            start_window: VecDeque::with_capacity(smooth),
            finish_window: VecDeque::with_capacity(smooth),
            speaking: false,
            streak: 0,
            last_speech_prob: 0.0,
            cfg,
        }
    }

    #[cfg(test)]
    pub(crate) fn identity_for_test() -> Self {
        Self::from_parts(Nnet::identity(40), VadConfig::default())
    }

    /// Resets convolution state and speech tracking between utterances.
    pub fn reset(&mut self) {
        self.net.reset();
        self.start_window.clear();
        self.finish_window.clear();
        self.speaking = false;
        self.streak = 0;
        self.last_speech_prob = 0.0;
    }

    /// Whether the detector currently believes human speech is active.
    pub fn is_speaking(&self) -> bool {
        self.speaking
    }

    /// Most recent smoothed `<speech_started>` probability in `[0, 1]`.
    pub fn speech_prob(&self) -> f32 {
        self.last_speech_prob
    }

    /// Feeds 16 kHz mono PCM samples and returns all state transitions observed.
    pub fn feed(&mut self, pcm_16k: &[i16]) -> Vec<VadEvent> {
        let mut frames = Vec::new();
        self.fbank.push(pcm_16k, |f| frames.push(f.to_vec()));
        if frames.is_empty() {
            return Vec::new();
        }
        let scores = self.net.run(frames);
        let mut events = Vec::new();
        for frame in scores {
            let p_start = frame.get(self.cfg.started_output).copied().unwrap_or(0.0);
            let p_finish = frame.get(self.cfg.finished_output).copied().unwrap_or(0.0);
            if let Some(ev) = self.step_scores(p_start, p_finish) {
                events.push(ev);
            }
        }
        events
    }

    /// Advances the `seam-vad-decoder` state machine by one 10 ms frame.
    pub fn step_scores(&mut self, p_start: f32, p_finish: f32) -> Option<VadEvent> {
        let s_start = push_mean(&mut self.start_window, p_start, self.cfg.smooth);
        let s_finish = push_mean(&mut self.finish_window, p_finish, self.cfg.smooth);
        self.last_speech_prob = s_start;

        if !self.speaking {
            if s_start >= self.cfg.threshold {
                self.streak += 1;
                if self.streak >= self.cfg.start_frames {
                    self.speaking = true;
                    self.streak = 0;
                    return Some(VadEvent::SpeechStarted);
                }
            } else {
                self.streak = 0;
            }
        } else if s_finish >= self.cfg.threshold {
            self.streak += 1;
            if self.streak >= self.cfg.finish_frames {
                self.speaking = false;
                self.streak = 0;
                return Some(VadEvent::SpeechFinished);
            }
        } else {
            self.streak = 0;
        }
        None
    }
}

fn push_mean(win: &mut VecDeque<f32>, v: f32, cap: usize) -> f32 {
    if win.len() == cap {
        win.pop_front();
    }
    win.push_back(v);
    win.iter().sum::<f32>() / win.len() as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_stock_vad_flags_and_words() {
        let flags = "\
am-batch-size 1
audio-length-model-threshold 20:20
commands 0:1
dither 0.1
mel-num-bins 40
sample-rate 16000
spotter-type seam-vad-decoder
threshold 0.9
w-smooth 1
";
        let words = "<speech_finished> 0\n<speech_started> 1\n";
        let cfg = VadConfig::parse(flags, words);
        assert_eq!(cfg.finished_output, 0);
        assert_eq!(cfg.started_output, 1);
        assert!((cfg.threshold - 0.9).abs() < 1e-6);
        assert_eq!(cfg.start_frames, 20);
        assert_eq!(cfg.finish_frames, 20);
        assert_eq!(cfg.smooth, 1);
        assert!((cfg.dither - 0.1).abs() < 1e-6);
    }

    #[test]
    fn state_machine_requires_consecutive_frames_for_start_and_finish() {
        let cfg = VadConfig {
            threshold: 0.9,
            smooth: 1,
            start_frames: 3,
            finish_frames: 2,
            ..Default::default()
        };
        let mut vad = Vad::from_parts(Nnet::identity(40), cfg);
        assert!(!vad.is_speaking());

        // 2 frames below start_frames (3) -> no start yet
        assert_eq!(vad.step_scores(0.95, 0.05), None);
        assert_eq!(vad.step_scores(0.95, 0.05), None);
        // Dip resets streak
        assert_eq!(vad.step_scores(0.50, 0.50), None);
        // 3 consecutive speech frames -> SpeechStarted
        assert_eq!(vad.step_scores(0.92, 0.08), None);
        assert_eq!(vad.step_scores(0.95, 0.05), None);
        assert_eq!(vad.step_scores(0.96, 0.04), Some(VadEvent::SpeechStarted));
        assert!(vad.is_speaking());

        // 2 consecutive finished frames -> SpeechFinished
        assert_eq!(vad.step_scores(0.05, 0.95), None);
        assert_eq!(vad.step_scores(0.02, 0.98), Some(VadEvent::SpeechFinished));
        assert!(!vad.is_speaking());
    }

    #[test]
    fn loads_and_runs_stock_vad_model_if_available() {
        let dir = std::env::var_os("STATIOND_VAD_MODEL_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(VAD_MODEL_DIR));
        if !dir.join("acoustic_model.nnet").is_file() {
            return;
        }
        let mut vad = Vad::load(&dir).expect("stock vad nnet3 should load in pure Rust");
        // Feed 0.5 s of silence (8000 samples at 16 kHz)
        let silence = vec![0i16; 8_000];
        let events = vad.feed(&silence);
        assert!(
            events.is_empty(),
            "silence must not trigger SpeechStarted: {events:?}"
        );
        assert!(!vad.is_speaking());
        assert!(
            vad.speech_prob() < 0.5,
            "silence speech prob should be low, got {}",
            vad.speech_prob()
        );
    }
}
