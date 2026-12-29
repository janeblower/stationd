//! The speaker's own spotters (`spotter_models/activation/*` and
//! `command`) run by stationd: fbank, the nnet, then the stock smoothing
//! and thresholds. The models are read from the speaker, never shipped.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use tokio::sync::{broadcast, mpsc};

use stationd_helpers::journal::log;

mod contract;
pub mod eou;
mod fbank;
pub mod legacy;
mod nnet;
pub mod vad;
mod verify;

pub use contract::*;
pub use verify::Verifier;

pub const ACTIVATION: &str = "/system/vendor/quasar/spotter_models/activation";
/// The stock words heard without the wake word: «стоп», «тише», ...
pub const COMMAND: &str = "/system/vendor/quasar/spotter_models/command";
/// Frames per second of the spotters.
const FPS: usize = 100;
/// How long after a hit the word is not heard again.
const REFRACTORY: usize = FPS;
/// A stock spotter model and the settings of its `flags.txt`.
pub struct Model {
    words: Vec<Word>,
    net: nnet::Nnet,
    smooth: usize,
    dither: f32,
    /// Every word's smoothing starts over after any hit.
    zero_after_hit: bool,
    /// The second stage its hits must pass.
    verifier: Option<Arc<Verifier>>,
}

/// A word of a model: its output of the net and its threshold.
#[derive(Debug, Clone, PartialEq)]
struct Word {
    name: String,
    output: usize,
    threshold: f32,
}

impl Model {
    /// The model in `dir`, or under [`ACTIVATION`] if `dir` is a bare name.
    pub fn load(dir: &Path) -> Result<Self> {
        let dir = dir_of(dir);
        log(format_args!("wake: model {}", dir.display()));
        let read = |name: &str| {
            let path = dir.join(name);
            std::fs::read(&path).with_context(|| format!("{}", path.display()))
        };
        let net = nnet::Nnet::parse(&read("acoustic_model.nnet")?)
            .with_context(|| format!("{}", dir.display()))?;
        let flags = String::from_utf8_lossy(&read("flags.txt")?).into_owned();
        let flag = |key: &str| {
            flags
                .lines()
                .find_map(|l| l.strip_prefix(key)?.strip_prefix(' '))
                .map(str::trim)
        };
        let number = |key: &str| flag(key).and_then(|v| v.split(':').next()?.parse::<f32>().ok());
        let words = words(
            &String::from_utf8_lossy(&read("words.txt")?),
            flag("commands").unwrap_or("1"),
            flag("thresholds").context("no thresholds in flags.txt")?,
            flag("string-representations"),
        )?;
        Ok(Self {
            words,
            net,
            smooth: number("w-smooth").map_or(1, |w| (w as usize).max(1)),
            dither: number("dither").unwrap_or(0.0),
            zero_after_hit: flag("zeroing-confidence-buffer-after-hit") == Some("true"),
            verifier: None,
        })
    }

    /// The model with the verifier of the spotter in `dir`, run by
    /// `helper`, if it has one.
    pub fn with_verifier(mut self, dir: &Path, helper: &Path) -> Result<Self> {
        self.verifier = Verifier::load(&dir_of(dir), helper)?.map(Arc::new);
        Ok(self)
    }

    /// The model with only the words in `keep`.
    pub fn only(mut self, keep: &[&str]) -> Self {
        self.words.retain(|w| keep.contains(&w.name.as_str()));
        self
    }

    pub fn words(&self) -> impl Iterator<Item = &str> {
        self.words.iter().map(|w| w.name.as_str())
    }
}

/// `dir`, or the model of that name under `/data/quasar/data/spotter.json`
/// (latest OTA model downloaded by stock Yandex firmware, e.g. `activation/alisa`)
/// with fallback to [`ACTIVATION`].
fn dir_of(dir: &Path) -> PathBuf {
    if dir.components().count() == 1 {
        let name = dir.to_string_lossy();
        if let Some(custom) = lookup_custom_spotter(
            Path::new("/data/quasar/data/spotter.json"),
            &format!("activation/{name}"),
        ) {
            return custom;
        }
        Path::new(ACTIVATION).join(dir)
    } else {
        dir.to_owned()
    }
}

/// Resolves a model `type` (e.g. `"activation/alisa"` or `"command"`) from
/// `spotter.json` when the referenced directory exists on disk.
fn lookup_custom_spotter(config_path: &Path, model_type: &str) -> Option<PathBuf> {
    #[derive(serde::Deserialize)]
    struct SpotterConfig {
        #[serde(default)]
        models: Vec<SpotterEntry>,
    }
    #[derive(serde::Deserialize)]
    struct SpotterEntry {
        #[serde(default, rename = "type")]
        kind: String,
        #[serde(default)]
        path: String,
    }
    let text = std::fs::read_to_string(config_path).ok()?;
    let parsed: SpotterConfig = serde_json::from_str(&text).ok()?;
    parsed
        .models
        .into_iter()
        .find(|m| m.kind == model_type && !m.path.is_empty())
        .map(|m| PathBuf::from(m.path))
        .filter(|p| p.join("acoustic_model.nnet").is_file())
}

/// The one-word commands of `flags.txt`'s `commands` (word numbers of
/// `words.txt`, phrases joined by commas), each with its threshold.
/// Phrases of several words are left out.
fn words(
    names: &str,
    commands: &str,
    thresholds: &str,
    representations: Option<&str>,
) -> Result<Vec<Word>> {
    let names: HashMap<usize, &str> = names
        .lines()
        .filter_map(|l| {
            let (name, n) = l.trim().rsplit_once(' ')?;
            Some((n.parse().ok()?, name))
        })
        .collect();
    let reps: Vec<&str> = representations
        .map(|s| s.split(':').map(str::trim).collect())
        .unwrap_or_default();
    let thresholds = thresholds.split(':');
    let mut words = Vec::new();
    for (idx, (command, threshold)) in commands.split(':').zip(thresholds).enumerate() {
        let Ok(output) = command.parse::<usize>() else {
            continue;
        };
        let name = reps
            .get(idx)
            .copied()
            .filter(|r| !r.is_empty())
            .or_else(|| names.get(&output).copied())
            .with_context(|| format!("no word {output} in words.txt"))?;
        words.push(Word {
            name: name.to_owned(),
            output,
            threshold: threshold.parse().context("bad threshold")?,
        });
    }
    anyhow::ensure!(!words.is_empty(), "no word in flags.txt");
    Ok(words)
}

/// A word heard: which of the detector's words, its smoothed score, on
/// the frame count of the stream.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Hit {
    pub word: usize,
    pub frame: usize,
    pub score: f32,
}

/// The stock chen14 decision for one word: the posterior averaged over
/// `w-smooth` frames against the threshold, once per crossing.
struct Scorer {
    threshold: f32,
    posteriors: VecDeque<f32>,
    frames: usize,
    since_hit: usize,
    armed: bool,
}

impl Scorer {
    fn new(threshold: f32, smooth: usize) -> Self {
        Self {
            threshold,
            posteriors: VecDeque::from(vec![0.0; smooth]),
            frames: 0,
            since_hit: REFRACTORY,
            armed: true,
        }
    }

    /// The frame's hit, as a score.
    fn frame(&mut self, posterior: f32) -> Option<f32> {
        self.posteriors.pop_front();
        self.posteriors.push_back(posterior);
        let score = self.posteriors.iter().sum::<f32>() / self.posteriors.len() as f32;
        self.frames += 1;
        self.since_hit += 1;
        if score < self.threshold && self.since_hit >= REFRACTORY {
            self.armed = true;
        }
        if !self.armed || score < self.threshold {
            return None;
        }
        self.armed = false;
        self.since_hit = 0;
        Some(score)
    }

    fn zero(&mut self) {
        self.posteriors.iter_mut().for_each(|p| *p = 0.0);
    }
}

pub struct Detector {
    words: Vec<(Word, Scorer)>,
    net: nnet::Nnet,
    fbank: fbank::Fbank,
    zero_after_hit: bool,
    verifier: Option<Arc<Verifier>>,
}

impl Detector {
    pub fn new(model: Model) -> Self {
        let smooth = model.smooth;
        Self {
            fbank: fbank::Fbank::new(model.dither),
            words: model
                .words
                .into_iter()
                .map(|w| {
                    let scorer = Scorer::new(w.threshold, smooth);
                    (w, scorer)
                })
                .collect(),
            net: model.net,
            zero_after_hit: model.zero_after_hit,
            verifier: model.verifier,
        }
    }

    pub fn name(&self, word: usize) -> &str {
        self.words.get(word).map_or("", |(w, _)| w.name.as_str())
    }

    pub fn words(&self) -> impl Iterator<Item = &str> {
        self.words.iter().map(|(w, _)| w.name.as_str())
    }

    /// Feeds 16 kHz audio; the hits in it.
    pub fn push(&mut self, pcm: &[i16]) -> Vec<Hit> {
        let mut frames = Vec::new();
        self.fbank.push(pcm, |f| frames.push(f.to_vec()));
        if frames.is_empty() {
            return Vec::new();
        }
        let mut hits = Vec::new();
        for out in self.net.run(frames) {
            let before = hits.len();
            for (i, (word, scorer)) in self.words.iter_mut().enumerate() {
                let posterior = out.get(word.output).copied().unwrap_or(0.0);
                if let Some(score) = scorer.frame(posterior) {
                    hits.push(Hit {
                        word: i,
                        frame: scorer.frames,
                        score,
                    });
                }
            }
            if self.zero_after_hit && hits.len() > before {
                self.words.iter_mut().for_each(|(_, s)| s.zero());
            }
        }
        hits
    }

    pub fn reset(&mut self) {
        self.net.reset();
        self.words.iter_mut().for_each(|(_, s)| s.zero());
    }
}

/// A word heard by [`listen`]; `confirm` says asr-golos must hear it too.
pub struct Caught {
    pub word: String,
    pub confirm: bool,
    /// The stock second stage, tried before asr-golos.
    pub verifier: Option<Arc<Verifier>>,
}

/// Runs `models` on the microphone `live`, skipping the blocks heard while `muted`. Each model comes with whether
/// its word needs confirming.
pub fn listen(
    models: Vec<(Model, bool)>,
    mut live: broadcast::Receiver<Arc<[i16]>>,
    muted: impl Fn() -> bool + Send + 'static,
) -> mpsc::UnboundedReceiver<Caught> {
    let (tx, rx) = mpsc::unbounded_channel();
    let mut detectors: Vec<(Detector, bool)> = models
        .into_iter()
        .map(|(m, confirm)| (Detector::new(m), confirm))
        .collect();
    let words: Vec<&str> = detectors.iter().flat_map(|(d, _)| d.words()).collect();
    log(format_args!("wake: own spotter: {words:?}"));
    let run = move || {
        let mut was_muted = false;
        loop {
            let block = match live.blocking_recv() {
                Ok(block) => block,
                Err(broadcast::error::RecvError::Lagged(n)) => {
                    log(format_args!("wake: {n} blocks behind, starting over"));
                    detectors.iter_mut().for_each(|(d, _)| d.reset());
                    continue;
                }
                Err(broadcast::error::RecvError::Closed) => return,
            };
            if muted() {
                if !was_muted {
                    detectors.iter_mut().for_each(|(d, _)| d.reset());
                }
                was_muted = true;
                continue;
            }
            was_muted = false;
            for (d, confirm) in &mut detectors {
                for hit in d.push(&block) {
                    let word = d.name(hit.word);
                    log(format_args!("wake: «{word}» heard, score {:.2}", hit.score));
                    let heard = Caught {
                        word: word.to_owned(),
                        confirm: *confirm,
                        verifier: d.verifier.clone(),
                    };
                    if tx.send(heard).is_err() {
                        return;
                    }
                }
            }
        }
    };
    if let Err(err) = std::thread::Builder::new().name("wake".into()).spawn(run) {
        log(format_args!("wake: {err}"));
    }
    rx
}

/// Whether asr-golos's `text` holds `word`: one of its words is at most a
/// third of the letters away from it.
pub fn confirms(text: &str, word: &str) -> bool {
    let plain = |s: &str| s.to_lowercase().replace('ё', "е");
    let word: Vec<char> = plain(word).chars().collect();
    plain(text)
        .split(|c: char| !c.is_alphabetic())
        .any(|w| distance(&w.chars().collect::<Vec<_>>(), &word) <= word.len() / 3)
}

/// Levenshtein distance.
fn distance(a: &[char], b: &[char]) -> usize {
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.iter().enumerate() {
        let mut diag = row[0];
        row[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let next = (diag + usize::from(ca != cb))
                .min(row[j] + 1)
                .min(row[j + 1] + 1);
            diag = row[j + 1];
            row[j + 1] = next;
        }
    }
    row[b.len()]
}

#[cfg(test)]
impl Model {
    /// Hears the "word" in every recording: the net passes the fbank
    /// through and any score is over the threshold.
    pub(crate) fn hears_all() -> Self {
        Self {
            words: vec![Word {
                name: "алиса".into(),
                output: 1,
                threshold: f32::MIN,
            }],
            net: nnet::Nnet::identity(fbank::BINS),
            smooth: 1,
            dither: 0.0,
            zero_after_hit: false,
            verifier: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asr_confirms_the_word_not_its_lookalikes() {
        for text in ["алиса", "алисе включи радио", "ну Алиса", "яндекс"]
        {
            let word = if text.contains("ндекс") {
                "яндекс"
            } else {
                "алиса"
            };
            assert!(confirms(text, word), "{text}");
        }
        for text in ["джарвис", "шарвис", "жарвис", "джаровис", "шавис", ""]
        {
            assert!(!confirms(text, "яндекс"), "{text}");
        }
        assert!(!confirms("харис харис", "алиса"));
    }

    fn heard(muted: impl Fn() -> bool + Send + 'static) -> Vec<Caught> {
        let (tx, rx) = broadcast::channel(64);
        let mut heard = listen(vec![(Model::hears_all(), true)], rx, muted);
        for _ in 0..20 {
            tx.send(Arc::from(vec![1000i16; 512])).unwrap();
        }
        drop(tx);
        std::iter::from_fn(|| heard.blocking_recv()).collect()
    }

    #[test]
    fn hears_the_word_unless_the_microphones_are_off() {
        let words: Vec<_> = heard(|| false)
            .into_iter()
            .map(|h| (h.word, h.confirm, h.verifier.is_some()))
            .collect();
        assert_eq!(words, [("алиса".to_owned(), true, false)]);
        assert!(heard(|| true).is_empty());
    }

    #[test]
    fn reads_the_one_word_commands() {
        let names = "SIL 0\nдальше 1\nназад 2\nвключи 3\nсвет 4\n";
        let got = words(names, "1:2:3,4", "0.4:0.5:0.9", None).unwrap();
        let want = |name: &str, output, threshold| Word {
            name: name.into(),
            output,
            threshold,
        };
        assert_eq!(got, [want("дальше", 1, 0.4), want("назад", 2, 0.5)]);
        assert_eq!(
            words("алиса 1\n", "1", "0.74", None).unwrap(),
            [want("алиса", 1, 0.74)]
        );
        // Station Lite alisa model uses phonemes in words.txt and string-representations in flags.txt
        assert_eq!(
            words("filler 0\nа 1\nл 2\n", "1", "0.44", Some("алиса")).unwrap(),
            [want("алиса", 1, 0.44)]
        );
        assert!(words(names, "7", "0.5", None).is_err());
    }

    #[test]
    fn hits_once_per_crossing() {
        let mut s = Scorer::new(0.5, 2);
        let mut hits = Vec::new();
        let posteriors = [0.0, 1.0, 1.0, 1.0, 0.0, 0.0, 1.0, 1.0];
        for p in posteriors
            .into_iter()
            .chain([0.0; REFRACTORY])
            .chain([1.0; 3])
        {
            hits.extend(s.frame(p).map(|score| (s.frames, score)));
        }
        assert_eq!(hits, [(2, 0.5), (REFRACTORY + 9, 0.5)]);
    }

    #[test]
    fn resolves_custom_spotter_from_spotter_json() {
        let dir = std::env::temp_dir().join(format!("stationd-spotter-{}", uuid::Uuid::new_v4()));
        let model_dir = dir.join("m1");
        std::fs::create_dir_all(&model_dir).unwrap();
        std::fs::write(model_dir.join("acoustic_model.nnet"), b"").unwrap();
        let cfg = dir.join("spotter.json");
        std::fs::write(
            &cfg,
            serde_json::json!({
                "models": [
                    { "type": "activation/alisa", "path": model_dir.to_string_lossy() }
                ]
            })
            .to_string(),
        )
        .unwrap();
        assert_eq!(
            lookup_custom_spotter(&cfg, "activation/alisa"),
            Some(model_dir)
        );
        assert_eq!(lookup_custom_spotter(&cfg, "activation/yandex"), None);
        let _ = std::fs::remove_dir_all(dir);
    }
}
