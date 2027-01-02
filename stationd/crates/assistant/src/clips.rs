//! Phrases voiced ahead of time: fillers, the answers of rules and what is said
//! when nobody can answer. They cost no round trip and need no network.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use stationd_cloud::Status;
use stationd_core::{Category, Pcm};
use stationd_helpers::audio::wav;
use stationd_helpers::fs::{revision, write_atomic};
use stationd_helpers::journal::Edge;
use tokio::sync::Notify;

use crate::brain::{Brain, Live};
use crate::config::{Config, Who};
use crate::speak::{collect, signature, voices};
use crate::think::{DONE, NOT_DONE};
use crate::tone::REASK;

pub(crate) const SORRY: &str = "Извините, сейчас не получается ответить. Попробуйте чуть позже.";
pub(crate) const BROKE: &str = "На балансе закончились деньги. Пополните баланс, пожалуйста.";
/// Voiced while there still is a network.
pub(crate) const NO_NETWORK: &str =
    "Нет сети. Подключитесь к точке Station setup, чтобы настроить вай-фай.";

/// Between two phrases made: the free voices are rate-limited and the answers
/// need them more.
const GAP: Duration = Duration::from_secs(5);
/// What a voice refused is tried again then.
const RETRY: Duration = Duration::from_secs(600);

/// The phrases of `category`: the user's, or the standard ones.
pub(crate) fn fillers(config: &Config, category: Category) -> Vec<String> {
    let own = config.fillers.phrases.clone().unwrap_or_default();
    let (own, standard): (_, &[&str]) = match category {
        Category::Search => (own.search, &["Ищу.", "Сейчас поищу.", "Секунду, посмотрю."]),
        Category::Music => (own.music, &["Включаю.", "Сейчас включу.", "Ищу музыку."]),
        Category::Action => (own.action, &["Сейчас сделаю.", "Минутку."]),
        Category::Generic => (own.generic, &["Секунду.", "Сейчас.", "Минутку."]),
        Category::None => return Vec::new(),
    };
    match own.is_empty() {
        true => standard.iter().map(|s| (*s).to_owned()).collect(),
        false => own,
    }
}

/// Every filler there is.
pub(crate) fn all_fillers(config: &Config) -> Vec<String> {
    [
        Category::Search,
        Category::Music,
        Category::Action,
        Category::Generic,
    ]
    .into_iter()
    .flat_map(|c| fillers(config, c))
    .collect()
}

/// WAV files named after the text and the voice.
pub(crate) struct Clips {
    dir: PathBuf,
    picked: AtomicUsize,
    wanted: Notify,
}

impl Clips {
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            picked: AtomicUsize::new(0),
            wanted: Notify::new(),
        }
    }

    /// `text` in `voice`, a [`signature`].
    pub fn get(&self, voice: &str, text: &str) -> Option<Pcm> {
        read(&self.path(voice, text))
    }

    /// `text` in any voice, for want of the right one.
    pub fn any(&self, text: &str) -> Option<Pcm> {
        self.of(text).iter().find_map(|path| read(path))
    }

    /// One of `phrases` that `voice` has, another one each time.
    pub fn pick(&self, voice: &str, phrases: &[String]) -> Option<String> {
        let ready: Vec<&String> = phrases
            .iter()
            .filter(|p| self.path(voice, p).exists())
            .collect();
        let turn = self.picked.fetch_add(1, Ordering::Relaxed);
        let phrase = ready.get(turn.checked_rem(ready.len())?)?;
        Some((*phrase).clone())
    }

    /// Looks for phrases to make without waiting for the next round.
    pub fn wake(&self) {
        self.wanted.notify_one();
    }

    /// In place of the same text in the voices before.
    pub fn keep(&self, voice: &str, text: &str, pcm: &Pcm) -> std::io::Result<()> {
        let path = self.path(voice, text);
        write_atomic(&path, &wav::write(&pcm.samples, pcm.rate), false)?;
        for old in self.of(text).iter().filter(|old| **old != path) {
            std::fs::remove_file(old)?;
        }
        Ok(())
    }

    /// Drops the clips of all other texts.
    fn retain(&self, texts: &[String]) {
        let kept: Vec<String> = texts.iter().map(|t| revision(t.as_bytes())).collect();
        for path in self.files() {
            if !kept.iter().any(|text| name(&path).starts_with(text)) {
                let _ = std::fs::remove_file(path);
            }
        }
    }

    fn path(&self, voice: &str, text: &str) -> PathBuf {
        let (text, voice) = (revision(text.as_bytes()), revision(voice.as_bytes()));
        self.dir.join(format!("{text}-{voice}.wav"))
    }

    fn of(&self, text: &str) -> Vec<PathBuf> {
        let text = revision(text.as_bytes());
        let mut files = self.files();
        files.retain(|path| name(path).starts_with(&text));
        files
    }

    fn files(&self) -> Vec<PathBuf> {
        let entries = std::fs::read_dir(&self.dir).into_iter().flatten();
        entries.filter_map(|e| Some(e.ok()?.path())).collect()
    }
}

fn name(path: &Path) -> &str {
    path.file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
}

fn read(path: &Path) -> Option<Pcm> {
    let (rate, samples) = wav::read(&std::fs::read(path).ok()?).ok()?;
    Some(Pcm { rate, samples })
}

/// Makes the clips the config asks for, for ever.
pub(crate) async fn maintain(b: Arc<Brain>) {
    let edge = Edge::new("clips");
    let mut status = b.cloud.status();
    loop {
        edge.note(&make_missing(&b).await);
        tokio::select! {
            () = tokio::time::sleep(RETRY) => {}
            () = b.clips.wanted.notified() => {}
            Ok(()) = status.changed() => {}
        }
    }
}

/// Voices what is missing in the first voice, up to the first failure.
async fn make_missing(b: &Brain) -> Result<(), String> {
    let live = b.live();
    let texts = wanted(b, &live);
    let order = voices(&live, &b.cloud, false);
    let Some((key, who)) = order.first() else {
        return Ok(());
    };
    if matches!(who, Who::Alice | Who::Local) && *b.cloud.status().borrow() != Status::Online {
        return Ok(());
    }
    let voice = signature(&live, who);
    b.clips.retain(&texts);
    let missing = texts.iter().filter(|t| !b.clips.path(&voice, t).exists());
    for (n, text) in missing.enumerate() {
        if n > 0 {
            tokio::time::sleep(GAP).await;
        }
        let pcm = collect(&live, &b.cloud, who, text).await;
        let pcm = pcm.map_err(|e| format!("«{text}» by {key}: {e}"))?;
        let kept = b.clips.keep(&voice, text, &pcm);
        kept.map_err(|e| format!("«{text}»: {e}"))?;
    }
    Ok(())
}

/// Without own models Alice answers in her own voice and the speaker's sounds
/// tell of failures.
fn wanted(b: &Brain, live: &Live) -> Vec<String> {
    let mut texts = vec![NO_NETWORK.to_owned()];
    if !live.config.models.is_empty() {
        texts.extend([SORRY, BROKE, DONE, NOT_DONE, REASK].map(str::to_owned));
        let set = b.skills.set();
        let rules = live.router.rules.iter().chain(set.rules());
        texts.extend(rules.filter_map(|r| r.ready_say().map(str::to_owned)));
        if live.config.fillers.enabled {
            texts.extend(all_fillers(&live.config));
        }
    }
    texts.sort();
    texts.dedup();
    texts
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{Fakes, config};
    use serde_json::json;
    use stationd_helpers::testing::temp_dir;

    fn pcm(sample: i16) -> Pcm {
        Pcm {
            rate: 8_000,
            samples: vec![sample; 4],
        }
    }

    #[test]
    fn a_filler_is_never_said_twice_running_nor_in_another_voice() {
        let clips = Clips::new(temp_dir("clips-pick"));
        clips.keep("v", "А.", &pcm(1)).unwrap();
        clips.keep("v", "Б.", &pcm(2)).unwrap();
        let phrases = ["А.", "Б.", "В."].map(String::from);
        let first = clips.pick("v", &phrases).unwrap();
        let second = clips.pick("v", &phrases).unwrap();
        assert_ne!(first, second);
        assert!(first != "В." && second != "В.", "it has no sound");
        assert_eq!(clips.pick("other", &phrases), None);
        assert_eq!(clips.any("Б."), Some(pcm(2)));
        std::fs::remove_dir_all(&clips.dir).unwrap();
    }

    #[test]
    fn a_new_voice_takes_the_place_of_the_old_one_phrase_by_phrase() {
        let clips = Clips::new(temp_dir("clips-voice"));
        clips.keep("old", SORRY, &pcm(1)).unwrap();
        clips.keep("old", "Лишняя.", &pcm(1)).unwrap();
        assert_eq!(clips.get("new", SORRY), None);
        assert_eq!(clips.any(SORRY), Some(pcm(1)), "better than nothing");
        clips.keep("new", SORRY, &pcm(2)).unwrap();
        assert_eq!(clips.any(SORRY), Some(pcm(2)));
        clips.retain(&[SORRY.to_owned()]);
        assert_eq!(clips.files().len(), 1);
        std::fs::remove_dir_all(&clips.dir).unwrap();
    }

    #[test]
    fn the_users_fillers_stand_in_for_the_standard_ones_by_category() {
        let config = config(json!({"fillers": {"phrases": {"search": ["Гляну."]}}}));
        assert_eq!(fillers(&config, Category::Search), ["Гляну."]);
        assert_eq!(fillers(&config, Category::Action).len(), 2);
        assert!(fillers(&config, Category::None).is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn clips_are_made_once_and_rules_are_voiced_without_a_router_section() {
        let mut fakes = Fakes::new(
            "clips-made",
            json!({"models": [{"provider": "p", "model": "m"}]}),
        );
        fakes.rule(json!({"match": "^пауза$", "tool": "pause", "say": "Поставила на паузу."}));
        let b = fakes.brain().await;
        make_missing(&b).await.unwrap();
        for text in ["Поставила на паузу.", SORRY, BROKE, NO_NETWORK, "Ищу."] {
            assert!(b.clips.any(text).is_some(), "{text}");
        }
        let made = fakes.cloud_sent().len();
        make_missing(&b).await.unwrap();
        assert_eq!(fakes.cloud_sent().len(), made);
    }

    #[tokio::test]
    async fn alice_clips_wait_until_the_cloud_is_online() {
        let mut fakes = Fakes::new("clips-offline", json!({}));
        fakes.cloud.status = Status::Connecting;
        let b = fakes.brain().await;
        make_missing(&b).await.unwrap();
        assert!(fakes.cloud_sent().is_empty());
        assert!(b.clips.any(NO_NETWORK).is_none());
    }
}
