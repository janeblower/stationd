//! A stock spotter run by stationd: fbank, the net, then the stock `chen14`
//! smoothing, multi-word windowing, peak detection, and thresholds.

use std::collections::{HashMap, VecDeque};
use std::path::Path;

use anyhow::{Context, Result, ensure};

use crate::fbank::{BINS, Fbank};
use crate::model::{Flags, NET, read};
use crate::nnet::Nnet;

/// Default refractory interval in 10 ms frames when
/// `interval-after-last-activation` is not specified in `flags.txt`: 1 second.
const DEFAULT_REFRACTORY: usize = 100;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Metric {
    Geometric,
    Minimum,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HitAtPeak {
    Off,
    Hit,
    Subhit,
}

pub struct Detector {
    pub words: Vec<Word>,
    net: Nnet,
    fbank: Fbank,
    /// Every word's smoothing and `w-max` history starts over after any hit.
    zero_after_hit: bool,
}

pub struct Word {
    pub name: String,
    /// Output indices of the net that form this command (1 for single-word
    /// phrases, >1 for multi-word commands like `18,20`).
    outputs: Vec<usize>,
    scorer: Scorer,
}

pub struct Hit {
    pub word: String,
    pub score: f32,
}

impl Detector {
    pub fn load(dir: &Path) -> Result<Self> {
        let flags = Flags::read(dir)?;
        let names = read(dir, "words.txt")?;
        let smooth = flags.get("w-smooth").unwrap_or(1).max(1);
        let w_max = flags.get("w-max").unwrap_or(1).max(1);
        let refractory = flags
            .get("interval-after-last-activation")
            .unwrap_or(DEFAULT_REFRACTORY);
        let metric = match flags.text("metric").ok() {
            Some("minimum") => Metric::Minimum,
            _ => Metric::Geometric,
        };
        let hit_at_peak = match flags.text("hit-at-peak").ok() {
            Some("hit") => HitAtPeak::Hit,
            Some("subhit") => HitAtPeak::Subhit,
            _ => HitAtPeak::Off,
        };
        let words = words(&String::from_utf8_lossy(&names), &flags)?
            .into_iter()
            .map(|(name, outputs, threshold)| {
                let scorer = Scorer::new(
                    outputs.len(),
                    threshold,
                    smooth,
                    w_max,
                    metric,
                    hit_at_peak,
                    refractory,
                );
                Word {
                    name,
                    outputs,
                    scorer,
                }
            })
            .collect();
        let net = Nnet::parse(&read(dir, NET)?)?;
        ensure!(net.input == BINS, "{NET} takes {} bands", net.input);
        Ok(Self {
            words,
            net,
            fbank: Fbank::new(flags.get("dither").unwrap_or(0.0)),
            zero_after_hit: flags
                .get("zeroing-confidence-buffer-after-hit")
                .unwrap_or(false),
        })
    }

    pub fn push(&mut self, pcm: &[i16]) -> Vec<Hit> {
        let mut frames = Vec::new();
        self.fbank.push(pcm, |f| frames.push(f.to_vec()));
        let mut hits = Vec::new();
        for out in self.net.run(frames) {
            let before = hits.len();
            for word in &mut self.words {
                let posteriors = word
                    .outputs
                    .iter()
                    .map(|&idx| out.get(idx).copied().unwrap_or(0.0));
                if let Some(score) = word.scorer.frame(posteriors) {
                    hits.push(Hit {
                        word: word.name.clone(),
                        score,
                    });
                }
            }
            if self.zero_after_hit && hits.len() > before {
                self.zero();
            }
        }
        hits
    }

    /// Forgets the audio before a break of the stream.
    pub fn reset(&mut self) {
        self.net.reset();
        self.fbank.reset();
        self.zero();
    }

    fn zero(&mut self) {
        for word in &mut self.words {
            word.scorer.zero();
        }
    }

    /// Hears `name` in every recording: the net passes the fbank through and
    /// any score is over the threshold.
    #[cfg(test)]
    pub fn hears_all(name: &str) -> Self {
        Self {
            words: vec![Word {
                name: name.into(),
                outputs: vec![1],
                scorer: Scorer::new(
                    1,
                    f32::MIN,
                    1,
                    1,
                    Metric::Geometric,
                    HitAtPeak::Off,
                    DEFAULT_REFRACTORY,
                ),
            }],
            net: Nnet::identity(BINS),
            fbank: Fbank::new(0.0),
            zero_after_hit: false,
        }
    }
}

/// The commands of `flags.txt` with their output indices and thresholds.
/// A command is one or more word indices from `words.txt` separated by commas
/// (e.g. `1` or `18,20`).
fn words(names: &str, flags: &Flags) -> Result<Vec<(String, Vec<usize>, f32)>> {
    let names: HashMap<usize, &str> = names
        .lines()
        .filter_map(|l| {
            let (name, n) = l.trim().rsplit_once(' ')?;
            Some((n.parse().ok()?, name))
        })
        .collect();
    // A model of phonemes tells its word only here.
    let titles: Vec<&str> = flags
        .text("string-representations")
        .map_or(Vec::new(), |t| t.split(':').map(str::trim).collect());
    let commands = flags.text("commands").unwrap_or("1").split(':');
    let thresholds = flags.text("thresholds")?.split(':');
    let mut words = Vec::new();
    for (i, (command, threshold)) in commands.zip(thresholds).enumerate() {
        let outputs: Vec<usize> = command
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::parse)
            .collect::<std::result::Result<_, _>>()
            .with_context(|| format!("bad command {command:?}"))?;
        if outputs.is_empty() {
            continue;
        }
        let name = match titles.get(i).copied().filter(|t| !t.is_empty()) {
            Some(title) => title.to_owned(),
            None => {
                let mut parts = Vec::with_capacity(outputs.len());
                for &output in &outputs {
                    let word = names
                        .get(&output)
                        .with_context(|| format!("no word {output} in words.txt"))?;
                    parts.push(*word);
                }
                parts.join(" ")
            }
        };
        let threshold = threshold.parse().context("bad threshold")?;
        words.push((name, outputs, threshold));
    }
    ensure!(!words.is_empty(), "no word in flags.txt");
    Ok(words)
}

/// Stock `chen14` scorer for one command (1 or more output classes):
/// smooths each class over `w-smooth` frames, computes ordered sequence
/// confidence over `w-max` frames via `metric` (`geometric` or `minimum`),
/// and fires once per crossing (or at local peak when `hit-at-peak hit`).
struct Scorer {
    threshold: f32,
    metric: Metric,
    hit_at_peak: HitAtPeak,
    refractory: usize,
    /// Per-class `w-smooth` ring buffers.
    smooth: Vec<VecDeque<f32>>,
    /// Per-class `w-max` history of smoothed posteriors.
    history: Vec<VecDeque<f32>>,
    since_hit: usize,
    armed: bool,
    /// Best score seen while tracking a peak for `HitAtPeak::Hit`.
    peak: Option<f32>,
}

impl Scorer {
    fn new(
        classes: usize,
        threshold: f32,
        smooth: usize,
        w_max: usize,
        metric: Metric,
        hit_at_peak: HitAtPeak,
        refractory: usize,
    ) -> Self {
        Self {
            threshold,
            metric,
            hit_at_peak,
            refractory,
            smooth: vec![VecDeque::from(vec![0.0; smooth.max(1)]); classes],
            history: vec![VecDeque::from(vec![0.0; w_max.max(1)]); classes],
            since_hit: refractory,
            armed: true,
            peak: None,
        }
    }

    fn zero(&mut self) {
        for buf in &mut self.smooth {
            buf.iter_mut().for_each(|p| *p = 0.0);
        }
        for buf in &mut self.history {
            buf.iter_mut().for_each(|p| *p = 0.0);
        }
        self.peak = None;
    }

    /// Computes the `chen14` confidence across `w-max` frames for this command.
    fn confidence(&self) -> f32 {
        let k = self.history.len();
        if k == 1 {
            // Single-word command: for w_max == 1 (e.g. c33eb436), this is the
            // latest smoothed posterior; for w_max > 1, max over w_max frames.
            return self.history[0]
                .iter()
                .copied()
                .fold(f32::NEG_INFINITY, f32::max);
        }
        // Multi-word ordered sequence DP over w_max frames:
        // dp[t] = best combined score for outputs[0..=c] ending at or before t.
        let w = self.history[0].len();
        let mut prev = vec![0.0f32; w];
        let mut best = f32::NEG_INFINITY;
        for (t, &v) in self.history[0].iter().enumerate() {
            best = best.max(v);
            prev[t] = best;
        }
        let mut cur = vec![0.0f32; w];
        for class in &self.history[1..] {
            let mut run = f32::NEG_INFINITY;
            for (t, &v) in class.iter().enumerate() {
                let combined = match self.metric {
                    Metric::Geometric => prev[t].max(0.0) * v.max(0.0),
                    Metric::Minimum => prev[t].min(v),
                };
                run = run.max(combined);
                cur[t] = run;
            }
            std::mem::swap(&mut prev, &mut cur);
        }
        let raw = prev[w - 1];
        match self.metric {
            Metric::Geometric => raw.max(0.0).powf(1.0 / k as f32),
            Metric::Minimum => raw,
        }
    }

    /// Feeds one frame of posteriors (one per class in this command) and
    /// returns the score if the command triggers on this frame.
    fn frame(&mut self, posteriors: impl Iterator<Item = f32>) -> Option<f32> {
        for ((smooth, hist), posterior) in self
            .smooth
            .iter_mut()
            .zip(&mut self.history)
            .zip(posteriors)
        {
            smooth.pop_front();
            smooth.push_back(posterior);
            let mean = smooth.iter().sum::<f32>() / smooth.len() as f32;
            hist.pop_front();
            hist.push_back(mean);
        }
        let score = self.confidence();
        self.since_hit += 1;

        if self.hit_at_peak == HitAtPeak::Hit {
            if let Some(peak) = self.peak {
                if score >= peak {
                    self.peak = Some(score);
                    return None;
                }
                self.peak = None;
                self.armed = false;
                self.since_hit = 0;
                return Some(peak);
            }
            if score < self.threshold {
                self.armed |= self.since_hit >= self.refractory;
                return None;
            }
            if !self.armed {
                return None;
            }
            self.peak = Some(score);
            return None;
        }

        if score < self.threshold {
            self.armed |= self.since_hit >= self.refractory;
            return None;
        }
        if !self.armed {
            return None;
        }
        self.armed = false;
        self.since_hit = 0;
        Some(score)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_single_and_multi_word_commands() {
        let read = |names: &str, flags: &str| words(names, &Flags::from(flags));
        let names = "SIL 0\nдальше 1\nназад 2\nвключи 3\nсвет 4\n";
        assert_eq!(
            read(names, "commands 1:2:3,4\nthresholds 0.4:0.5:0.9\n").unwrap(),
            [
                ("дальше".into(), vec![1], 0.4),
                ("назад".into(), vec![2], 0.5),
                ("включи свет".into(), vec![3, 4], 0.9),
            ]
        );
        assert_eq!(
            read("алиса 1\n", "thresholds 0.74\n").unwrap(),
            [("алиса".into(), vec![1], 0.74)]
        );
        // The Lite's «алиса» is a model of phonemes.
        let lite = "commands 1\nstring-representations алиса\nthresholds 0.44\n";
        assert_eq!(
            read("filler 0\nа 1\nл 2\n", lite).unwrap(),
            [("алиса".into(), vec![1], 0.44)]
        );
        assert!(read(names, "commands 7\nthresholds 0.5\n").is_err());
    }

    /// It would panic on the first sound, and the thread that hears be gone.
    #[test]
    fn a_net_for_other_features_does_not_load() {
        let dir = stationd_helpers::testing::temp_dir("spotter-net");
        std::fs::write(dir.join("flags.txt"), "thresholds 0.5\n").unwrap();
        std::fs::write(dir.join("words.txt"), "алиса 1\n").unwrap();
        std::fs::write(dir.join(NET), include_bytes!("fixtures/tiny.nnet")).unwrap();
        assert!(Detector::load(&dir).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn hits_once_per_crossing() {
        let mut scorer = Scorer::new(
            1,
            0.5,
            2,
            1,
            Metric::Geometric,
            HitAtPeak::Off,
            DEFAULT_REFRACTORY,
        );
        let posteriors = [0.0, 1.0, 1.0, 1.0, 0.0, 0.0, 1.0, 1.0]
            .into_iter()
            .chain([0.0; DEFAULT_REFRACTORY])
            .chain([1.0; 3]);
        let hits: Vec<_> = posteriors
            .enumerate()
            .filter_map(|(i, p)| Some((i, scorer.frame([p].into_iter())?)))
            .collect();
        assert_eq!(hits, [(1, 0.5), (DEFAULT_REFRACTORY + 8, 0.5)]);
    }

    #[test]
    fn multi_word_chen14_requires_ordered_sequence_within_w_max() {
        let mut geo = Scorer::new(2, 0.6, 1, 4, Metric::Geometric, HitAtPeak::Off, 10);
        // Word 2 before word 1 must NOT trigger.
        assert_eq!(geo.frame([0.0, 0.9].into_iter()), None);
        assert_eq!(geo.frame([0.9, 0.0].into_iter()), None);
        // Word 1 followed by word 2 within w_max=4 triggers with sqrt(0.9 * 0.45) ~= 0.636.
        let hit = geo.frame([0.0, 0.45].into_iter()).unwrap();
        assert!((hit - (0.9f32 * 0.45).sqrt()).abs() < 1e-5, "{hit}");

        let mut min_scorer = Scorer::new(2, 0.5, 1, 4, Metric::Minimum, HitAtPeak::Off, 10);
        assert_eq!(min_scorer.frame([0.9, 0.0].into_iter()), None);
        assert_eq!(min_scorer.frame([0.0, 0.4].into_iter()), None);
        assert_eq!(min_scorer.frame([0.0, 0.6].into_iter()), Some(0.6));
    }

    #[test]
    fn hit_at_peak_waits_for_local_maximum() {
        let mut scorer = Scorer::new(1, 0.5, 1, 1, Metric::Geometric, HitAtPeak::Hit, 10);
        assert_eq!(scorer.frame([0.4].into_iter()), None);
        assert_eq!(scorer.frame([0.6].into_iter()), None);
        assert_eq!(scorer.frame([0.85].into_iter()), None);
        assert_eq!(scorer.frame([0.7].into_iter()), Some(0.85));
    }
}
