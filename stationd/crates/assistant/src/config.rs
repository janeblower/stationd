//! `config.json`: only what differs from the defaults, so an empty one works.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use stationd_cloud::Status;
use stationd_providers::{DecisionRoute, HearingRoute, ModelRoute, Provider, Settings, VoiceRoute};
use stationd_skills::{RuleSpec, Values};

use crate::home::Problem;

mod apply;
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
            speaker: Speaker::default(),
            panel: Panel::default(),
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
        let text = std::fs::read(dir.join("config.json")).unwrap_or_default();
        if text.trim_ascii().is_empty() {
            return Self::default().alone();
        }
        match serde_json::from_slice(&text) {
            Ok(config) => (config, Vec::new()),
            Err(err) => {
                let text = format!("Настройки не прочитались: {err}");
                (Self::default(), vec![Problem::bad("config", text)])
            }
        }
    }

    fn alone(self) -> (Self, Vec<Problem>) {
        (self, Vec::new())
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

    #[test]
    fn an_empty_config_is_the_default_and_writes_nothing() {
        let empty: Config = serde_json::from_str("{}").unwrap();
        assert_eq!(empty, Config::default());
        let default = json!(Config::default());
        let sparse = stationd_helpers::json::sparse(json!(empty), &default);
        assert_eq!(sparse, json!({}));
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
}
