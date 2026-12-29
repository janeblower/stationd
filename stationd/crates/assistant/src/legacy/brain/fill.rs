//! Filler phrases in a request, and making their audio ahead of time.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio::time::Instant;

use super::{Brain, lock, random_u64, say, unrepeated, words};
use crate::legacy::config::TtsRoute;
use crate::legacy::fillers::{self, Entry};
use crate::legacy::voices;
use stationd_core::legacy::Category;
use stationd_helpers::legacy::convert::Speech;

/// Between two phrases made ahead of time: the free voices are rate-limited
/// and answers need them more.
const FILLER_GAP: Duration = Duration::from_secs(5);

/// One answer's way to the speaker: at most one filler, and only before
/// anything else is said.
pub(super) struct Mouth<'a> {
    to: &'a mpsc::UnboundedSender<String>,
    state: Mutex<Spoken>,
    /// Says no fillers.
    quiet: bool,
}

#[derive(Default)]
struct Spoken {
    started: bool,
    filler: Option<String>,
    /// The filler, until the model's next sentence is checked against it.
    echo: Option<String>,
}

impl<'a> Mouth<'a> {
    pub(super) fn new(to: &'a mpsc::UnboundedSender<String>, quiet: bool) -> Self {
        Self {
            to,
            state: Mutex::new(Spoken::default()),
            quiet,
        }
    }

    pub(super) fn say(&self, said: &mut Vec<String>, sentence: &str) {
        let mut state = lock(&self.state);
        state.started = true;
        say(self.to, said, sentence);
    }

    /// Says a filler of `category`, unless something was said already.
    pub(super) fn fill(&self, brain: &Brain, category: Category) -> Option<String> {
        let mut state = lock(&self.state);
        if state.started || self.quiet {
            return None;
        }
        let text = brain.filler(category)?;
        state.started = true;
        state.filler = Some(text.clone());
        state.echo = Some(text.clone());
        let _ = self.to.send(text.clone());
        Some(text)
    }

    /// `sentence` without the start that repeats the filler just said;
    /// `None` for the model's own announcement, as «Сейчас поищу» after «Ищу».
    pub(super) fn unrepeated(&self, brain: &Brain, sentence: String) -> Option<String> {
        let echo = lock(&self.state).echo.take();
        // Short sentences arrive joined, so the announcement may lead a longer piece.
        let sentence = match sentence.split_once(['.', '!', '…']) {
            Some((head, rest)) if echo.is_some() && brain.is_filler(head) => rest.trim().to_owned(),
            None if echo.is_some() && brain.is_filler(&sentence) => String::new(),
            _ => sentence,
        };
        if sentence.is_empty() {
            return None;
        }
        unrepeated(echo, sentence)
    }

    pub(super) fn filler(&self) -> Option<String> {
        lock(&self.state).filler.clone()
    }
}

/// Runs `work`; if it takes longer than `after`, calls `alarm` and waits on.
pub(super) async fn watched<T>(
    work: impl Future<Output = T>,
    after: Option<Duration>,
    alarm: impl FnOnce(),
) -> T {
    let Some(after) = after else {
        return work.await;
    };
    tokio::pin!(work);
    tokio::select! {
        out = &mut work => out,
        () = tokio::time::sleep(after) => {
            alarm();
            work.await
        }
    }
}

#[derive(Default)]
pub(super) struct Making {
    generating: bool,
    error: Option<String>,
}

impl Brain {
    fn filler_settings(&self) -> fillers::Settings {
        self.config.fillers.clone().unwrap_or_default()
    }

    /// How long an answer may stay silent before a generic filler.
    pub(super) fn watchdog(&self) -> Option<Duration> {
        let s = self.filler_settings();
        (s.enabled && s.watchdog_ms > 0).then(|| Duration::from_millis(s.watchdog_ms))
    }

    /// The voice the answer starts in now: the policy's, unless it rests.
    fn answering_voice(&self) -> Option<&TtsRoute> {
        let now = Instant::now();
        let policy = self.config.voice_policy.as_ref();
        voices::ordered(&self.config.tts, policy, self.moment())
            .into_iter()
            .find(|r| !self.cooldowns.is_cooling(&format!("tts {}", r.name), now))
    }

    /// The voice fillers are made in: the policy's, resting or not.
    fn filler_voice(&self) -> Option<&TtsRoute> {
        let policy = self.config.voice_policy.as_ref();
        voices::ordered(&self.config.tts, policy, self.moment())
            .first()
            .copied()
    }

    /// A phrase of `category` that has audio in the answering voice.
    fn filler(&self, category: Category) -> Option<String> {
        let settings = self.filler_settings();
        if !settings.enabled || category == Category::None {
            return None;
        }
        let voice = self.answering_voice()?;
        let phrases = settings.phrases(category);
        self.fillers.pick(&voice.name, &phrases, random_u64())
    }

    fn is_filler(&self, sentence: &str) -> bool {
        let said = words(sentence);
        self.filler_settings()
            .texts()
            .iter()
            .any(|t| words(t) == said)
    }

    /// What is said without the model, voiced ahead like the fillers so it
    /// needs no network.
    pub(super) fn offline_answers(&self) -> Vec<String> {
        let mut texts = Vec::new();
        if let Some(router) = self.router() {
            let player = crate::legacy::router::player_rules();
            texts.extend(
                router
                    .rules
                    .iter()
                    .chain(&player)
                    .filter_map(|r| r.say.clone()),
            );
            texts.extend(crate::legacy::router::volume::answers());
            texts.extend(crate::legacy::router::sleep::answers());
        }
        if self.config.user_voice.is_some() {
            texts.push(crate::legacy::voice_features::REASK.to_owned());
        }
        texts
    }

    /// The ready audio of `text`, if it is a filler of the answering voice.
    pub(super) fn filler_speech(&self, text: &str) -> Option<(&TtsRoute, Arc<Speech>)> {
        if !self.filler_settings().enabled {
            return None;
        }
        let voice = self.answering_voice()?;
        Some((voice, self.fillers.audio(&voice.name, text)?))
    }

    /// Reads the filler audio of the policy's voice from disk and makes what
    /// is missing, one phrase at a time. Stops at the first failure; the
    /// next pass goes on from there. Returns how many phrases were made.
    pub async fn prepare_fillers(&self) -> Result<usize, String> {
        let _one = self.filler_gate.lock().await;
        let settings = self.filler_settings();
        let Some(route) = self.filler_voice().filter(|_| settings.enabled) else {
            return Ok(0);
        };
        lock(&self.making).generating = true;
        let mut texts = settings.texts();
        texts.extend(self.offline_answers());
        texts.sort();
        texts.dedup();
        let made = self.make_fillers(route, &texts).await;
        let mut making = lock(&self.making);
        making.generating = false;
        making.error = made.as_ref().err().cloned();
        made
    }

    async fn make_fillers(&self, route: &TtsRoute, texts: &[String]) -> Result<usize, String> {
        let dir = self.fillers.voice_dir(&route.name);
        let failed = |e: std::io::Error| format!("{}: {e}", dir.display());
        std::fs::create_dir_all(&dir).map_err(failed)?;
        let mut manifest = self.fillers.manifest(route);
        manifest
            .phrases
            .retain(|h, e| texts.contains(&e.text) && *h == fillers::hash(&e.text));
        self.fillers.keep(&route.name, texts);
        let mut made = 0;
        for text in texts {
            let path = fillers::audio_path(&dir, text);
            let hash = fillers::hash(text);
            if let Some(entry) = manifest.phrases.get(&hash) {
                if self.fillers.audio(&route.name, text).is_some() {
                    continue;
                }
                if let Ok(pcm) = fillers::read_pcm(&path) {
                    let speech = Speech {
                        pcm,
                        rate: entry.rate,
                    };
                    self.fillers.put(&route.name, text, speech);
                    continue;
                }
            }
            if made > 0 {
                tokio::time::sleep(FILLER_GAP).await;
            }
            let speech = self
                .speak(&self.config, route, text, true)
                .await
                .map_err(|e| format!("«{text}» in {}: {e}", route.name))?;
            fillers::write_pcm(&path, &speech.pcm).map_err(failed)?;
            let entry = Entry {
                text: text.clone(),
                rate: speech.rate,
            };
            manifest.phrases.insert(hash, entry);
            self.fillers
                .save_manifest(&route.name, &manifest)
                .map_err(failed)?;
            self.fillers.put(&route.name, text, speech);
            made += 1;
        }
        self.fillers
            .save_manifest(&route.name, &manifest)
            .map_err(failed)?;
        remove_strays(&dir, &manifest);
        Ok(made)
    }

    /// Drops the policy voice's filler audio and wakes the maker.
    pub async fn regenerate_fillers(&self) -> Result<(), String> {
        let _one = self.filler_gate.lock().await;
        if let Some(route) = self.filler_voice() {
            self.fillers.forget(&route.name);
            let dir = self.fillers.voice_dir(&route.name);
            match std::fs::remove_dir_all(&dir) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                    return Err(format!("{}: {e}", dir.display()));
                }
                _ => {}
            }
        }
        self.filler_wake.notify_one();
        Ok(())
    }

    /// Returns when the filler audio should be made again.
    pub async fn fillers_wanted(&self) {
        self.filler_wake.notified().await;
    }

    /// For the panel: the phrases by category and which have audio.
    pub fn filler_status(&self) -> Value {
        let settings = self.filler_settings();
        let voice = self.filler_voice().map(|r| r.name.clone());
        let ready = voice
            .as_deref()
            .map(|v| self.fillers.ready(v))
            .unwrap_or_default();
        let categories: serde_json::Map<String, Value> = settings
            .by_category()
            .into_iter()
            .map(|(c, phrases)| {
                let list: Vec<Value> = phrases
                    .iter()
                    .map(|p| json!({ "text": p, "ready": ready.contains(p) }))
                    .collect();
                (c, Value::Array(list))
            })
            .collect();
        let making = lock(&self.making);
        json!({
            "enabled": settings.enabled,
            "voice": voice,
            "generating": making.generating,
            "error": making.error,
            "categories": categories,
            "standard": fillers::standard(),
        })
    }
}

/// Audio files the manifest no longer lists, as after a phrase was edited.
fn remove_strays(dir: &std::path::Path, manifest: &fillers::Manifest) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or_default();
        if path.extension().is_some_and(|e| e == "pcm") && !manifest.phrases.contains_key(stem) {
            let _ = std::fs::remove_file(path);
        }
    }
}
