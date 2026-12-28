//! Speech and model providers: an OpenAI-compatible API or a self-hosted
//! speech engine reached over its own protocol.

use std::collections::BTreeMap;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

use super::plugins::{Connection, HA, Plugin};
use crate::yandex::runtime::Native;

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

/// Yandex Alice through the real Uniproxy: recognition, text answers and
/// synthesis. With `yandex` running they go through its session, and `url`,
/// `addresses` and `mark` are not used. Otherwise the credentials are those
/// aliced sends, and only stationd's own socket, marked `mark`, may reach
/// `addresses`; the rest of the speaker stays cut off from Yandex.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AliceProvider {
    /// Off: no firewall exception, no connection; chains skip it.
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_alice_url")]
    pub url: String,
    /// Uniproxy's addresses, used instead of DNS: Yandex names stay blocked.
    #[serde(default = "default_alice_addresses")]
    pub addresses: Vec<String>,
    /// SO_MARK of stationd's socket, the one thing the firewall lets through.
    #[serde(default = "default_alice_mark")]
    pub mark: u32,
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
    /// The `yandex` session, set by [`super::Config::use_native`].
    #[serde(skip)]
    pub native: Option<Native>,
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

fn default_alice_url() -> String {
    "wss://uniproxy.alice.yandex.net/uni.ws".into()
}

fn default_alice_addresses() -> Vec<String> {
    vec!["213.180.193.76".into(), "213.180.204.80".into()]
}

fn default_alice_mark() -> u32 {
    0x1771
}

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

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioFormat {
    /// 16-bit PCM or 32-bit float WAV.
    #[default]
    Wav,
    /// Raw 16-bit mono PCM at the route's `pcm_rate`.
    Pcm,
    OggOpus,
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

    pub(super) fn validate(&self, plugins: &BTreeMap<String, Plugin>) -> Result<(), String> {
        match self {
            Self::Openai(p) if !is_web(&p.base_url) => Err("base_url must be http(s)".into()),
            Self::Openai(_) => Ok(()),
            Self::Wyoming(w) => match w.address.rsplit_once(':') {
                Some((host, port)) if !host.is_empty() && port.parse::<u16>().is_ok() => Ok(()),
                _ => Err("address must be host:port".into()),
            },
            Self::HomeAssistant(h) => match connection(plugins, &h.connection) {
                Some(Connection::HomeAssistant(_)) => Ok(()),
                _ => Err(format!("no home_assistant connection {}", h.connection)),
            },
            Self::Websocket(w) if w.sample_rate == 0 => Err("sample_rate must be positive".into()),
            Self::Websocket(w) if w.url.starts_with("ws://") || w.url.starts_with("wss://") => {
                Ok(())
            }
            Self::Websocket(_) => Err("url must be ws(s)://".into()),
            Self::Alice(a) => validate_alice(a),
            Self::Http(h) => {
                if !matches!(
                    connection(plugins, &h.connection),
                    Some(Connection::Http(_))
                ) {
                    return Err(format!("no http connection {}", h.connection));
                }
                let methods = [
                    h.stt.as_ref().map(|s| &s.method),
                    h.tts.as_ref().map(|t| &t.method),
                ];
                if let Some(m) = methods
                    .into_iter()
                    .flatten()
                    .find(|m| !super::HTTP_METHODS.contains(&m.as_str()))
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
    if !a.url.starts_with("wss://") {
        return Err("url must be wss://".into());
    }
    if a.addresses.is_empty() {
        return Err("give at least one address".into());
    }
    if let Some(bad) = a
        .addresses
        .iter()
        .find(|ip| ip.parse::<std::net::IpAddr>().is_err())
    {
        return Err(format!("{bad} is not an IP address"));
    }
    if a.mark == 0 {
        return Err("mark must not be 0".into());
    }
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

/// The connection `id`, in whichever package holds it.
pub fn connection<'a>(plugins: &'a BTreeMap<String, Plugin>, id: &str) -> Option<&'a Connection> {
    plugins.values().find_map(|p| p.connections.get(id))
}

fn is_web(url: &str) -> bool {
    url.starts_with("https://") || url.starts_with("http://")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn alice_takes_defaults_and_refuses_unsafe_settings() {
        let p: Provider = serde_json::from_value(json!({"kind": "alice"})).unwrap();
        assert_eq!(p.kind(), "alice");
        assert!(p.alice().is_none(), "off until enabled");
        assert!(p.validate(&BTreeMap::new()).is_ok());
        let on: Provider =
            serde_json::from_value(json!({"kind": "alice", "enabled": true})).unwrap();
        let a = on.alice().unwrap();
        assert_eq!(a.mark, 0x1771);
        assert_eq!(a.directives["set_timer"].tool, "set_timer");
        for bad in [
            json!({"kind": "alice", "url": "ws://x/uni.ws"}),
            json!({"kind": "alice", "addresses": ["uniproxy.alice.yandex.net"]}),
            json!({"kind": "alice", "declines": ["("]}),
            json!({"kind": "alice", "mark": 0}),
        ] {
            let p: Provider = serde_json::from_value(bad.clone()).unwrap();
            assert!(p.validate(&BTreeMap::new()).is_err(), "{bad}");
        }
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
        assert!(wy.validate(&BTreeMap::new()).is_ok());
        let bad = Provider::Wyoming(WyomingProvider {
            address: "h".into(),
        });
        assert!(bad.validate(&BTreeMap::new()).is_err());
    }
}
