//! `config.json`: only what differs from the defaults, so an empty one works.

use std::collections::BTreeMap;
use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use stationd_cloud::Status;
use stationd_providers::{DecisionRoute, HearingRoute, ModelRoute, Provider, Settings, VoiceRoute};
use stationd_skills::{RuleSpec, Values};

use crate::home::Problem;

mod apply;
mod check;
mod migrate;

pub use apply::{Edit, EditError, apply, revision, secrets};

/// The provider of a route that is Alice herself.
pub const ALICE: &str = "alice";

const PROMPT: &str = "Ты голосовой ассистент умной колонки. Отвечай по-русски, коротко и \
                      разговорно. Для погоды, новостей и умного дома пользуйся инструментами.";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub providers: BTreeMap<String, Provider>,
    /// Who answers. Empty, Alice takes the phrase with its sound.
    pub models: Vec<ModelRoute>,
    pub hearing: Vec<HearingRoute>,
    pub voices: Vec<VoiceRoute>,
    pub alice: Alice,
    /// The character of the user's own model.
    pub prompt: String,
    /// An IANA name; without it see [`timezone`].
    pub timezone: Option<String>,
    /// Under the config's directory, or absolute.
    pub skills_dir: String,
    pub skills: BTreeMap<String, bool>,
    pub integrations: BTreeMap<String, Map<String, Value>>,
    pub router: Router,
    pub fillers: Fillers,
    pub user_voice: UserVoice,
    /// Keeps the phrases to train a recognizer on.
    pub record_phrases: bool,
    pub live: LiveConfig,
    pub speaker: Speaker,
    pub panel: Panel,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            providers: BTreeMap::new(),
            models: Vec::new(),
            hearing: Vec::new(),
            voices: Vec::new(),
            alice: Alice::default(),
            prompt: PROMPT.into(),
            timezone: None,
            skills_dir: "skills".into(),
            skills: BTreeMap::new(),
            integrations: BTreeMap::new(),
            router: Router::default(),
            fillers: Fillers::default(),
            user_voice: UserVoice::default(),
            record_phrases: false,
            live: LiveConfig::default(),
            speaker: Speaker::default(),
            panel: Panel::default(),
        }
    }
}

/// Bidirectional real-time voice session (Gemini Live API) triggered by a
/// dedicated wake word.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LiveConfig {
    /// Wake word that starts a live conversation (e.g. `"yandex"`).
    /// `None` disables live voice sessions.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wake: Option<String>,
    /// Provider id from `providers` whose key (`keys/providers/<provider>`)
    /// is used; defaults to `"gemini"`.
    pub provider: String,
    /// Optional custom WebSocket or HTTP(S) endpoint URL (e.g. reverse proxy
    /// or compatible gateway).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Native-audio model id (the `models/` prefix is added automatically).
    pub model: String,
    /// Optional prebuilt voice name (`Aoede`, `Puck`, `Charon`, `Kore`, `Fenrir`, ...).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub voice: Option<String>,
    /// Optional system prompt override for live sessions.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    /// Enable Google Search grounding tool inside Gemini Live.
    pub search: bool,
    /// Expose stationd skills/tools to Gemini Live.
    pub tools: bool,
    /// Allow streaming microphone audio to Gemini while the speaker is talking
    /// (full-duplex voice barge-in).
    pub barge_in: bool,
    /// Seconds of silence after the last turn before ending the live session.
    pub idle_timeout_s: u64,
}

impl Default for LiveConfig {
    fn default() -> Self {
        Self {
            wake: None,
            provider: "gemini".into(),
            url: None,
            model: stationd_providers::gemini_live::DEFAULT_MODEL.into(),
            voice: None,
            prompt: None,
            search: true,
            tools: true,
            barge_in: true,
            idle_timeout_s: 30,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Alice {
    pub enabled: bool,
    pub voice: String,
}

impl Default for Alice {
    fn default() -> Self {
        Self {
            enabled: true,
            voice: "shitova.us".into(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Router {
    /// Decision models; none named, the built-in list for the providers there
    /// are, an empty list, none.
    pub models: Option<Vec<DecisionRoute>>,
    /// Tried before the manifests' own.
    pub rules: Vec<RuleSpec>,
    /// Routes Alice is asked about before the models.
    pub alice_first: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Fillers {
    pub enabled: bool,
    pub phrases: Option<Phrases>,
}

impl Default for Fillers {
    fn default() -> Self {
        Self {
            enabled: true,
            phrases: None,
        }
    }
}

/// In place of the built-in ones; an empty list keeps those.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Phrases {
    pub search: Vec<String>,
    pub music: Vec<String>,
    pub action: Vec<String>,
    pub generic: Vec<String>,
}

/// How an answer follows the way one spoke.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct UserVoice {
    pub whisper: bool,
    pub noise: bool,
    pub tempo: bool,
}

impl Default for UserVoice {
    fn default() -> Self {
        Self {
            whisper: true,
            noise: true,
            tempo: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Speaker {
    /// The wake words by the names of the stock models.
    pub wake: Vec<String>,
    pub led_color: Option<String>,
    pub wifi_country: String,
}

impl Default for Speaker {
    fn default() -> Self {
        Self {
            wake: vec!["alisa".into()],
            led_color: None,
            wifi_country: "RU".into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Panel {
    pub listen: String,
}

impl Default for Panel {
    fn default() -> Self {
        Self {
            listen: "0.0.0.0:8080".into(),
        }
    }
}

impl Config {
    /// Reads `config.json` in `dir`, an old one migrated first. Never fails: a
    /// bad file gives the last good one or the defaults, and says so.
    pub fn load(dir: &Path) -> (Self, Vec<Problem>) {
        let mut problems = match migrate::run(dir) {
            Ok(lost) => lost,
            Err(problem) => return (Self::default(), vec![problem]),
        };
        let (config, broken) = match read(&dir.join(FILE)) {
            Ok(text) => in_effect(dir, &text),
            Err(err) => (Self::default(), Some(err.into())),
        };
        if let Some(err) = broken {
            let text = format!("Настройки не прочитались, работают прежние или обычные: {err}");
            problems.push(Problem::bad("config", text).fix("Открыть config.json", "#more/raw"));
        }
        (config, problems)
    }

    pub fn engines(&self) -> Settings {
        Settings {
            providers: self.providers.clone(),
            models: self.models.clone(),
            hearing: self.hearing.clone(),
            voices: self.voices.clone(),
        }
    }

    pub fn values(&self) -> Values {
        Values {
            integrations: self.integrations.clone(),
            skills: self.skills.clone(),
        }
    }

    /// All wake words to load: `speaker.wake` plus `live.wake` if configured.
    pub fn wake_words(&self) -> Vec<String> {
        let mut words = self.speaker.wake.clone();
        if let Some(live_wake) = &self.live.wake
            && !words.iter().any(|w| w == live_wake)
        {
            words.push(live_wake.clone());
        }
        words
    }
}

/// Whether a wake-word hit from the spotter (e.g. `"яндекс"`) matches a
/// configured wake-word model name (e.g. `"yandex"`).
pub fn matches_wake(spot_word: &str, config_wake: &str) -> bool {
    let canonical = |s: &str| match s.trim().to_lowercase().as_str() {
        "alisa" | "алиса" => "alisa".to_owned(),
        "yandex" | "яндекс" => "yandex".to_owned(),
        other => other.to_owned(),
    };
    canonical(spot_word) == canonical(config_wake)
}

const FILE: &str = "config.json";
/// The file before the last change.
const BACKUP: &str = "config.json.bak";

/// A file that is not there is an empty one.
fn read(path: &Path) -> io::Result<Vec<u8>> {
    match std::fs::read(path) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        other => other,
    }
}

/// What works while `config.json` is `text`: the file before it when it is bad,
/// and why it is.
fn in_effect(dir: &Path, text: &[u8]) -> (Config, Option<EditError>) {
    match parse(text) {
        Ok(config) => (config, None),
        Err(err) => {
            let backup = read(&dir.join(BACKUP)).unwrap_or_default();
            (parse(&backup).unwrap_or_default(), Some(err))
        }
    }
}

fn parse(text: &[u8]) -> Result<Config, EditError> {
    if text.trim_ascii().is_empty() {
        return Ok(Config::default());
    }
    let value = serde_json::from_slice(text).map_err(|err| invalid(FILE, err))?;
    from_value(value)
}

/// `value` as a config whose parts fit together.
fn from_value(value: Value) -> Result<Config, EditError> {
    if !value.is_object() {
        return Err(invalid(FILE, "нужен объект JSON"));
    }
    let config: Config = serde_path_to_error::deserialize(value)
        .map_err(|err| invalid(err.path().to_string(), err.inner()))?;
    check::check(&config)?;
    Ok(config)
}

fn invalid(path: impl Into<String>, error: impl ToString) -> EditError {
    EditError::Invalid {
        path: path.into(),
        error: error.to_string(),
    }
}

/// The zone of the clock: the config's, else the one the cloud told, kept in
/// `<dir>/timezone`, else Moscow's.
pub fn timezone(dir: &Path, config: &Config) -> String {
    let told = || std::fs::read_to_string(dir.join("timezone")).ok();
    let name = config.timezone.clone().or_else(told).unwrap_or_default();
    match name.trim() {
        "" => "Europe/Moscow".into(),
        name => name.into(),
    }
}

/// Who does a step of an answer.
#[derive(Debug, Clone, PartialEq)]
pub enum Who<R> {
    /// The recognizer on the speaker itself; only for hearing.
    Local,
    Route(R),
    Alice,
}

/// Each stage in the order it is asked. Without `models` Alice takes the phrase
/// with its sound and the others are not used.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Chains {
    pub models: Vec<Who<ModelRoute>>,
    pub hearing: Vec<Who<HearingRoute>>,
    pub voices: Vec<Who<VoiceRoute>>,
}

/// Alice is the last of every stage unless the config puts her earlier, and
/// in none while she is off or the speaker has no account.
pub fn chains(config: &Config, local_up: bool, cloud: &Status) -> Chains {
    let alice = !matches!(cloud, Status::Off | Status::NoAccount | Status::Refused);
    let local = local_up.then_some(Who::Local);
    let heard = stage(&config.hearing, |r| &r.provider, alice);
    Chains {
        models: stage(&config.models, |r| &r.provider, alice),
        hearing: local.into_iter().chain(heard).collect(),
        voices: stage(&config.voices, |r| &r.provider, alice),
    }
}

fn stage<R: Clone>(routes: &[R], provider: impl Fn(&R) -> &str, alice: bool) -> Vec<Who<R>> {
    let named = routes.iter().any(|r| provider(r) == ALICE);
    routes
        .iter()
        .filter_map(|r| match provider(r) {
            ALICE => alice.then_some(Who::Alice),
            _ => Some(Who::Route(r.clone())),
        })
        .chain((alice && !named).then_some(Who::Alice))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use stationd_helpers::testing::temp_dir;

    #[test]
    fn an_empty_config_is_the_default_and_writes_nothing() {
        let empty: Config = serde_json::from_str("{}").unwrap();
        assert_eq!(empty, Config::default());
        let default = json!(Config::default());
        let sparse = stationd_helpers::json::sparse(json!(empty), &default);
        assert_eq!(sparse, json!({}));
    }

    #[test]
    fn a_broken_file_does_not_stop_the_speaker() {
        let dir = temp_dir("broken");
        assert_eq!(Config::load(&dir), (Config::default(), Vec::new()));
        for text in ["{\"models\":", "{\"modles\": []}", "[]"] {
            std::fs::write(dir.join(FILE), text).unwrap();
            let (config, problems) = Config::load(&dir);
            assert_eq!(config, Config::default());
            assert_eq!(problems[0].id, "config");
        }
        std::fs::write(dir.join(BACKUP), r#"{"record_phrases": true}"#).unwrap();
        let (config, problems) = Config::load(&dir);
        assert!(config.record_phrases);
        assert_eq!(problems.len(), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_zone_is_the_configs_or_the_clouds_or_moscow() {
        let dir = temp_dir("zone");
        let mut config = Config::default();
        assert_eq!(timezone(&dir, &config), "Europe/Moscow");
        std::fs::write(dir.join("timezone"), "Asia/Omsk\n").unwrap();
        assert_eq!(timezone(&dir, &config), "Asia/Omsk");
        config.timezone = Some("Asia/Tomsk".into());
        assert_eq!(timezone(&dir, &config), "Asia/Tomsk");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn alice_is_last_unless_she_is_put_earlier_or_is_away() {
        let config: Config = serde_json::from_value(json!({
            "models": [{"provider": "openrouter", "model": "m"}],
            "voices": [{"provider": "alice"}, {"provider": "openrouter", "voice": "v"}],
        }))
        .unwrap();
        let with = chains(&config, true, &Status::Online);
        assert!(matches!(with.models[..], [Who::Route(_), Who::Alice]));
        assert_eq!(with.hearing, [Who::Local, Who::Alice]);
        assert!(matches!(with.voices[..], [Who::Alice, Who::Route(_)]));
        let without = chains(&config, false, &Status::NoAccount);
        assert!(matches!(without.models[..], [Who::Route(_)]));
        assert!(without.hearing.is_empty());
        assert!(matches!(without.voices[..], [Who::Route(_)]));
    }

    #[test]
    fn live_wake_word_matching_and_dedup() {
        assert!(matches_wake("яндекс", "yandex"));
        assert!(matches_wake("Яндекс", "yandex"));
        assert!(matches_wake("yandex", "yandex"));
        assert!(matches_wake("алиса", "alisa"));
        assert!(!matches_wake("алиса", "yandex"));
        assert!(matches_wake("gemini", "gemini"));

        let config: Config = serde_json::from_value(json!({
            "live": {"wake": "yandex"}
        }))
        .unwrap();
        assert_eq!(config.wake_words(), ["alisa", "yandex"]);

        let config: Config = serde_json::from_value(json!({
            "speaker": {"wake": ["alisa", "yandex"]},
            "live": {"wake": "yandex"}
        }))
        .unwrap();
        assert_eq!(config.wake_words(), ["alisa", "yandex"]);
    }
}
