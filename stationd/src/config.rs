//! stationd configuration: providers and ordered fallback chains per cascade stage.
//!
//! API keys never appear in the config itself; each provider names a file that
//! holds its key, so the config can be shown and edited without exposing them.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::voices::VoicePolicy;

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
    pub listen: String,
    /// IANA zone used for the time the assistant reports; the device clock is UTC.
    pub timezone: String,
    pub providers: BTreeMap<String, Provider>,
    pub stt: Vec<SttRoute>,
    pub llm: Vec<LlmRoute>,
    pub tts: Vec<TtsRoute>,
    /// Picks the preferred voice; without it the `tts` order is used as is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voice_policy: Option<VoicePolicy>,
    /// Use the speaker's offline recognizer before cloud speech recognition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_asr: Option<LocalAsr>,
    pub assistant: Assistant,
    /// Tools the model may call: weather, Home Assistant, news, radio,
    /// timers, reminders, volume.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skills: Option<Skills>,
    /// The web UI for editing this config; without it the UI is off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ui: Option<Ui>,
}

/// Home Assistant domains that must never be callable by voice, whatever
/// `domains` says: they restart, reconfigure or run arbitrary commands.
pub const FORBIDDEN_HA_DOMAINS: [&str; 10] = [
    "homeassistant",
    "hassio",
    "backup",
    "recorder",
    "logger",
    "system_log",
    "shell_command",
    "python_script",
    "pyscript",
    "rest_command",
];

/// Skills that `skills.disabled` can switch off.
pub const SKILL_NAMES: [&str; 6] = ["weather", "news", "radio", "timers", "reminders", "volume"];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Skills {
    /// Bounds each tool call; a slow tool returns an error to the model.
    #[serde(default = "default_skill_timeout")]
    pub timeout_ms: u64,
    /// Skills from `SKILL_NAMES` switched off; their settings stay in place.
    /// Home Assistant skills are switched by `home_assistant.domains`.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub disabled: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weather: Option<WeatherSkill>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home_assistant: Option<HomeAssistantSkill>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub news: Option<NewsSkill>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub radio: Option<RadioSkill>,
}

/// Internet radio on the speaker's player, by station name. The player has no
/// ICY demuxer, so Icecast/Shoutcast streams fail; HLS playlists play.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RadioSkill {
    #[serde(default = "default_radio_stations")]
    pub stations: BTreeMap<String, String>,
    /// Played when no station is named.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
}

impl RadioSkill {
    /// `default`, else the first built-in station still listed, else the
    /// first by name: `stations` is sorted, so its own order means nothing.
    pub fn default_station(&self) -> Option<&str> {
        let builtin = DEFAULT_RADIO.iter().map(|(name, _)| *name);
        self.default
            .as_deref()
            .into_iter()
            .chain(builtin)
            .find(|name| self.stations.contains_key(*name))
            .or_else(|| self.stations.keys().next().map(String::as_str))
    }
}

/// Headlines from RSS feeds, for retelling the news.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewsSkill {
    #[serde(default = "default_news_feeds")]
    pub feeds: Vec<String>,
}

/// Open-Meteo forecasts; the home place answers questions that name no city.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WeatherSkill {
    pub name: String,
    pub latitude: f64,
    pub longitude: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HomeAssistantSkill {
    pub base_url: String,
    /// Holds a long-lived access token; read on every use, so the skill
    /// starts working as soon as the file appears.
    pub token_file: String,
    /// Domains whose services may be called by voice.
    #[serde(default = "default_ha_domains")]
    pub domains: Vec<String>,
    /// How long the entity list is reused before it is fetched again.
    #[serde(default = "default_ha_cache")]
    pub cache_s: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ui {
    pub listen: String,
    /// Holds the UI password; it should be readable by root only.
    pub password_file: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocalAsr {
    /// maind's log, where the offline recognizer's phrases appear.
    #[serde(default = "default_maind_log")]
    pub log: String,
    /// Phrases with a lower `acoustic_score` go to cloud recognition instead.
    #[serde(default = "default_min_score")]
    pub min_score: f64,
    /// The offline recognizer's command vocabulary, one `word id` per line.
    #[serde(default = "default_command_words")]
    pub command_words: String,
    /// Phrases made only of command words are trusted down to this score:
    /// they are short, and short phrases score low even when right.
    #[serde(default = "default_command_min_score")]
    pub command_min_score: f64,
    /// How long to wait for the phrase once aliced asks for the answer.
    #[serde(default = "default_local_wait")]
    pub wait_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Provider {
    /// OpenAI-compatible API root, e.g. `https://openrouter.ai/api/v1`.
    pub base_url: String,
    pub key_file: String,
    /// The provider reports its balance at `GET {base_url}/credits` (OpenRouter).
    #[serde(default)]
    pub balance_check: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SttRoute {
    pub provider: String,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    #[serde(default = "default_stt_timeout")]
    pub timeout_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LlmRoute {
    pub provider: String,
    pub model: String,
    #[serde(default = "default_llm_timeout")]
    pub timeout_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
    /// Extra chat-completions fields merged into the request body as is.
    #[serde(default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TtsRoute {
    /// Unique name the voice policy refers to.
    pub name: String,
    pub provider: String,
    pub model: String,
    pub voice: String,
    /// Sample rate of the raw 16-bit mono PCM the model returns.
    pub pcm_rate: u32,
    #[serde(default = "default_tts_timeout")]
    pub timeout_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Assistant {
    pub system_prompt: String,
    /// Spoken when no answer could be produced.
    pub error_phrase: String,
    /// Spoken when a request failed because a provider balance ran out.
    pub no_balance_phrase: String,
    /// Where the synthesized phrases are kept so they play without network.
    #[serde(default = "default_phrases_dir")]
    pub phrases_dir: String,
    #[serde(default = "default_history_turns")]
    pub history_turns: usize,
    #[serde(default = "default_history_ttl")]
    pub history_ttl_s: u64,
}

fn default_stt_timeout() -> u64 {
    4_000
}

fn default_llm_timeout() -> u64 {
    6_000
}

fn default_tts_timeout() -> u64 {
    4_000
}

fn default_maind_log() -> String {
    "/data/quasar/daemons_logs/maind.log".into()
}

fn default_min_score() -> f64 {
    -0.8
}

fn default_command_words() -> String {
    "/system/vendor/quasar/spotter_models/command/words.txt".into()
}

fn default_command_min_score() -> f64 {
    -3.5
}

fn default_local_wait() -> u64 {
    150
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

pub(crate) fn default_skill_timeout() -> u64 {
    3_000
}

fn default_ha_domains() -> Vec<String> {
    [
        "light",
        "switch",
        "cover",
        "climate",
        "media_player",
        "fan",
        "scene",
        "script",
    ]
    .map(String::from)
    .into()
}

/// Russian-language feeds that answer from the speaker's network; RBC and
/// TASS carry short descriptions, RIA only headlines.
fn default_news_feeds() -> Vec<String> {
    [
        "https://rssexport.rbc.ru/rbcnews/news/30/full.rss",
        "https://tass.ru/rss/v2.xml",
        "https://ria.ru/export/rss2/archive/index.xml",
    ]
    .map(String::from)
    .into()
}

/// Built-in stations by name and HLS path, the default one first.
const DEFAULT_RADIO: [(&str, &str); 6] = [
    ("Радио Рекорд", "radiorecord.hostingradio.ru/record"),
    ("Рекорд Рок", "radiorecord.hostingradio.ru/record-rock"),
    ("Максимум", "maximum.hostingradio.ru/maximum"),
    ("Русское радио", "rusradio.hostingradio.ru/rusradio"),
    ("DFM", "dfm.hostingradio.ru/dfm"),
    ("Шансон", "chanson.hostingradio.ru/chanson"),
];

fn default_radio_stations() -> BTreeMap<String, String> {
    DEFAULT_RADIO
        .map(|(name, path)| {
            let url = format!("https://hls-01-{path}/112/playlist.m3u8");
            (name.to_owned(), url)
        })
        .into()
}

fn default_ha_cache() -> u64 {
    30
}

impl Config {
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let text = std::fs::read_to_string(path).map_err(|source| ConfigError::Read {
            path: path.display().to_string(),
            source,
        })?;
        let config: Config = serde_json::from_str(&text)?;
        config.validate()?;
        Ok(config)
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        let invalid = |msg: String| Err(ConfigError::Invalid(msg));
        if jiff::tz::TimeZone::get(&self.timezone).is_err() {
            return invalid(format!("unknown timezone {}", self.timezone));
        }
        for (name, p) in &self.providers {
            if !(p.base_url.starts_with("https://") || p.base_url.starts_with("http://")) {
                return invalid(format!("provider {name}: base_url must be http(s)"));
            }
        }
        let chains = [
            (
                "stt",
                self.stt.iter().map(|r| &r.provider).collect::<Vec<_>>(),
            ),
            ("llm", self.llm.iter().map(|r| &r.provider).collect()),
            ("tts", self.tts.iter().map(|r| &r.provider).collect()),
        ];
        for (stage, providers) in chains {
            if providers.is_empty() {
                return invalid(format!("{stage}: at least one route is required"));
            }
            if let Some(p) = providers.iter().find(|p| !self.providers.contains_key(**p)) {
                return invalid(format!("{stage}: unknown provider {p}"));
            }
        }
        if let Some(r) = self.tts.iter().find(|r| r.pcm_rate == 0) {
            return invalid(format!("tts {}: pcm_rate must be positive", r.name));
        }
        let mut names = std::collections::BTreeSet::new();
        if let Some(r) = self.tts.iter().find(|r| !names.insert(r.name.as_str())) {
            return invalid(format!("tts: duplicate voice name {}", r.name));
        }
        if self.ui.as_ref().is_some_and(|ui| ui.listen == self.listen) {
            return invalid("ui: listen must differ from the voice listen address".into());
        }
        if let Some(policy) = &self.voice_policy {
            policy.validate().map_err(ConfigError::Invalid)?;
            if let Some(v) = policy.voices().iter().find(|v| !names.contains(v.as_str())) {
                return invalid(format!("voice_policy: unknown voice {v}"));
            }
        }
        if let Some(skills) = &self.skills {
            skills.validate().map_err(ConfigError::Invalid)?;
        }
        Ok(())
    }

    /// Reads every provider's key file.
    pub fn load_keys(&self) -> Result<BTreeMap<String, Secret>, ConfigError> {
        self.providers
            .iter()
            .map(|(name, p)| {
                let key =
                    std::fs::read_to_string(&p.key_file).map_err(|source| ConfigError::Read {
                        path: p.key_file.clone(),
                        source,
                    })?;
                Ok((name.clone(), Secret(key.trim().to_owned())))
            })
            .collect()
    }
}

impl Skills {
    fn validate(&self) -> Result<(), String> {
        if let Some(name) = self
            .disabled
            .iter()
            .find(|n| !SKILL_NAMES.contains(&n.as_str()))
        {
            return Err(format!("skills.disabled: unknown skill {name}"));
        }
        if let Some(w) = &self.weather
            && !((-90.0..=90.0).contains(&w.latitude) && (-180.0..=180.0).contains(&w.longitude))
        {
            return Err(format!("skills.weather: bad coordinates for {}", w.name));
        }
        if let Some(news) = &self.news {
            if news.feeds.is_empty() {
                return Err("skills.news: at least one feed is required".into());
            }
            if let Some(f) = news
                .feeds
                .iter()
                .find(|f| !(f.starts_with("https://") || f.starts_with("http://")))
            {
                return Err(format!("skills.news: feed {f} must be http(s)"));
            }
        }
        if let Some(radio) = &self.radio {
            if radio.stations.is_empty() {
                return Err("skills.radio: at least one station is required".into());
            }
            if let Some(name) = radio
                .stations
                .iter()
                .find(|(_, u)| !(u.starts_with("https://") || u.starts_with("http://")))
                .map(|(name, _)| name)
            {
                return Err(format!("skills.radio: station {name} must be http(s)"));
            }
            if let Some(name) = radio
                .default
                .as_ref()
                .filter(|name| !radio.stations.contains_key(*name))
            {
                return Err(format!("skills.radio: default {name} is not a station"));
            }
        }
        if let Some(ha) = &self.home_assistant {
            if !(ha.base_url.starts_with("https://") || ha.base_url.starts_with("http://")) {
                return Err("skills.home_assistant: base_url must be http(s)".into());
            }
            if let Some(d) = ha
                .domains
                .iter()
                .find(|d| FORBIDDEN_HA_DOMAINS.contains(&d.as_str()))
            {
                return Err(format!(
                    "skills.home_assistant: domain {d} must not be callable"
                ));
            }
        }
        Ok(())
    }
}

/// An API key; its `Debug` output is redacted so it cannot leak into logs.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(<redacted>)")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"{
        "listen": "127.0.0.1:8443",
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
        serde_json::from_str(SAMPLE).unwrap()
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
        assert!(!c.providers["openrouter"].balance_check);
        let local = c.local_asr.as_ref().unwrap();
        assert_eq!(local.log, "/data/quasar/daemons_logs/maind.log");
        assert_eq!((local.min_score, local.wait_ms), (-0.8, 150));
        assert_eq!(local.command_min_score, -3.5);
        assert!(local.command_words.ends_with("command/words.txt"));
    }

    #[test]
    fn roundtrips_through_json() {
        let c = sample();
        let back: Config = serde_json::from_str(&serde_json::to_string(&c).unwrap()).unwrap();
        assert_eq!(back, c);
    }

    #[test]
    fn rejects_unknown_fields() {
        let text = SAMPLE.replace("\"listen\"", "\"lisen\"");
        assert!(serde_json::from_str::<Config>(&text).is_err());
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
    fn skills_get_defaults_and_refuse_admin_domains() {
        let mut c = sample();
        let skills = c.skills.as_mut().unwrap();
        assert_eq!(skills.timeout_ms, 3_000);
        let ha = skills.home_assistant.as_mut().unwrap();
        assert_eq!(ha.cache_s, 30);
        assert!(ha.domains.iter().any(|d| d == "light"));
        ha.domains.push("homeassistant".into());
        let err = c.validate().unwrap_err().to_string();
        assert!(err.contains("homeassistant"), "{err}");

        let mut c = sample();
        c.skills
            .as_mut()
            .unwrap()
            .weather
            .as_mut()
            .unwrap()
            .latitude = 91.0;
        assert!(c.validate().is_err());
    }

    #[test]
    fn skills_can_be_switched_off_by_name() {
        let c = sample();
        assert!(c.skills.as_ref().unwrap().disabled.is_empty());
        assert!(!serde_json::to_string(&c).unwrap().contains("disabled"));
        let text = SAMPLE.replace(
            "\"skills\": {",
            "\"skills\": {\"disabled\": [\"timers\", \"volume\"],",
        );
        let mut c: Config = serde_json::from_str(&text).unwrap();
        c.validate().unwrap();
        let skills = c.skills.as_mut().unwrap();
        assert!(skills.disabled.contains("volume"));
        skills.disabled.insert("alarm".into());
        assert!(c.validate().unwrap_err().to_string().contains("alarm"));
    }

    #[test]
    fn news_gets_default_feeds_and_refuses_bad_ones() {
        let mut c = sample();
        let news = c.skills.as_mut().unwrap().news.as_mut().unwrap();
        assert!(news.feeds.len() >= 2);
        news.feeds.push("file:///etc/passwd".into());
        assert!(c.validate().unwrap_err().to_string().contains("news"));
        c.skills
            .as_mut()
            .unwrap()
            .news
            .as_mut()
            .unwrap()
            .feeds
            .clear();
        assert!(c.validate().is_err());
    }

    #[test]
    fn radio_gets_default_hls_stations_and_refuses_bad_ones() {
        let mut c = sample();
        let radio = c.skills.as_mut().unwrap().radio.as_mut().unwrap();
        assert!(radio.stations.len() >= 3);
        assert!(radio.stations.values().all(|u| u.contains(".m3u8")));
        radio.default = Some("Европа Плюс".into());
        assert!(c.validate().unwrap_err().to_string().contains("Европа"));
        let radio = c.skills.as_mut().unwrap().radio.as_mut().unwrap();
        radio.default = Some("DFM".into());
        assert!(c.validate().is_ok());
        let radio = c.skills.as_mut().unwrap().radio.as_mut().unwrap();
        radio.stations.insert("x".into(), "rtsp://cam".into());
        assert!(c.validate().unwrap_err().to_string().contains("radio"));
        c.skills
            .as_mut()
            .unwrap()
            .radio
            .as_mut()
            .unwrap()
            .stations
            .clear();
        assert!(c.validate().is_err());
    }

    #[test]
    fn rejects_unknown_timezone() {
        let mut c = sample();
        c.timezone = "Mars/Olympus".into();
        assert!(c.validate().is_err());
    }

    #[test]
    fn rejects_ui_on_the_voice_port() {
        let mut c = sample();
        c.ui = Some(Ui {
            listen: c.listen.clone(),
            password_file: "pw".into(),
        });
        assert!(c.validate().unwrap_err().to_string().contains("ui:"));
    }

    #[test]
    fn secret_debug_is_redacted() {
        let s = Secret::new("sk-123");
        assert_eq!(format!("{s:?}"), "Secret(<redacted>)");
        assert_eq!(s.expose(), "sk-123");
    }
}
