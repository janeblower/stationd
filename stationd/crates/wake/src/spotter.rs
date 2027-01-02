//! A stock spotter run by stationd: fbank, the net, then the stock smoothing
//! and thresholds.

use std::collections::{HashMap, VecDeque};
use std::path::Path;

use anyhow::{Context, Result, ensure};

use crate::fbank::{BINS, Fbank};
use crate::model::{Flags, NET, read};
use crate::nnet::Nnet;

/// Frames after a hit in which the word is not heard again: a second.
const REFRACTORY: usize = 100;

pub struct Detector {
    pub words: Vec<Word>,
    net: Nnet,
    fbank: Fbank,
    /// Every word's smoothing starts over after any hit.
    zero_after_hit: bool,
}

pub struct Word {
    pub name: String,
    /// Which output of the net tells it.
    output: usize,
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
        let refractory = flags
            .get("interval-after-last-activation")
            .unwrap_or(REFRACTORY);
        let words = words(&String::from_utf8_lossy(&names), &flags)?
            .into_iter()
            .map(|(name, output, threshold)| Word {
                name,
                output,
                scorer: Scorer::new(threshold, smooth, refractory),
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
                let posterior = out.get(word.output).copied().unwrap_or(0.0);
                if let Some(score) = word.scorer.frame(posterior) {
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
            word.scorer.posteriors.iter_mut().for_each(|p| *p = 0.0);
        }
    }

    /// Hears `name` in every recording: the net passes the fbank through and
    /// any score is over the threshold.
    #[cfg(test)]
    pub fn hears_all(name: &str) -> Self {
        Self {
            words: vec![Word {
                name: name.into(),
                output: 1,
                scorer: Scorer::new(f32::MIN, 1, REFRACTORY),
            }],
            net: Nnet::identity(BINS),
            fbank: Fbank::new(0.0),
            zero_after_hit: false,
        }
    }
}

/// The commands of `flags.txt` with their outputs and thresholds. A command is
/// the numbers of its words in `words.txt` joined by commas; those of several
/// words are left out.
fn words(names: &str, flags: &Flags) -> Result<Vec<(String, usize, f32)>> {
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
        let Ok(output) = command.parse() else {
            continue;
        };
        let name = titles
            .get(i)
            .filter(|t| !t.is_empty())
            .or_else(|| names.get(&output))
            .with_context(|| format!("no word {output} in words.txt"))?;
        let threshold = threshold.parse().context("bad threshold")?;
        words.push(((*name).to_owned(), output, threshold));
    }
    ensure!(!words.is_empty(), "no word in flags.txt");
    Ok(words)
}

/// The stock chen14 decision for one word: the posterior averaged over
/// `w-smooth` frames against the threshold, once per crossing.
struct Scorer {
    threshold: f32,
    posteriors: VecDeque<f32>,
    refractory: usize,
    since_hit: usize,
    armed: bool,
}

impl Scorer {
    fn new(threshold: f32, smooth: usize, refractory: usize) -> Self {
        Self {
            threshold,
            posteriors: VecDeque::from(vec![0.0; smooth]),
            refractory,
            since_hit: refractory,
            armed: true,
        }
    }

    /// The score, if the word ends at this frame.
    fn frame(&mut self, posterior: f32) -> Option<f32> {
        self.posteriors.pop_front();
        self.posteriors.push_back(posterior);
        let score = self.posteriors.iter().sum::<f32>() / self.posteriors.len() as f32;
        self.since_hit += 1;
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
    fn reads_the_one_word_commands() {
        let read = |names: &str, flags: &str| words(names, &Flags::from(flags));
        let names = "SIL 0\nдальше 1\nназад 2\nвключи 3\nсвет 4\n";
        assert_eq!(
            read(names, "commands 1:2:3,4\nthresholds 0.4:0.5:0.9\n").unwrap(),
            [("дальше".into(), 1, 0.4), ("назад".into(), 2, 0.5)]
        );
        assert_eq!(
            read("алиса 1\n", "thresholds 0.74\n").unwrap(),
            [("алиса".into(), 1, 0.74)]
        );
        // The Lite's «алиса» is a model of phonemes.
        let lite = "commands 1\nstring-representations алиса\nthresholds 0.44\n";
        assert_eq!(
            read("filler 0\nа 1\nл 2\n", lite).unwrap(),
            [("алиса".into(), 1, 0.44)]
        );
        assert!(read(names, "commands 7\nthresholds 0.5\n").is_err());
        assert!(read(names, "commands 3,4\nthresholds 0.5\n").is_err());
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
        let mut scorer = Scorer::new(0.5, 2, REFRACTORY);
        let posteriors = [0.0, 1.0, 1.0, 1.0, 0.0, 0.0, 1.0, 1.0]
            .into_iter()
            .chain([0.0; REFRACTORY])
            .chain([1.0; 3]);
        let hits: Vec<_> = posteriors
            .enumerate()
            .filter_map(|(i, p)| Some((i, scorer.frame(p)?)))
            .collect();
        assert_eq!(hits, [(1, 0.5), (REFRACTORY + 8, 0.5)]);

        let mut fast = Scorer::new(0.5, 1, 25);
        let fast_hits: Vec<_> = [1.0, 0.0]
            .into_iter()
            .chain([0.0; 24])
            .chain([1.0])
            .enumerate()
            .filter_map(|(i, p)| Some((i, fast.frame(p)?)))
            .collect();
        assert_eq!(fast_hits, [(0, 1.0), (26, 1.0)]);
    }
}
