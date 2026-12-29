//! stationd configuration: providers and ordered fallback chains per cascade stage.
//!
//! API keys never appear in the config itself; each provider names a file that
//! holds its key, so the config can be shown and edited without exposing them.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::legacy::voices::VoicePolicy;

mod legacy;

pub use stationd_helpers::legacy::convert::AudioFormat;
pub use stationd_helpers::legacy::web::{
    HTTP_METHODS, HttpAuth, HttpConnection, fill, whole_placeholder,
};
pub use stationd_providers::legacy::config::{
    ALICE_MODEL, AliceProvider, Connections, DirectiveTool, HA, HaSpeech, HomeAssistantConnection,
    HttpSpeech, HttpStt, HttpTts, LlmApi, LlmRoute, OpenAiProvider, Provider, Secret, Stage,
    SttAudio, SttRoute, TtsResponse, TtsRoute, Upload, WebsocketProvider, WsProtocol,
    WyomingProvider,
};
pub use stationd_skills::legacy::config::{
    BUILTIN, Connection, DEVICE, HTTP_MAX_BYTES, HaScriptTool, HttpTool, Implementation, Offer,
    OpenMeteoConnection, Plan, Plugin, RHAI_MAX_SCRIPT_BYTES, RadioConnection, RhaiTool,
    RssConnection, Settings, Skill, Tool, builtin_package, builtin_tool, connection,
    connection_key_file, parse_manifest, split_mcp, validate as plugins_valid,
};

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("read {path}: {source}")]
    Read {
        path: String,
        source: std::io::Error,
    },
    #[error("parse config: {0}")]
    Parse(#[from] serde_json::Error),
    #[error("invalid config: {0}")]
    Invalid(String),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// IANA zone used for the time the assistant reports; the device clock is UTC.
    pub timezone: String,
    #[serde(default)]
    pub providers: BTreeMap<String, Provider>,
    #[serde(default)]
    pub stt: Vec<SttRoute>,
    #[serde(default)]
    pub llm: Vec<LlmRoute>,
    #[serde(default)]
    pub tts: Vec<TtsRoute>,
    /// Picks the preferred voice; without it the `tts` order is used as is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voice_policy: Option<VoicePolicy>,
    /// How sure a phrase with a score must be.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_asr: Option<LocalAsr>,
    /// Keeps every utterance and its transcripts for training the offline
    /// recognizer; without it nothing is kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capture: Option<crate::legacy::capture::Settings>,
    #[serde(default)]
    pub assistant: Assistant,
    /// Bounds each tool call; a slow tool returns an error to the model.
    #[serde(default = "default_tool_timeout")]
    pub tool_timeout_ms: u64,
    /// Connections, tools and skills, by plugin id; built-in plugins that
    /// are left out keep their defaults.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub plugins: BTreeMap<String, Plugin>,
    /// Picks a route for each request before the model; without it every
    /// request goes to the model with every tool.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub router: Option<crate::legacy::router::Router>,
    /// Phrases said while a slow answer is on its way; without it, the
    /// standard ones.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fillers: Option<crate::legacy::fillers::Settings>,
    /// Whisper, false triggers, noise and tempo read from the user's voice;
    /// without it, the defaults.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_voice: Option<crate::legacy::voice_features::Settings>,
    /// The speaker's own hardware and what it listens for.
    #[serde(default, skip_serializing_if = "Platform::is_default")]
    pub platform: Platform,
    /// Native Yandex cloud integration (Keymaster, OAuth2, Quasar backend,
    /// persistent Alice UniProxy).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub yandex: Option<stationd_cloud::legacy::YandexConfig>,
    /// The web UI for editing this config; without it the UI is off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ui: Option<Ui>,
    /// The directory of the config file; connection secrets live in its
    /// `keys/`, so a plugin cannot point them at another file.
    #[serde(skip)]
    pub dir: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Platform {
    /// Speaker hardware profile (`auto`, `cucumber`, `yandexmicro`).
    #[serde(
        default,
        skip_serializing_if = "stationd_core::legacy::profile::HardwareModel::is_auto"
    )]
    pub model: stationd_core::legacy::profile::HardwareModel,
    /// Station Lite enclosure color for LED 3x3 calibration (`beige`, `green`,
    /// `pink`, `purple`, `red`, `yellow`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub led_color: Option<String>,
    /// The stock activation models that hear the wake word.
    #[serde(default = "default_wake")]
    pub wake: Vec<PathBuf>,
    /// The models of `wake` whose word asr-golos must hear too: «яндекс»
    /// takes «Джарвис» for itself.
    #[serde(default = "default_wake_confirm")]
    pub wake_confirm: Vec<PathBuf>,
    /// The words of the stock command model heard without the wake word
    /// while the player plays or an alarm rings.
    #[serde(default = "default_commands")]
    pub commands: Vec<String>,
    /// Keep the sound of every wake word check in `wake-samples/` beside
    /// the log: it records the room, so only for tuning.
    #[serde(default)]
    pub wake_samples: bool,
    /// The `wake-verify` helper that runs a model's stock second stage
    /// (`verifier-model/`) on the NPU before asr-golos is asked.
    #[serde(default)]
    pub wake_verify: Option<PathBuf>,
    /// With no known Wi-Fi network for this many minutes the speaker
    /// becomes the setup network; 0 leaves that to the action button held
    /// for 5 s.
    #[serde(default = "default_wifi_setup_after_min")]
    pub wifi_setup_after_min: u64,
    /// The Wi-Fi region set at start: the driver comes up in
    /// the world one, which only listens on most 5 GHz channels.
    #[serde(default = "default_wifi_country")]
    pub wifi_country: String,
}

impl Default for Platform {
    fn default() -> Self {
        Self {
            model: stationd_core::legacy::profile::HardwareModel::Auto,
            led_color: None,
            wake: default_wake(),
            wake_confirm: default_wake_confirm(),
            commands: default_commands(),
            wake_samples: false,
            wake_verify: None,
            wifi_setup_after_min: default_wifi_setup_after_min(),
            wifi_country: default_wifi_country(),
        }
    }
}

fn default_wifi_country() -> String {
    "RU".into()
}

fn default_wifi_setup_after_min() -> u64 {
    3
}

fn default_wake() -> Vec<PathBuf> {
    vec!["alisa".into()]
}

fn default_wake_confirm() -> Vec<PathBuf> {
    vec!["yandex".into()]
}

fn default_commands() -> Vec<String> {
    [
        "стоп",
        "хватит",
        "пауза",
        "тише",
        "громче",
        "дальше",
        "следующий",
    ]
    .map(String::from)
    .to_vec()
}

impl Platform {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ui {
    pub listen: String,
    /// Holds the UI password; it should be readable by root only.
    pub password_file: String,
    #[serde(default)]
    pub tls: UiTls,
}

/// `auto` makes a self-signed certificate on first start and keeps it next
/// to the config; it is the default, so the password never crosses the
/// network in the clear unless `off` asks for that.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum UiTls {
    Mode(TlsMode),
    Files(TlsFiles),
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TlsMode {
    Off,
    Auto,
}

/// A certificate chain and its private key, both PEM.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TlsFiles {
    pub cert_file: String,
    pub key_file: String,
}

impl Default for UiTls {
    fn default() -> Self {
        Self::Mode(TlsMode::Auto)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocalAsr {
    /// The offline recognizer's command vocabulary, one `word id` per line.
    #[serde(default = "default_command_words")]
    pub command_words: String,
    /// A phrase with a lower score goes to the next route.
    #[serde(default = "default_golos_min_score")]
    pub golos_min_score: f64,
    /// Phrases made only of command words are trusted down to this score:
    /// they are short, and short phrases score low even when right.
    #[serde(default = "default_command_min_score")]
    pub golos_command_min_score: f64,
}

impl Default for LocalAsr {
    fn default() -> Self {
        Self {
            command_words: default_command_words(),
            golos_min_score: default_golos_min_score(),
            golos_command_min_score: default_command_min_score(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Assistant {
    #[serde(default)]
    pub system_prompt: String,
    /// Spoken when no answer could be produced.
    #[serde(default)]
    pub error_phrase: String,
    /// Spoken when a request failed because a provider balance ran out.
    #[serde(default)]
    pub no_balance_phrase: String,
    /// Where the synthesized phrases are kept so they play without network.
    #[serde(default = "default_phrases_dir")]
    pub phrases_dir: String,
    #[serde(default = "default_history_turns")]
    pub history_turns: usize,
    #[serde(default = "default_history_ttl")]
    pub history_ttl_s: u64,
}

impl Default for Assistant {
    fn default() -> Self {
        Self {
            system_prompt: String::new(),
            error_phrase: String::new(),
            no_balance_phrase: String::new(),
            phrases_dir: default_phrases_dir(),
            history_turns: default_history_turns(),
            history_ttl_s: default_history_ttl(),
        }
    }
}

fn default_golos_min_score() -> f64 {
    -1.8
}

fn default_command_words() -> String {
    "/system/vendor/quasar/spotter_models/command/words.txt".into()
}

fn default_command_min_score() -> f64 {
    -3.5
}

fn default_phrases_dir() -> String {
    "phrases".into()
}

fn default_history_turns() -> usize {
    6
}

fn default_history_ttl() -> u64 {
    300
}

fn default_tool_timeout() -> u64 {
    3_000
}

impl Config {
    /// The enabled Alice provider, if any.
    pub fn alice(&self) -> Option<&AliceProvider> {
        self.providers.values().find_map(Provider::alice)
    }

    /// Whether the native Yandex runtime runs.
    pub fn yandex_runs(&self) -> bool {
        self.yandex.as_ref().is_some_and(|y| y.enabled)
    }

    /// Whether native Alice takes the phrases whole. Only for want of a
    /// chain: with all three, a phrase goes along them, and Alice is one of
    /// their providers.
    pub fn alice_takes_phrases(&self) -> bool {
        self.yandex_runs() && (self.stt.is_empty() || self.llm.is_empty() || self.tts.is_empty())
    }

    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let text = std::fs::read_to_string(path).map_err(|source| ConfigError::Read {
            path: path.display().to_string(),
            source,
        })?;
        let mut config = Self::from_json(&text)?;
        config.validate()?;
        config.dir = path.parent().map(Path::to_path_buf).unwrap_or_default();
        Ok(config)
    }

    /// Parses a config, an old one too.
    pub fn from_json(text: &str) -> Result<Self, ConfigError> {
        let mut value: serde_json::Value = serde_json::from_str(text)?;
        legacy::forget_maind(&mut value);
        legacy::migrate(&mut value).map_err(ConfigError::Invalid)?;
        Ok(serde_json::from_value(value)?)
    }

    /// The config with plugin `manifest` added, or replacing the user
    /// plugin with the same id, once the result is valid.
    pub fn with_plugin(&self, manifest: serde_json::Value) -> Result<(String, Self), ConfigError> {
        let (id, plugin) = parse_manifest(manifest).map_err(ConfigError::Invalid)?;
        let mut config = self.clone();
        config.plugins.insert(id.clone(), plugin);
        config.validate()?;
        Ok((id, config))
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        let invalid = |msg: String| Err(ConfigError::Invalid(msg));
        if jiff::tz::TimeZone::get(&self.timezone).is_err() {
            return invalid(format!("unknown timezone {}", self.timezone));
        }
        let country = &self.platform.wifi_country;
        if country.len() != 2 || !country.bytes().all(|b| b.is_ascii_uppercase()) {
            return invalid(format!(
                "platform.wifi_country {country}: two capital letters, as RU"
            ));
        }
        for (name, p) in &self.providers {
            p.validate(self)
                .or_else(|e| invalid(format!("provider {name}: {e}")))?;
        }
        let chains = [
            (
                "stt",
                Stage::Stt,
                self.stt.iter().map(|r| &r.provider).collect::<Vec<_>>(),
            ),
            (
                "llm",
                Stage::Llm,
                self.llm.iter().map(|r| &r.provider).collect(),
            ),
            (
                "tts",
                Stage::Tts,
                self.tts.iter().map(|r| &r.provider).collect(),
            ),
        ];
        for (name, stage, providers) in chains {
            if providers.is_empty() {
                if self.yandex_runs() {
                    continue;
                }
                return invalid(format!("{name}: at least one route is required"));
            }
            for p in providers {
                match self.providers.get(p) {
                    None => return invalid(format!("{name}: unknown provider {p}")),
                    Some(kind) if !kind.serves(stage) => {
                        return invalid(format!(
                            "{name}: provider {p} ({}) cannot serve it",
                            kind.kind()
                        ));
                    }
                    Some(_) => {}
                }
            }
        }
        if let Some(r) = self.tts.iter().find(|r| r.pcm_rate == 0) {
            return invalid(format!("tts {}: pcm_rate must be positive", r.name));
        }
        let mut names = std::collections::BTreeSet::new();
        if let Some(r) = self.tts.iter().find(|r| !names.insert(r.name.as_str())) {
            return invalid(format!("tts: duplicate voice name {}", r.name));
        }
        if let Some(policy) = &self.voice_policy {
            policy.validate().map_err(ConfigError::Invalid)?;
            if let Some(v) = policy.voices().iter().find(|v| !names.contains(v.as_str())) {
                return invalid(format!("voice_policy: unknown voice {v}"));
            }
        }
        plugins_valid(&self.plugins).map_err(ConfigError::Invalid)?;
        if let Some(router) = &self.router {
            router
                .validate(&self.providers)
                .map_err(ConfigError::Invalid)?;
        }
        if let Some(fillers) = &self.fillers {
            fillers.validate().map_err(ConfigError::Invalid)?;
        }
        if let Some(voice) = &self.user_voice {
            voice.validate().map_err(ConfigError::Invalid)?;
        }
        Ok(())
    }

    /// Where the secret of connection `id` is kept.
    pub fn connection_key_file(&self, id: &str) -> PathBuf {
        connection_key_file(&self.dir, id)
    }

    /// Reads the key file of every OpenAI-compatible provider.
    pub fn load_keys(&self) -> Result<BTreeMap<String, Secret>, ConfigError> {
        self.providers
            .iter()
            .filter_map(|(name, p)| Some((name, p.openai()?)))
            .map(|(name, p)| {
                let key =
                    std::fs::read_to_string(&p.key_file).map_err(|source| ConfigError::Read {
                        path: p.key_file.clone(),
                        source,
                    })?;
                Ok((name.clone(), Secret::new(key.trim())))
            })
            .collect()
    }
}

impl Connections for Config {
    fn home_assistant(&self, id: &str) -> Option<&HomeAssistantConnection> {
        match connection(&self.plugins, id) {
            Some(Connection::HomeAssistant(c)) => Some(c),
            _ => None,
        }
    }

    fn http(&self, id: &str) -> Option<&HttpConnection> {
        match connection(&self.plugins, id) {
            Some(Connection::Http(c)) => Some(c),
            _ => None,
        }
    }

    fn key_file(&self, id: &str) -> PathBuf {
        self.connection_key_file(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"{
        "timezone": "Asia/Bangkok",
        "providers": {
            "openrouter": {"base_url": "https://openrouter.ai/api/v1", "key_file": "keys/or"}
        },
        "stt": [{"provider": "openrouter", "model": "openai/gpt-4o-mini-transcribe", "language": "ru"}],
        "llm": [{"provider": "openrouter", "model": "m", "extra": {"reasoning": {"enabled": false}}}],
        "tts": [
            {"name": "a", "provider": "openrouter", "model": "t", "voice": "v", "pcm_rate": 44100},
            {"name": "b", "provider": "openrouter", "model": "t", "voice": "w", "pcm_rate": 44100}
        ],
        "voice_policy": {"mode": "random", "pool": ["a", "b"]},
        "local_asr": {},
        "assistant": {"system_prompt": "p", "error_phrase": "e", "no_balance_phrase": "b"},
        "skills": {
            "weather": {"name": "Москва", "latitude": 55.75, "longitude": 37.62},
            "home_assistant": {"base_url": "https://ha.example", "token_file": "keys/ha"},
            "news": {},
            "radio": {}
        }
    }"#;

    fn sample() -> Config {
        Config::from_json(SAMPLE).unwrap()
    }

    #[test]
    fn alice_takes_the_phrases_whole_only_for_want_of_a_chain() {
        let mut c = sample();
        c.yandex = Some(serde_json::from_str(r#"{"enabled": true}"#).unwrap());
        assert!(c.yandex_runs() && !c.alice_takes_phrases());
        for chain in ["stt", "llm", "tts"] {
            let mut c = c.clone();
            match chain {
                "stt" => c.stt.clear(),
                "llm" => c.llm.clear(),
                _ => c.tts.clear(),
            }
            assert!(c.alice_takes_phrases(), "no {chain}");
        }
        c.yandex = None;
        c.stt.clear();
        assert!(!c.alice_takes_phrases());
    }

    #[test]
    fn parses_with_defaults() {
        let c = sample();
        c.validate().unwrap();
        assert_eq!(c.stt[0].timeout_ms, 4_000);
        assert_eq!(c.llm[0].timeout_ms, 6_000);
        assert_eq!(c.llm[0].extra["reasoning"]["enabled"], false);
        assert_eq!(c.assistant.history_turns, 6);
        assert_eq!(c.assistant.phrases_dir, "phrases");
        assert!(!c.providers["openrouter"].openai().unwrap().balance_check);
        let local = c.local_asr.as_ref().unwrap();
        assert_eq!(
            (local.golos_min_score, local.golos_command_min_score),
            (-1.8, -3.5)
        );
        assert_eq!(local, &LocalAsr::default());
        assert!(local.command_words.ends_with("command/words.txt"));
    }

    #[test]
    fn roundtrips_through_json() {
        let c = sample();
        let back: Config = serde_json::from_str(&serde_json::to_string(&c).unwrap()).unwrap();
        assert_eq!(back, c);
    }

    #[test]
    fn the_platform_has_defaults_and_a_checked_country() {
        let mut c = sample();
        assert_eq!(c.platform.wake, [PathBuf::from("alisa")]);
        assert_eq!(c.platform.wake_confirm, [PathBuf::from("yandex")]);
        assert!(c.platform.commands.iter().any(|w| w == "стоп"));
        assert!(!c.platform.wake_samples);
        assert_eq!(c.platform.wifi_country, "RU");
        c.platform.wifi_country = "ru".into();
        assert!(c.validate().is_err());
    }

    #[test]
    fn rejects_unknown_fields() {
        let text = SAMPLE.replace("\"timezone\"", "\"time_zone\"");
        assert!(Config::from_json(&text).is_err());
    }

    #[test]
    fn rejects_routes_to_unknown_providers() {
        let mut c = sample();
        c.llm[0].provider = "nope".into();
        let err = c.validate().unwrap_err().to_string();
        assert!(err.contains("llm: unknown provider nope"), "{err}");
    }

    #[test]
    fn rejects_empty_chains() {
        let mut c = sample();
        c.tts.clear();
        assert!(c.validate().unwrap_err().to_string().contains("tts"));
    }

    #[test]
    fn rejects_duplicate_voice_names() {
        let mut c = sample();
        c.tts[1].name = "a".into();
        assert!(
            c.validate()
                .unwrap_err()
                .to_string()
                .contains("duplicate voice name a")
        );
    }

    #[test]
    fn rejects_policy_with_unknown_voice() {
        let mut c = sample();
        c.voice_policy = Some(VoicePolicy::Fixed { voice: "zz".into() });
        assert!(
            c.validate()
                .unwrap_err()
                .to_string()
                .contains("unknown voice zz")
        );
        c.voice_policy = Some(VoicePolicy::Weekdays {
            days: vec!["a".into()],
        });
        assert!(c.validate().is_err());
    }

    #[test]
    fn old_skills_section_loads_as_plugins_and_saves_as_them() {
        let c = sample();
        c.validate().unwrap();
        assert_eq!(c.tool_timeout_ms, 3_000);
        assert_eq!(
            c.plugins.keys().collect::<Vec<_>>(),
            ["home_assistant", "news", "radio", "weather"]
        );
        let text = serde_json::to_string(&c).unwrap();
        assert!(!text.contains("\"skills\":{\"weather"), "{text}");
        assert_eq!(Config::from_json(&text).unwrap(), c);
    }

    #[test]
    fn old_disabled_skills_and_domains_are_kept() {
        let text = SAMPLE.replace(
            "\"skills\": {",
            "\"skills\": {\"timeout_ms\": 900, \"disabled\": [\"timers\", \"volume\"],",
        );
        let text = text.replace(
            "\"token_file\": \"keys/ha\"",
            "\"token_file\": \"keys/ha\", \"domains\": [\"light\", \"switch\"]",
        );
        let c = Config::from_json(&text).unwrap();
        c.validate().unwrap();
        assert_eq!(c.tool_timeout_ms, 900);
        let offered = Plan::new(&c.plugins).offered(|_| true);
        assert!(!offered.contains_key("set_timer") && offered.contains_key("set_reminder"));
        assert_eq!(Plan::new(&c.plugins).ha_domains(), ["light", "switch"]);
        let bad = SAMPLE.replace("\"skills\": {", "\"skills\": {\"disabled\": [\"alarm\"],");
        assert!(
            Config::from_json(&bad)
                .unwrap_err()
                .to_string()
                .contains("alarm")
        );
    }

    #[test]
    fn plugins_are_validated_with_the_config() {
        let mut c = sample();
        c.plugins.insert("x".into(), Plugin::default());
        assert!(c.validate().unwrap_err().to_string().contains("plugins.x"));
    }

    #[test]
    fn imported_plugins_are_validated_before_they_are_added() {
        let c = sample();
        let manifest = serde_json::json!({"id": "climate", "title": "Климат",
            "skills": {"climate": {"title": "Климат", "tools": ["ha_call"],
                                   "ha_domains": ["climate"]}}});
        let (id, with) = c.with_plugin(manifest.clone()).unwrap();
        assert_eq!(id, "climate");
        assert_eq!(with.plugins.len(), c.plugins.len() + 1);
        assert!(
            with.with_plugin(manifest.clone()).is_ok(),
            "re-import replaces"
        );
        let mut bad = manifest;
        bad["skills"]["climate"]["ha_domains"] = serde_json::json!(["shell_command"]);
        assert!(c.with_plugin(bad).is_err());
    }

    #[test]
    fn rejects_unknown_timezone() {
        let mut c = sample();
        c.timezone = "Mars/Olympus".into();
        assert!(c.validate().is_err());
    }

    #[test]
    fn speech_kinds_serve_only_their_stages() {
        let mut c = sample();
        let ws: Provider =
            serde_json::from_value(serde_json::json!({"kind": "websocket", "url": "ws://h:2700"}))
                .unwrap();
        c.providers.insert("vosk".into(), ws);
        c.stt[0].provider = "vosk".into();
        c.validate().unwrap();
        c.tts[0].provider = "vosk".into();
        let err = c.validate().unwrap_err().to_string();
        assert!(
            err.contains("tts: provider vosk (websocket) cannot serve it"),
            "{err}"
        );
    }

    #[test]
    fn speech_providers_need_their_connections() {
        let mut c = sample();
        let ha: Provider =
            serde_json::from_value(serde_json::json!({"kind": "home_assistant"})).unwrap();
        c.providers.insert("ha".into(), ha);
        c.validate().unwrap();
        let elsewhere: Provider = serde_json::from_value(
            serde_json::json!({"kind": "home_assistant", "connection": "nope"}),
        )
        .unwrap();
        c.providers.insert("ha".into(), elsewhere);
        assert!(
            c.validate()
                .unwrap_err()
                .to_string()
                .contains("provider ha")
        );
        let http: Provider = serde_json::from_value(
            serde_json::json!({"kind": "http", "connection": "home_assistant", "stt": {"url": "/"}}),
        )
        .unwrap();
        c.providers.insert("ha".into(), http);
        assert!(
            c.validate()
                .unwrap_err()
                .to_string()
                .contains("no http connection")
        );
    }

    #[test]
    fn documented_http_speech_example_validates() {
        let mut v: serde_json::Value = serde_json::from_str(SAMPLE).unwrap();
        v.as_object_mut().unwrap().remove("skills");
        v["plugins"] = serde_json::json!({"speech": {"title": "Речь", "connections": {"whisper_cpp":
            {"type": "http", "base_url": "http://192.168.1.10:8080", "allow_private": true}}}});
        v["providers"]["whisper-cpp"] = serde_json::json!({"kind": "http",
            "connection": "whisper_cpp", "stt": {"url": "/inference",
            "fields": {"response_format": "json", "language": "{lang}"}, "transcript": "/text"}});
        v["stt"] = serde_json::json!([{"provider": "whisper-cpp", "language": "ru"}]);
        Config::from_json(&v.to_string())
            .unwrap()
            .validate()
            .unwrap();
    }

    #[test]
    fn only_openai_providers_have_keys() {
        let mut c = sample();
        let wy: Provider =
            serde_json::from_value(serde_json::json!({"kind": "wyoming", "address": "h:10300"}))
                .unwrap();
        c.providers.insert("wy".into(), wy);
        let dir = std::env::temp_dir().join(format!("stationd-keys-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let key = dir.join("or");
        std::fs::write(
            &key, "k
",
        )
        .unwrap();
        let Some(Provider::Openai(or)) = c.providers.get_mut("openrouter") else {
            panic!("openai")
        };
        or.key_file = key.display().to_string();
        assert_eq!(
            c.load_keys().unwrap().keys().collect::<Vec<_>>(),
            ["openrouter"]
        );
    }

    #[test]
    fn secret_debug_is_redacted() {
        let s = Secret::new("sk-123");
        assert_eq!(format!("{s:?}"), "Secret(<redacted>)");
        assert_eq!(s.expose(), "sk-123");
    }
}
