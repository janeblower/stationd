//! Filler phrases: a short «Секунду» said at once while a slow answer is on
//! its way. Their audio is synthesized ahead of time, per voice, so a filler
//! costs no round trip; one with no audio in the answering voice is not said.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use serde::{Deserialize, Serialize};

use crate::config::TtsRoute;
use crate::providers::Speech;

pub const CATEGORIES: [&str; 4] = ["search", "music", "action", "generic"];
pub const DEFAULT_WATCHDOG_MS: u64 = 1_200;
pub const MAX_WATCHDOG_MS: u64 = 10_000;
pub const MAX_PHRASE_CHARS: usize = 80;
const MANIFEST: &str = "manifest.json";

/// What a filler is about. Any other word reads as `generic`, so a route
/// saved with a literal phrase, as routes once were, still loads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase", from = "String")]
pub enum Category {
    Search,
    Music,
    Action,
    Generic,
    /// A tool fast enough to need none.
    None,
}

impl From<String> for Category {
    fn from(word: String) -> Self {
        match word.as_str() {
            "search" => Self::Search,
            "music" => Self::Music,
            "action" => Self::Action,
            "none" => Self::None,
            _ => Self::Generic,
        }
    }
}

impl Category {
    pub fn key(self) -> &'static str {
        match self {
            Self::Search => "search",
            Self::Music => "music",
            Self::Action => "action",
            Self::Generic => "generic",
            Self::None => "none",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    #[serde(default = "enabled_by_default")]
    pub enabled: bool,
    /// With no audio of the answer by then, a generic filler is said; 0
    /// turns this off.
    #[serde(default = "default_watchdog_ms")]
    pub watchdog_ms: u64,
    /// Phrases by category; without them, [`standard`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phrases: Option<BTreeMap<String, Vec<String>>>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: true,
            watchdog_ms: DEFAULT_WATCHDOG_MS,
            phrases: None,
        }
    }
}

fn enabled_by_default() -> bool {
    true
}

fn default_watchdog_ms() -> u64 {
    DEFAULT_WATCHDOG_MS
}

/// The phrases used until the user writes their own.
pub fn standard() -> BTreeMap<String, Vec<String>> {
    [
        (
            "search",
            &["Ищу.", "Сейчас поищу.", "Секунду, посмотрю."][..],
        ),
        ("music", &["Включаю.", "Сейчас включу.", "Ищу музыку."]),
        ("action", &["Сейчас сделаю.", "Минутку."]),
        ("generic", &["Секунду.", "Сейчас.", "Минутку."]),
    ]
    .into_iter()
    .map(|(c, p)| (c.to_owned(), p.iter().map(|s| (*s).to_owned()).collect()))
    .collect()
}

impl Settings {
    pub fn by_category(&self) -> BTreeMap<String, Vec<String>> {
        self.phrases.clone().unwrap_or_else(standard)
    }

    pub fn phrases(&self, category: Category) -> Vec<String> {
        self.by_category()
            .remove(category.key())
            .unwrap_or_default()
    }

    /// Every phrase once, in a stable order.
    pub fn texts(&self) -> Vec<String> {
        let mut texts: Vec<String> = self.by_category().into_values().flatten().collect();
        texts.sort();
        texts.dedup();
        texts
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.watchdog_ms > MAX_WATCHDOG_MS {
            return Err(format!("fillers.watchdog_ms is over {MAX_WATCHDOG_MS}"));
        }
        for (category, phrases) in self.phrases.iter().flatten() {
            if !CATEGORIES.contains(&category.as_str()) {
                return Err(format!("fillers: unknown category {category}"));
            }
            if let Some(p) = phrases
                .iter()
                .find(|p| p.trim().is_empty() || p.chars().count() > MAX_PHRASE_CHARS)
            {
                return Err(format!(
                    "fillers.{category}: phrase «{p}» is empty or over {MAX_PHRASE_CHARS} characters"
                ));
            }
        }
        Ok(())
    }
}

/// What the audio was made with; another voice, model or speed makes all of
/// it stale.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Manifest {
    pub voice: String,
    pub provider: String,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    /// By the hash of the text, which names the audio file.
    #[serde(default)]
    pub phrases: BTreeMap<String, Entry>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub text: String,
    pub rate: u32,
}

impl Manifest {
    pub fn for_route(route: &TtsRoute) -> Self {
        Self {
            voice: route.voice.clone(),
            provider: route.provider.clone(),
            model: route.model.clone(),
            speed: route.speed,
            instructions: route.instructions.clone(),
            phrases: BTreeMap::new(),
        }
    }

    fn same_voice(&self, other: &Self) -> bool {
        Self {
            phrases: BTreeMap::new(),
            ..self.clone()
        } == Self {
            phrases: BTreeMap::new(),
            ..other.clone()
        }
    }
}

pub fn hash(text: &str) -> String {
    ring::digest::digest(&ring::digest::SHA256, text.as_bytes()).as_ref()[..8]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Filler audio on disk under `dir/<route name>/`, and in memory once read.
pub struct Store {
    dir: PathBuf,
    /// Audio by route name, then by text.
    voices: Mutex<BTreeMap<String, BTreeMap<String, Arc<Speech>>>>,
    last: Mutex<Option<String>>,
}

impl Store {
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            voices: Mutex::new(BTreeMap::new()),
            last: Mutex::new(None),
        }
    }

    pub fn voice_dir(&self, route: &str) -> PathBuf {
        self.dir.join(route)
    }

    pub fn audio(&self, route: &str, text: &str) -> Option<Arc<Speech>> {
        lock(&self.voices).get(route)?.get(text).cloned()
    }

    pub fn ready(&self, route: &str) -> Vec<String> {
        lock(&self.voices)
            .get(route)
            .map(|v| v.keys().cloned().collect())
            .unwrap_or_default()
    }

    /// One of `phrases` with audio in `route`'s voice, not the one picked
    /// last time unless it is the only one.
    pub fn pick(&self, route: &str, phrases: &[String], seed: u64) -> Option<String> {
        let ready: Vec<&String> = {
            let voices = lock(&self.voices);
            let audio = voices.get(route)?;
            phrases.iter().filter(|p| audio.contains_key(*p)).collect()
        };
        let mut last = lock(&self.last);
        let fresh: Vec<&String> = ready
            .iter()
            .copied()
            .filter(|p| Some(*p) != last.as_ref())
            .collect();
        let from = if fresh.is_empty() { ready } else { fresh };
        let n = usize::try_from(seed % u64::try_from(from.len()).ok()?).ok()?;
        let text = from.get(n)?.to_string();
        *last = Some(text.clone());
        Some(text)
    }

    pub fn put(&self, route: &str, text: &str, speech: Speech) {
        lock(&self.voices)
            .entry(route.to_owned())
            .or_default()
            .insert(text.to_owned(), Arc::new(speech));
    }

    /// Keeps only `texts` of `route` in memory.
    pub fn keep(&self, route: &str, texts: &[String]) {
        if let Some(v) = lock(&self.voices).get_mut(route) {
            v.retain(|t, _| texts.contains(t));
        }
    }

    pub fn forget(&self, route: &str) {
        lock(&self.voices).remove(route);
    }

    /// The manifest of `route`'s directory, if it was made for the same voice.
    pub fn manifest(&self, route: &TtsRoute) -> Manifest {
        let want = Manifest::for_route(route);
        let path = self.voice_dir(&route.name).join(MANIFEST);
        std::fs::read(path)
            .ok()
            .and_then(|b| serde_json::from_slice::<Manifest>(&b).ok())
            .filter(|m| m.same_voice(&want))
            .unwrap_or(want)
    }

    pub fn save_manifest(&self, route: &str, manifest: &Manifest) -> std::io::Result<()> {
        let dir = self.voice_dir(route);
        std::fs::create_dir_all(&dir)?;
        let tmp = dir.join(format!("{MANIFEST}.tmp"));
        std::fs::write(&tmp, serde_json::to_vec_pretty(manifest)?)?;
        std::fs::rename(tmp, dir.join(MANIFEST))
    }
}

pub fn audio_path(dir: &Path, text: &str) -> PathBuf {
    dir.join(format!("{}.pcm", hash(text)))
}

/// 16-bit little-endian mono samples.
pub fn write_pcm(path: &Path, pcm: &[i16]) -> std::io::Result<()> {
    let bytes: Vec<u8> = pcm.iter().flat_map(|s| s.to_le_bytes()).collect();
    std::fs::write(path, bytes)
}

pub fn read_pcm(path: &Path) -> std::io::Result<Vec<i16>> {
    let bytes = std::fs::read(path)?;
    Ok(bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|b| i16::from_le_bytes(*b))
        .collect())
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_words_read_as_generic_and_none_turns_a_tool_off() {
        let read = |s: &str| serde_json::from_value::<Category>(s.into()).unwrap();
        assert_eq!(read("search"), Category::Search);
        assert_eq!(read("Ищу."), Category::Generic);
        assert_eq!(read("none"), Category::None);
        assert_eq!(serde_json::to_value(Category::Music).unwrap(), "music");
    }

    #[test]
    fn pick_avoids_the_last_phrase_and_unvoiced_ones() {
        let store = Store::new(PathBuf::new());
        let speech = || Speech {
            pcm: vec![0; 4],
            rate: 8_000,
        };
        store.put("v", "А.", speech());
        store.put("v", "Б.", speech());
        let phrases = ["А.", "Б.", "В."].map(String::from);
        let mut previous = store.pick("v", &phrases, 0).unwrap();
        for seed in 0..4 {
            let next = store.pick("v", &phrases, seed).unwrap();
            assert_ne!(next, "В.");
            assert_ne!(next, previous);
            previous = next;
        }
        assert_eq!(store.pick("other", &phrases, 0), None);
        let one = ["А.".to_owned()];
        assert_eq!(store.pick("v", &one, 1).as_deref(), Some("А."));
        assert_eq!(store.pick("v", &one, 1).as_deref(), Some("А."));
    }

    #[test]
    fn validation_rejects_unknown_categories_and_long_phrases() {
        let with = |c: &str, p: &str| Settings {
            phrases: Some([(c.to_owned(), vec![p.to_owned()])].into()),
            ..Settings::default()
        };
        assert!(with("search", "Ищу.").validate().is_ok());
        assert!(with("weather", "Ищу.").validate().is_err());
        assert!(with("search", " ").validate().is_err());
        assert!(with("search", &"я".repeat(81)).validate().is_err());
        assert!(Settings::default().texts().contains(&"Минутку.".to_owned()));
        assert_eq!(Settings::default().texts().len(), 10, "«Минутку» is shared");
    }

    #[test]
    fn manifest_of_another_voice_is_stale() {
        let dir = std::env::temp_dir().join(format!("stationd-fillers-{}", uuid::Uuid::new_v4()));
        let store = Store::new(dir.clone());
        let route = TtsRoute {
            name: "adam".into(),
            provider: "p".into(),
            model: "m".into(),
            voice: "v1".into(),
            language: None,
            pcm_rate: 44_100,
            timeout_ms: 1_000,
            speed: None,
            instructions: None,
            prefix: None,
        };
        let mut m = Manifest::for_route(&route);
        m.phrases.insert(
            hash("Ищу."),
            Entry {
                text: "Ищу.".into(),
                rate: 44_100,
            },
        );
        store.save_manifest("adam", &m).unwrap();
        assert_eq!(store.manifest(&route), m);
        let other = TtsRoute {
            voice: "v2".into(),
            ..route
        };
        assert!(store.manifest(&other).phrases.is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
