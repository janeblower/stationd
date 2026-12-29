//! Speech and model providers: an OpenAI-compatible API or a self-hosted
//! speech engine reached over its own protocol.

use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

use stationd_helpers::legacy::convert::AudioFormat;
use stationd_helpers::legacy::web::{HTTP_METHODS, HttpConnection};

pub const HA: &str = "home_assistant";

/// The connections of the config that speech engines are reached through, by id.
pub trait Connections: Sync {
    fn home_assistant(&self, id: &str) -> Option<&HomeAssistantConnection>;
    fn http(&self, id: &str) -> Option<&HttpConnection>;
    /// Where the secret of connection `id` is kept.
    fn key_file(&self, id: &str) -> PathBuf;
}

/// A provider by `kind`; a provider without one is OpenAI-compatible, as
/// every provider was before kinds existed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(remote = "Self", tag = "kind", rename_all = "snake_case")]
pub enum Provider {
    Openai(OpenAiProvider),
    Wyoming(WyomingProvider),
    HomeAssistant(HaSpeech),
    Websocket(WebsocketProvider),
    Http(Box<HttpSpeech>),
    Alice(Box<AliceProvider>),
}

impl<'de> Deserialize<'de> for Provider {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let mut value = Value::deserialize(d)?;
        if let Some(map) = value.as_object_mut() {
            map.entry("kind").or_insert_with(|| "openai".into());
        }
        Provider::deserialize(value).map_err(serde::de::Error::custom)
    }
}

impl Serialize for Provider {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        Provider::serialize(self, s)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpenAiProvider {
    /// OpenAI-compatible API root, e.g. `https://openrouter.ai/api/v1`.
    pub base_url: String,
    pub key_file: String,
    /// The provider reports its balance at `GET {base_url}/credits` (OpenRouter).
    #[serde(default)]
    pub balance_check: bool,
    /// A HEAD every ~45 s keeps a connection open, so a question does not
    /// wait for a TLS handshake.
    #[serde(default = "yes", skip_serializing_if = "is_true")]
    pub keep_warm: bool,
    /// Where the router's decision requests go: a path on the host of
    /// `base_url` or a full URL; known for OpenRouter and CommandCode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decisions_path: Option<String>,
}

fn yes() -> bool {
    true
}

/// Yandex Alice as a provider: recognition, text answers and synthesis
/// through the session of `yandex`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AliceProvider {
    /// Off: chains skip it.
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_alice_lang")]
    pub lang: String,
    #[serde(default = "default_alice_topic")]
    pub topic: String,
    #[serde(default = "default_alice_emotion")]
    pub emotion: String,
    /// Directives that only accompany speech; any other one is an action.
    #[serde(default = "default_speech_directives")]
    pub speech_directives: Vec<String>,
    /// Answers matching one of these (case-insensitive) go to the next model.
    #[serde(default = "default_declines")]
    pub declines: Vec<String>,
    /// Her action directives run as our tools; an unmapped action goes to
    /// the next model, so nothing is claimed that did not happen.
    #[serde(default = "default_directive_tools")]
    pub directives: BTreeMap<String, DirectiveTool>,
    /// How long to wait for an answer she sends after the response.
    #[serde(default = "default_deferred_ms")]
    pub deferred_ms: u64,
}

/// A tool run for one of Alice's directives. A string argument that is a
/// whole `{/json/pointer}` takes that value from the directive's payload.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DirectiveTool {
    pub tool: String,
    #[serde(default)]
    pub args: serde_json::Map<String, Value>,
}

pub const ALICE_MODEL: &str = "alice";

fn default_alice_lang() -> String {
    "ru-RU".into()
}

fn default_alice_topic() -> String {
    "quasar-general".into()
}

fn default_alice_emotion() -> String {
    "neutral".into()
}

fn default_speech_directives() -> Vec<String> {
    vec![
        "tts_play_placeholder".into(),
        "draw_animation_directive".into(),
    ]
}

fn default_declines() -> Vec<String> {
    [
        "не умею",
        "не могу",
        "не знаю,? как",
        "у вас нет",
        "не нашла",
        "не получилось",
        "пока не",
    ]
    .map(String::from)
    .into()
}

fn default_directive_tools() -> BTreeMap<String, DirectiveTool> {
    let timer = DirectiveTool {
        tool: "set_timer".into(),
        args: [("seconds".to_owned(), Value::from("{/duration}"))]
            .into_iter()
            .collect(),
    };
    [("set_timer".to_owned(), timer)].into()
}

fn default_deferred_ms() -> u64 {
    3_000
}

impl AliceProvider {
    pub fn new() -> Self {
        serde_json::from_value(serde_json::json!({}))
            .expect("every field of AliceProvider has a default")
    }
}

impl Default for AliceProvider {
    fn default() -> Self {
        Self::new()
    }
}

fn is_true(v: &bool) -> bool {
    *v
}

/// A Wyoming server (Home Assistant, Rhasspy): faster-whisper, Piper and others.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WyomingProvider {
    /// `host:port`, e.g. `192.168.1.10:10300`.
    pub address: String,
}

/// Home Assistant's own STT and TTS, through one of its connections.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HaSpeech {
    #[serde(default = "default_ha_connection")]
    pub connection: String,
}

/// A streaming recognizer over WebSocket: Vosk or sherpa-onnx servers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WebsocketProvider {
    /// `ws://` or `wss://`.
    pub url: String,
    #[serde(default)]
    pub protocol: WsProtocol,
    #[serde(default = "default_ws_rate")]
    pub sample_rate: u32,
    /// A second server of the same recognizer for the wake word check:
    /// it never waits behind a phrase. `url` stands in when it fails.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check_url: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WsProtocol {
    /// vosk-server: a config message, 16-bit PCM, `{"eof": 1}`.
    #[default]
    Vosk,
    /// sherpa-onnx online server: float samples, then `Done`.
    Sherpa,
    /// sherpa-onnx offline server (GigaAM, Whisper): a rate and length
    /// header, float samples, one result.
    SherpaOffline,
}

/// Any HTTP speech API described by request templates, through an `http`
/// connection that holds its secret and allowed hosts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HttpSpeech {
    pub connection: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stt: Option<HttpStt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tts: Option<HttpTts>,
}

/// `{lang}` and `{model}` are filled in `url`, `headers` and `fields`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HttpStt {
    #[serde(default = "default_post")]
    pub method: String,
    /// A path under the connection's `base_url`, or a full URL on an allowed host.
    pub url: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub upload: Upload,
    /// The multipart field that carries the audio file.
    #[serde(default = "default_file_field")]
    pub file_field: String,
    /// Other multipart fields.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub fields: BTreeMap<String, String>,
    #[serde(default)]
    pub audio: SttAudio,
    /// JSON pointer to the text; empty takes the whole answer as text.
    #[serde(default = "default_transcript")]
    pub transcript: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Upload {
    #[default]
    Multipart,
    /// The audio file is the whole request body.
    Raw,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SttAudio {
    /// 16 kHz 16-bit mono.
    #[default]
    Wav,
    /// The utterance as the speaker recorded it.
    OggOpus,
}

/// `{text}`, `{voice}`, `{lang}` and `{model}` are filled in `url`,
/// `headers` and every string of `body`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HttpTts {
    #[serde(default = "default_post")]
    pub method: String,
    pub url: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    /// Sent as JSON; a string is sent as plain text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<Value>,
    #[serde(default)]
    pub response: TtsResponse,
    /// JSON pointer to the base64 audio or its URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pointer: Option<String>,
    #[serde(default)]
    pub format: AudioFormat,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_bytes: Option<u64>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TtsResponse {
    #[default]
    Audio,
    Base64,
    Url,
}

fn default_ha_connection() -> String {
    HA.into()
}

fn default_ws_rate() -> u32 {
    16_000
}

fn default_post() -> String {
    "POST".into()
}

fn default_file_field() -> String {
    "file".into()
}

fn default_transcript() -> String {
    "/text".into()
}

/// Which stages a provider can serve.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    Stt,
    Llm,
    Tts,
}

impl Provider {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Openai(_) => "openai",
            Self::Wyoming(_) => "wyoming",
            Self::HomeAssistant(_) => "home_assistant",
            Self::Websocket(_) => "websocket",
            Self::Http(_) => "http",
            Self::Alice(_) => "alice",
        }
    }

    pub fn serves(&self, stage: Stage) -> bool {
        match (self, stage) {
            (Self::Openai(_) | Self::Alice(_), _) => true,
            (_, Stage::Llm) => false,
            (Self::Wyoming(_) | Self::HomeAssistant(_), _) => true,
            (Self::Websocket(_), s) => s == Stage::Stt,
            (Self::Http(h), Stage::Stt) => h.stt.is_some(),
            (Self::Http(h), Stage::Tts) => h.tts.is_some(),
        }
    }

    pub fn openai(&self) -> Option<&OpenAiProvider> {
        match self {
            Self::Openai(p) => Some(p),
            _ => None,
        }
    }

    /// The Alice provider, while it is enabled.
    pub fn alice(&self) -> Option<&AliceProvider> {
        match self {
            Self::Alice(p) if p.enabled => Some(p),
            _ => None,
        }
    }

    pub fn validate(&self, connections: &dyn Connections) -> Result<(), String> {
        match self {
            Self::Openai(p) if !is_web(&p.base_url) => Err("base_url must be http(s)".into()),
            Self::Openai(_) => Ok(()),
            Self::Wyoming(w) => match w.address.rsplit_once(':') {
                Some((host, port)) if !host.is_empty() && port.parse::<u16>().is_ok() => Ok(()),
                _ => Err("address must be host:port".into()),
            },
            Self::HomeAssistant(h) => match connections.home_assistant(&h.connection) {
                Some(_) => Ok(()),
                None => Err(format!("no home_assistant connection {}", h.connection)),
            },
            Self::Websocket(w) if w.sample_rate == 0 => Err("sample_rate must be positive".into()),
            Self::Websocket(w) if w.url.starts_with("ws://") || w.url.starts_with("wss://") => {
                Ok(())
            }
            Self::Websocket(_) => Err("url must be ws(s)://".into()),
            Self::Alice(a) => validate_alice(a),
            Self::Http(h) => {
                if connections.http(&h.connection).is_none() {
                    return Err(format!("no http connection {}", h.connection));
                }
                let methods = [
                    h.stt.as_ref().map(|s| &s.method),
                    h.tts.as_ref().map(|t| &t.method),
                ];
                if let Some(m) = methods
                    .into_iter()
                    .flatten()
                    .find(|m| !HTTP_METHODS.contains(&m.as_str()))
                {
                    return Err(format!("method {m} is not allowed"));
                }
                let pointers = [
                    h.stt.as_ref().map(|s| s.transcript.as_str()),
                    h.tts.as_ref().and_then(|t| t.pointer.as_deref()),
                ];
                if let Some(p) = pointers
                    .into_iter()
                    .flatten()
                    .find(|p| !p.is_empty() && !p.starts_with('/'))
                {
                    return Err(format!("JSON pointer {p:?} must start with /"));
                }
                match &h.tts {
                    Some(t) if t.response != TtsResponse::Audio && t.pointer.is_none() => {
                        Err("tts: a base64 or url response needs a pointer".into())
                    }
                    None if h.stt.is_none() => Err("set stt, tts or both".into()),
                    _ => Ok(()),
                }
            }
        }
    }
}

fn validate_alice(a: &AliceProvider) -> Result<(), String> {
    if let Some(Err(err)) = a
        .declines
        .iter()
        .map(|d| regex::Regex::new(d))
        .find(Result::is_err)
    {
        return Err(format!("declines: {err}"));
    }
    match a.directives.iter().find(|(_, t)| t.tool.trim().is_empty()) {
        Some((name, _)) => Err(format!("directive {name} needs a tool")),
        None => Ok(()),
    }
}

fn is_web(url: &str) -> bool {
    url.starts_with("https://") || url.starts_with("http://")
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HomeAssistantConnection {
    pub base_url: String,
    /// Holds a long-lived access token; read on every use, so the connection
    /// comes up as soon as the file appears.
    pub token_file: String,
    /// How long the entity list is reused before it is fetched again.
    #[serde(default = "default_ha_cache")]
    pub cache_s: u64,
}

fn default_ha_cache() -> u64 {
    30
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SttRoute {
    pub provider: String,
    /// Ignored by kinds that have no models; for `home_assistant` it is the
    /// STT entity or provider.
    #[serde(default)]
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    #[serde(default = "default_stt_timeout")]
    pub timeout_ms: u64,
}

/// The API a chat model is asked over.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LlmApi {
    /// OpenAI's `/chat/completions`.
    #[default]
    Chat,
    /// OpenAI's `/responses`.
    Responses,
    /// Anthropic's `/messages`.
    Messages,
}

impl LlmApi {
    fn is_chat(&self) -> bool {
        *self == Self::Chat
    }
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
    #[serde(default, skip_serializing_if = "LlmApi::is_chat")]
    pub api: LlmApi,
    /// Extra request fields merged into the request body as is.
    #[serde(default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

impl LlmRoute {
    /// A plain route to the Alice provider `provider`.
    pub fn alice(provider: &str) -> Self {
        Self {
            provider: provider.to_owned(),
            model: ALICE_MODEL.into(),
            timeout_ms: default_llm_timeout(),
            max_tokens: None,
            temperature: None,
            api: LlmApi::default(),
            extra: serde_json::Map::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TtsRoute {
    /// Unique name the voice policy refers to.
    pub name: String,
    pub provider: String,
    /// For `home_assistant`, the TTS entity or engine.
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub voice: String,
    /// Asked of engines that pick a voice by language.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    /// Sample rate of raw 16-bit mono PCM without a stated rate; WAV and
    /// Wyoming audio carry their own.
    pub pcm_rate: u32,
    #[serde(default = "default_tts_timeout")]
    pub timeout_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    /// Put before each sentence, for voices that take a manner tag in the
    /// text, such as `[whispers]`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix: Option<String>,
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
    use crate::legacy::speech::Fixed;
    use serde_json::json;

    #[test]
    fn alice_takes_defaults_and_refuses_bad_settings() {
        let p: Provider = serde_json::from_value(json!({"kind": "alice"})).unwrap();
        assert_eq!(p.kind(), "alice");
        assert!(p.alice().is_none(), "off until enabled");
        assert!(p.validate(&Fixed::default()).is_ok());
        let on: Provider =
            serde_json::from_value(json!({"kind": "alice", "enabled": true})).unwrap();
        let a = on.alice().unwrap();
        assert_eq!(a.directives["set_timer"].tool, "set_timer");
        let bad = json!({"kind": "alice", "declines": ["("]});
        let p: Provider = serde_json::from_value(bad).unwrap();
        assert!(p.validate(&Fixed::default()).is_err());
    }

    #[test]
    fn a_provider_without_kind_is_openai() {
        let p: Provider =
            serde_json::from_value(json!({"base_url": "https://x/v1", "key_file": "k"})).unwrap();
        assert_eq!(p.kind(), "openai");
        assert_eq!(json!(p)["kind"], "openai");
        let back: Provider = serde_json::from_value(json!(p)).unwrap();
        assert_eq!(back, p);
    }

    #[test]
    fn kinds_parse_with_defaults_and_reject_unknown_fields() {
        let ws: Provider =
            serde_json::from_value(json!({"kind": "websocket", "url": "ws://h:2700"})).unwrap();
        let Provider::Websocket(w) = &ws else {
            panic!("{ws:?}")
        };
        assert_eq!((w.protocol, w.sample_rate), (WsProtocol::Vosk, 16_000));
        let ha: Provider = serde_json::from_value(json!({"kind": "home_assistant"})).unwrap();
        assert_eq!(
            ha,
            Provider::HomeAssistant(HaSpeech {
                connection: "home_assistant".into()
            })
        );
        let http: Provider = serde_json::from_value(json!({"kind": "http", "connection": "c",
            "stt": {"url": "/asr"}, "tts": {"url": "/tts?t={text}", "method": "GET"}}))
        .unwrap();
        let Provider::Http(h) = &http else {
            panic!("{http:?}")
        };
        let stt = h.stt.as_ref().unwrap();
        assert_eq!(
            (stt.method.as_str(), stt.transcript.as_str()),
            ("POST", "/text")
        );
        assert_eq!(h.tts.as_ref().unwrap().format, AudioFormat::Wav);
        assert!(
            serde_json::from_value::<Provider>(
                json!({"kind": "wyoming", "address": "h:1", "x": 1})
            )
            .is_err()
        );
        assert!(serde_json::from_value::<Provider>(json!({"kind": "smoke"})).is_err());
    }

    #[test]
    fn stages_follow_the_kind() {
        let ws = Provider::Websocket(WebsocketProvider {
            url: "ws://h".into(),
            protocol: WsProtocol::Vosk,
            sample_rate: 16_000,
            check_url: None,
        });
        assert!(ws.serves(Stage::Stt) && !ws.serves(Stage::Tts) && !ws.serves(Stage::Llm));
        let wy = Provider::Wyoming(WyomingProvider {
            address: "h:10200".into(),
        });
        assert!(wy.serves(Stage::Tts) && !wy.serves(Stage::Llm));
        assert!(wy.validate(&Fixed::default()).is_ok());
        let bad = Provider::Wyoming(WyomingProvider {
            address: "h".into(),
        });
        assert!(bad.validate(&Fixed::default()).is_err());
    }
}
