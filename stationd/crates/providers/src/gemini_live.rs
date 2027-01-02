//! Bidirectional audio-to-audio session over the Gemini Live WebSocket API
//! (`BidiGenerateContent`), with support for custom endpoints / proxies.

use std::collections::VecDeque;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use reqwest::Url;
use serde_json::{Map, Value, json};
use stationd_core::{MIC_RATE, Pcm, ProviderError};
use stationd_helpers::audio::pcm_bytes;
use stationd_helpers::http::dial_tcp;
use stationd_helpers::web::HIDDEN;
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::{HeaderName, HeaderValue};
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::{Error as WsError, Message};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

use crate::Secret;
use crate::api::{bad, lost, reported_error, transport};

/// Official Google Gemini Live WebSocket endpoint (v1beta).
pub const DEFAULT_URL: &str = "wss://generativelanguage.googleapis.com/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent";
/// Default path appended when a custom HTTP(S) reverse-proxy base URL is given.
const DEFAULT_PATH: &str =
    "/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent";
/// Default native-audio Gemini Live model.
pub const DEFAULT_MODEL: &str = "gemini-live-1";
/// Default sample rate of PCM returned by Gemini Live.
pub const DEFAULT_OUTPUT_RATE: u32 = 24_000;

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const SETUP_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_FRAME: usize = 16 << 20;

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// How the API key is presented on the WebSocket handshake.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiveAuth {
    /// Google Gemini API style: `?key=<key>` query param + `x-goog-api-key` header.
    GoogleKey,
    /// Relay / OpenRouter / proxy style: `Authorization: Bearer <key>` + `x-goog-api-key`.
    Bearer,
    /// No key (e.g. a local unauthenticated proxy).
    None,
}

/// Where and how to open a Gemini Live WebSocket.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveEndpoint {
    pub url: String,
    pub key: Option<Secret>,
    pub auth: LiveAuth,
}

/// Initial session configuration sent in the `setup` frame.
#[derive(Debug, Clone)]
pub struct LiveSetup {
    pub model: String,
    pub system_instruction: String,
    pub voice: Option<String>,
    pub google_search: bool,
    /// OpenAI-style function tool definitions (converted to Gemini `functionDeclarations`).
    pub tools: Vec<Value>,
}

/// A tool call requested by Gemini during the live session.
#[derive(Debug, Clone, PartialEq)]
pub struct LiveFunctionCall {
    pub id: String,
    pub name: String,
    pub args: Value,
}

/// The result of executing a tool call, sent back in `toolResponse`.
#[derive(Debug, Clone, PartialEq)]
pub struct LiveToolResult {
    pub id: String,
    pub name: String,
    pub response: Value,
}

/// Events emitted by the Gemini Live server.
#[derive(Debug, Clone, PartialEq)]
pub enum LiveEvent {
    Audio(Pcm),
    InputTranscript(String),
    OutputTranscript(String),
    Interrupted,
    TurnComplete,
    ToolCall(Vec<LiveFunctionCall>),
    GoAway(Option<String>),
}

/// Write half of an active Gemini Live session.
pub struct LiveSink {
    tx: SplitSink<Socket, Message>,
    key: Option<Secret>,
}

/// Read half of an active Gemini Live session.
pub struct LiveStream {
    rx: SplitStream<Socket>,
    queued: VecDeque<LiveEvent>,
    key: Option<Secret>,
}

/// Resolves the WebSocket URL from an optional custom `live.url` and an
/// optional provider base URL.
pub fn resolve_url(
    custom_url: Option<&str>,
    provider_url: Option<&str>,
) -> Result<String, ProviderError> {
    let custom = custom_url.map(str::trim).filter(|u| !u.is_empty());
    if let Some(url) = custom {
        return normalize_ws_url(url);
    }
    let prov = provider_url.map(str::trim).filter(|u| !u.is_empty());
    if let Some(url) = prov {
        if let Ok(parsed) = Url::parse(url)
            && parsed.host_str() == Some("generativelanguage.googleapis.com")
            && matches!(
                parsed.path(),
                "" | "/" | "/v1beta/openai" | "/v1beta/openai/"
            )
        {
            return Ok(DEFAULT_URL.to_owned());
        }
        return normalize_ws_url(url);
    }
    Ok(DEFAULT_URL.to_owned())
}

/// Converts a `ws://`, `wss://`, `http://`, or `https://` endpoint to a
/// WebSocket URL, appending the default `BidiGenerateContent` path when only a
/// base origin or `/openai` path was provided.
pub fn normalize_ws_url(raw: &str) -> Result<String, ProviderError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(bad("пустой адрес Gemini Live"));
    }
    let with_scheme = if trimmed.contains("://") {
        trimmed.to_owned()
    } else {
        format!("wss://{trimmed}")
    };
    let mut parsed =
        Url::parse(&with_scheme).map_err(|_| bad(format!("непонятный адрес: {trimmed}")))?;
    let converted_from_http = match parsed.scheme() {
        "ws" | "wss" => false,
        "http" => {
            let _ = parsed.set_scheme("ws");
            true
        }
        "https" => {
            let _ = parsed.set_scheme("wss");
            true
        }
        other => {
            return Err(bad(format!(
                "неподдерживаемая схема адреса Gemini Live: {other}://"
            )));
        }
    };
    if parsed.host_str().is_none() {
        return Err(bad(format!("в адресе нет хоста: {trimmed}")));
    }
    if converted_from_http {
        let path = parsed.path().trim_end_matches('/');
        if path.is_empty() || path == "/v1" || path.ends_with("/openai") {
            let prefix = path
                .strip_suffix("/v1beta/openai")
                .or_else(|| path.strip_suffix("/openai"))
                .or_else(|| path.strip_suffix("/v1"))
                .unwrap_or(path);
            parsed.set_path(&format!("{prefix}{DEFAULT_PATH}"));
        }
    }
    Ok(parsed.into())
}

/// Connects to Gemini Live, sends `setup`, and waits for `setupComplete`.
pub async fn connect(
    endpoint: &LiveEndpoint,
    setup: &LiveSetup,
) -> Result<(LiveSink, LiveStream), ProviderError> {
    let mut url = Url::parse(&endpoint.url).map_err(|err| {
        bad(format!(
            "bad live url: {}",
            redact(&err.to_string(), &endpoint.key)
        ))
    })?;
    if endpoint.auth == LiveAuth::GoogleKey
        && let Some(key) = &endpoint.key
    {
        let has_auth_query = url
            .query_pairs()
            .any(|(k, _)| k == "key" || k == "access_token");
        if !has_auth_query {
            url.query_pairs_mut().append_pair("key", key.expose());
        }
    }
    let host = url
        .host_str()
        .ok_or_else(|| bad("live url has no host"))?
        .to_owned();
    let port = url
        .port_or_known_default()
        .ok_or_else(|| bad("live url has no port"))?;
    let tcp = dial_tcp(&host, port).await.map_err(ProviderError::from)?;

    let mut request = url
        .as_str()
        .into_client_request()
        .map_err(|err| bad(redact(&err.to_string(), &endpoint.key)))?;
    if let Some(key) = &endpoint.key {
        match endpoint.auth {
            LiveAuth::GoogleKey => {
                if let Ok(val) = HeaderValue::from_str(key.expose()) {
                    request
                        .headers_mut()
                        .insert(HeaderName::from_static("x-goog-api-key"), val);
                }
            }
            LiveAuth::Bearer => {
                if let Ok(val) = HeaderValue::from_str(&format!("Bearer {}", key.expose())) {
                    request
                        .headers_mut()
                        .insert(HeaderName::from_static("authorization"), val);
                }
                if let Ok(val) = HeaderValue::from_str(key.expose()) {
                    request
                        .headers_mut()
                        .insert(HeaderName::from_static("x-goog-api-key"), val);
                }
            }
            LiveAuth::None => {}
        }
    }

    let config = WebSocketConfig::default()
        .max_message_size(Some(MAX_FRAME))
        .max_frame_size(Some(MAX_FRAME));
    let connected = timeout(
        HANDSHAKE_TIMEOUT,
        tokio_tungstenite::client_async_tls_with_config(request, tcp, Some(config), None),
    )
    .await
    .map_err(|_| ProviderError::Timeout)?;
    let (mut socket, _) = connected.map_err(|err| map_ws_error(err, &endpoint.key))?;

    let setup_msg = build_setup_message(setup).to_string();
    socket
        .send(Message::text(setup_msg))
        .await
        .map_err(|err| map_ws_error(err, &endpoint.key))?;

    // Wait for `setupComplete`.
    let mut queued = VecDeque::new();
    let ready = timeout(SETUP_TIMEOUT, async {
        while let Some(frame) = socket.next().await {
            let msg = frame.map_err(|err| map_ws_error(err, &endpoint.key))?;
            match msg {
                Message::Text(text) => {
                    if handle_setup_frame(text.as_str(), &mut queued, &endpoint.key)? {
                        return Ok(());
                    }
                }
                Message::Binary(bytes) => {
                    let text = String::from_utf8_lossy(&bytes);
                    if handle_setup_frame(&text, &mut queued, &endpoint.key)? {
                        return Ok(());
                    }
                }
                Message::Close(frame) => {
                    return Err(close_error(frame.as_ref(), &endpoint.key));
                }
                Message::Ping(_) | Message::Pong(_) | Message::Frame(_) => {}
            }
        }
        Err(transport("соединение Gemini Live закрылось до готовности"))
    })
    .await
    .map_err(|_| ProviderError::Timeout)?;
    ready?;

    let (tx, rx) = socket.split();
    Ok((
        LiveSink {
            tx,
            key: endpoint.key.clone(),
        },
        LiveStream {
            rx,
            queued,
            key: endpoint.key.clone(),
        },
    ))
}

impl LiveSink {
    /// Streams a chunk of 16 kHz mono 16-bit PCM to Gemini Live.
    pub async fn send_audio(&mut self, pcm: &[i16]) -> Result<(), ProviderError> {
        if pcm.is_empty() {
            return Ok(());
        }
        let bytes: Vec<u8> = pcm_bytes(pcm).collect();
        let data = BASE64.encode(bytes);
        let msg = json!({
            "realtimeInput": {
                "audio": {
                    "mimeType": format!("audio/pcm;rate={MIC_RATE}"),
                    "data": data,
                }
            }
        });
        self.tx
            .send(Message::text(msg.to_string()))
            .await
            .map_err(|err| map_ws_error(err, &self.key))
    }

    /// Sends tool execution results back to Gemini Live.
    pub async fn send_tool_responses(
        &mut self,
        responses: &[LiveToolResult],
    ) -> Result<(), ProviderError> {
        if responses.is_empty() {
            return Ok(());
        }
        let items: Vec<Value> = responses
            .iter()
            .map(|r| {
                json!({
                    "id": r.id,
                    "name": r.name,
                    "response": r.response,
                })
            })
            .collect();
        let msg = json!({
            "toolResponse": {
                "functionResponses": items,
            }
        });
        self.tx
            .send(Message::text(msg.to_string()))
            .await
            .map_err(|err| map_ws_error(err, &self.key))
    }

    /// Sends a graceful WebSocket close frame.
    pub async fn close(&mut self) {
        let _ = self.tx.close().await;
    }
}

impl LiveStream {
    /// Reads the next event from the server; `None` when the connection closes
    /// cleanly.
    pub async fn next(&mut self) -> Option<Result<LiveEvent, ProviderError>> {
        loop {
            if let Some(event) = self.queued.pop_front() {
                return Some(Ok(event));
            }
            let frame = self.rx.next().await?;
            let msg = match frame {
                Ok(msg) => msg,
                Err(err) => return Some(Err(map_ws_error(err, &self.key))),
            };
            match msg {
                Message::Text(text) => {
                    if let Err(err) = parse_server_frame(text.as_str(), &mut self.queued) {
                        return Some(Err(err));
                    }
                }
                Message::Binary(bytes) => {
                    let text = String::from_utf8_lossy(&bytes);
                    if let Err(err) = parse_server_frame(&text, &mut self.queued) {
                        return Some(Err(err));
                    }
                }
                Message::Close(frame) => {
                    if let Some(cf) = frame
                        && u16::from(cf.code) != 1000
                        && u16::from(cf.code) != 1001
                    {
                        return Some(Err(close_error(Some(&cf), &self.key)));
                    }
                    return None;
                }
                Message::Ping(_) | Message::Pong(_) | Message::Frame(_) => {}
            }
        }
    }
}

fn handle_setup_frame(
    text: &str,
    queued: &mut VecDeque<LiveEvent>,
    key: &Option<Secret>,
) -> Result<bool, ProviderError> {
    let value: Value =
        serde_json::from_str(text).map_err(|err| bad(redact(&err.to_string(), key)))?;
    if let Some(err) = reported_error(&value) {
        return Err(err);
    }
    if value.get("setupComplete").is_some() {
        parse_server_value(&value, queued)?;
        return Ok(true);
    }
    parse_server_value(&value, queued)?;
    Ok(false)
}

fn parse_server_frame(text: &str, out: &mut VecDeque<LiveEvent>) -> Result<(), ProviderError> {
    let value: Value = serde_json::from_str(text).map_err(bad)?;
    parse_server_value(&value, out)
}

fn parse_server_value(value: &Value, out: &mut VecDeque<LiveEvent>) -> Result<(), ProviderError> {
    if let Some(err) = reported_error(value) {
        return Err(err);
    }
    if let Some(sc) = value.get("serverContent") {
        if sc["interrupted"].as_bool() == Some(true) {
            out.push_back(LiveEvent::Interrupted);
        }
        if let Some(text) = sc["inputTranscription"]["text"]
            .as_str()
            .filter(|s| !s.is_empty())
        {
            out.push_back(LiveEvent::InputTranscript(text.to_owned()));
        }
        if let Some(parts) = sc["modelTurn"]["parts"].as_array() {
            for part in parts {
                if let Some(inline) = part.get("inlineData")
                    && let Some(data) = inline["data"].as_str()
                {
                    let mime = inline["mimeType"].as_str().unwrap_or("audio/pcm");
                    if mime.starts_with("audio/pcm")
                        && let Ok(bytes) = BASE64.decode(data)
                    {
                        let samples = bytes_to_i16_le(&bytes);
                        if !samples.is_empty() {
                            out.push_back(LiveEvent::Audio(Pcm {
                                rate: parse_pcm_rate(mime),
                                samples,
                            }));
                        }
                    }
                }
            }
        }
        if let Some(text) = sc["outputTranscription"]["text"]
            .as_str()
            .filter(|s| !s.is_empty())
        {
            out.push_back(LiveEvent::OutputTranscript(text.to_owned()));
        }
        if sc["turnComplete"].as_bool() == Some(true) {
            out.push_back(LiveEvent::TurnComplete);
        }
    }
    if let Some(calls) = value["toolCall"]["functionCalls"].as_array() {
        let mut parsed = Vec::with_capacity(calls.len());
        for call in calls {
            if let Some(name) = call["name"].as_str() {
                let id = call["id"].as_str().unwrap_or(name).to_owned();
                let args = call.get("args").cloned().unwrap_or_else(|| json!({}));
                parsed.push(LiveFunctionCall {
                    id,
                    name: name.to_owned(),
                    args,
                });
            }
        }
        if !parsed.is_empty() {
            out.push_back(LiveEvent::ToolCall(parsed));
        }
    }
    if let Some(go_away) = value.get("goAway") {
        let left = go_away["timeLeft"].as_str().map(str::to_owned);
        out.push_back(LiveEvent::GoAway(left));
    }
    Ok(())
}

fn build_setup_message(setup: &LiveSetup) -> Value {
    let model = if setup.model.starts_with("models/") {
        setup.model.clone()
    } else {
        format!("models/{}", setup.model)
    };
    let mut gen_config = Map::new();
    gen_config.insert("responseModalities".into(), json!(["AUDIO"]));
    if let Some(voice) = setup
        .voice
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        gen_config.insert(
            "speechConfig".into(),
            json!({
                "voiceConfig": {
                    "prebuiltVoiceConfig": {
                        "voiceName": voice,
                    }
                }
            }),
        );
    }

    let mut body = Map::new();
    body.insert("model".into(), Value::String(model));
    body.insert("generationConfig".into(), Value::Object(gen_config));
    if !setup.system_instruction.trim().is_empty() {
        body.insert(
            "systemInstruction".into(),
            json!({
                "parts": [{"text": setup.system_instruction}]
            }),
        );
    }
    body.insert("inputAudioTranscription".into(), json!({}));
    body.insert("outputAudioTranscription".into(), json!({}));

    let mut tools = Vec::new();
    if setup.google_search {
        tools.push(json!({"googleSearch": {}}));
    }
    let decls: Vec<Value> = setup
        .tools
        .iter()
        .filter_map(openai_tool_to_gemini)
        .collect();
    if !decls.is_empty() {
        tools.push(json!({"functionDeclarations": decls}));
    }
    if !tools.is_empty() {
        body.insert("tools".into(), Value::Array(tools));
    }
    json!({ "setup": body })
}

/// Converts an OpenAI function tool definition into a Gemini `FunctionDeclaration`.
fn openai_tool_to_gemini(tool: &Value) -> Option<Value> {
    let func = tool.get("function").unwrap_or(tool);
    let name = func["name"].as_str()?;
    let mut decl = Map::new();
    decl.insert("name".into(), Value::String(name.to_owned()));
    if let Some(desc) = func["description"].as_str().filter(|d| !d.is_empty()) {
        decl.insert("description".into(), Value::String(desc.to_owned()));
    }
    if let Some(params) = func.get("parameters")
        && let Some(clean) = sanitize_schema(params)
    {
        // Gemini rejects an empty `properties` map on OBJECT schemas.
        let empty_obj = clean.get("type").and_then(Value::as_str) == Some("OBJECT")
            && clean
                .get("properties")
                .and_then(Value::as_object)
                .is_none_or(Map::is_empty);
        if !empty_obj {
            decl.insert("parameters".into(), clean);
        }
    }
    Some(Value::Object(decl))
}

/// Keeps only JSON Schema fields accepted by Gemini `v1beta` function schemas
/// and normalizes `type` to uppercase (`OBJECT`, `STRING`, `NUMBER`, ...).
fn sanitize_schema(schema: &Value) -> Option<Value> {
    let obj = schema.as_object()?;
    let mut out = Map::new();
    if let Some(ty) = obj.get("type").and_then(Value::as_str) {
        out.insert("type".into(), Value::String(ty.to_ascii_uppercase()));
    }
    if let Some(desc) = obj.get("description").and_then(Value::as_str) {
        out.insert("description".into(), Value::String(desc.to_owned()));
    }
    if let Some(en) = obj.get("enum").and_then(Value::as_array) {
        let strings: Vec<Value> = en
            .iter()
            .filter_map(|v| v.as_str().map(|s| Value::String(s.to_owned())))
            .collect();
        if !strings.is_empty() {
            out.insert("enum".into(), Value::Array(strings));
        }
    }
    if let Some(props) = obj.get("properties").and_then(Value::as_object) {
        let mut clean_props = Map::new();
        for (k, v) in props {
            if let Some(cleaned) = sanitize_schema(v) {
                clean_props.insert(k.clone(), cleaned);
            }
        }
        if !clean_props.is_empty() {
            out.insert("properties".into(), Value::Object(clean_props));
        }
    }
    if let Some(req) = obj.get("required").and_then(Value::as_array) {
        let names: Vec<Value> = req
            .iter()
            .filter_map(|v| v.as_str().map(|s| Value::String(s.to_owned())))
            .collect();
        if !names.is_empty() {
            out.insert("required".into(), Value::Array(names));
        }
    }
    if let Some(items) = obj.get("items").and_then(sanitize_schema) {
        out.insert("items".into(), items);
    }
    if out.is_empty() {
        return None;
    }
    Some(Value::Object(out))
}

fn parse_pcm_rate(mime: &str) -> u32 {
    for part in mime.split(';').skip(1) {
        let part = part.trim();
        if let Some(val) = part.strip_prefix("rate=")
            && let Ok(rate) = val.trim().parse::<u32>()
            && (8_000..=96_000).contains(&rate)
        {
            return rate;
        }
    }
    DEFAULT_OUTPUT_RATE
}

fn bytes_to_i16_le(bytes: &[u8]) -> Vec<i16> {
    bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&b| i16::from_le_bytes(b))
        .collect()
}

fn close_error(
    frame: Option<&tokio_tungstenite::tungstenite::protocol::CloseFrame>,
    key: &Option<Secret>,
) -> ProviderError {
    let Some(frame) = frame else {
        return transport("сервер Gemini Live закрыл соединение");
    };
    let code = u16::from(frame.code);
    let reason = redact(frame.reason.as_str(), key);
    let lower = reason.to_lowercase();
    if lower.contains("api key")
        || lower.contains("unauthenticated")
        || lower.contains("permission denied")
        || code == 1008 && lower.contains("auth")
    {
        return ProviderError::Status {
            status: 401,
            body: reason,
        };
    }
    if lower.contains("quota") || lower.contains("billing") {
        return ProviderError::NoCredits;
    }
    if lower.contains("rate limit") || lower.contains("resource exhausted") {
        return ProviderError::RateLimited { retry_after: None };
    }
    ProviderError::Status {
        status: code,
        body: if reason.is_empty() {
            format!("WebSocket close {code}")
        } else {
            reason
        },
    }
}

fn map_ws_error(err: WsError, key: &Option<Secret>) -> ProviderError {
    match err {
        WsError::Http(resp) => {
            let status = resp.status().as_u16();
            let body = resp
                .body()
                .as_ref()
                .map(|b| redact(&String::from_utf8_lossy(b), key))
                .unwrap_or_default();
            if matches!(status, 401 | 403) {
                return ProviderError::Status { status: 401, body };
            }
            if status == 429 {
                return ProviderError::RateLimited { retry_after: None };
            }
            ProviderError::Status { status, body }
        }
        other => {
            let err = lost(other);
            match err {
                ProviderError::Transport(why) => ProviderError::Transport(redact(&why, key)),
                other => other,
            }
        }
    }
}

fn redact(text: &str, key: &Option<Secret>) -> String {
    match key {
        Some(secret) if !secret.expose().is_empty() => text.replace(secret.expose(), HIDDEN),
        _ => text.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;
    use tokio_tungstenite::accept_hdr_async;
    use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};

    #[test]
    fn url_resolution_handles_default_and_custom_endpoints() {
        assert_eq!(resolve_url(None, None).unwrap(), DEFAULT_URL);
        assert_eq!(
            resolve_url(
                None,
                Some("https://generativelanguage.googleapis.com/v1beta/openai")
            )
            .unwrap(),
            DEFAULT_URL
        );
        assert_eq!(
            resolve_url(Some("wss://proxy.example.com/live"), None).unwrap(),
            "wss://proxy.example.com/live"
        );
        assert_eq!(
            resolve_url(Some("https://proxy.example.com"), None).unwrap(),
            format!("wss://proxy.example.com{DEFAULT_PATH}")
        );
        assert_eq!(
            resolve_url(Some("http://192.168.1.5:8080/v1beta/openai"), None).unwrap(),
            format!("ws://192.168.1.5:8080{DEFAULT_PATH}")
        );
        assert_eq!(
            resolve_url(Some("https://openrouter.ai/api/v1/live"), None).unwrap(),
            "wss://openrouter.ai/api/v1/live"
        );
        assert!(resolve_url(Some("ftp://bad"), None).is_err());
    }

    #[test]
    fn setup_message_and_schema_sanitization() {
        let setup = LiveSetup {
            model: "gemini-2.5-flash-native-audio-preview-12-2025".into(),
            system_instruction: "Отвечай коротко.".into(),
            voice: Some("Aoede".into()),
            google_search: true,
            tools: vec![
                json!({
                    "type": "function",
                    "function": {
                        "name": "set_timer",
                        "description": "Поставить таймер",
                        "parameters": {
                            "type": "object",
                            "additionalProperties": false,
                            "properties": {
                                "seconds": {"type": "integer", "description": "Секунды"}
                            },
                            "required": ["seconds"]
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "end_conversation",
                        "description": "Завершить диалог",
                        "parameters": {"type": "object", "properties": {}}
                    }
                }),
            ],
        };
        let msg = build_setup_message(&setup);
        assert_eq!(
            msg["setup"]["model"],
            "models/gemini-2.5-flash-native-audio-preview-12-2025"
        );
        assert_eq!(
            msg["setup"]["generationConfig"]["speechConfig"]["voiceConfig"]["prebuiltVoiceConfig"]
                ["voiceName"],
            "Aoede"
        );
        let tools = msg["setup"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 2);
        assert!(tools[0].get("googleSearch").is_some());
        let decls = tools[1]["functionDeclarations"].as_array().unwrap();
        assert_eq!(decls.len(), 2);
        assert_eq!(decls[0]["parameters"]["type"], "OBJECT");
        assert!(decls[0]["parameters"].get("additionalProperties").is_none());
        // Empty parameters object is omitted for Gemini compatibility.
        assert!(decls[1].get("parameters").is_none());
    }

    #[test]
    fn parse_pcm_rate_from_mime() {
        assert_eq!(parse_pcm_rate("audio/pcm;rate=24000"), 24_000);
        assert_eq!(parse_pcm_rate("audio/pcm; rate=16000"), 16_000);
        assert_eq!(parse_pcm_rate("audio/pcm"), DEFAULT_OUTPUT_RATE);
    }

    #[tokio::test]
    async fn full_duplex_session_with_audio_barge_in_and_tools() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut seen_uri = String::new();
            let mut seen_auth = String::new();
            let mut ws = accept_hdr_async(tcp, |req: &Request, resp: Response| {
                seen_uri = req.uri().to_string();
                if let Some(h) = req.headers().get("x-goog-api-key") {
                    seen_auth = h.to_str().unwrap_or_default().to_owned();
                }
                Ok(resp)
            })
            .await
            .unwrap();
            assert!(seen_uri.contains("key=secret-key"), "{seen_uri}");
            assert_eq!(seen_auth, "secret-key");

            // 1. Expect setup message.
            let setup = ws.next().await.unwrap().unwrap();
            let setup: Value = serde_json::from_str(setup.to_text().unwrap()).unwrap();
            assert_eq!(setup["setup"]["model"], "models/test-model");

            // 2. Reply setupComplete as Binary JSON (matching real Google API).
            ws.send(Message::binary(br#"{"setupComplete":{}}"#.to_vec()))
                .await
                .unwrap();

            // 3. Receive audio chunk from client.
            let audio_msg = ws.next().await.unwrap().unwrap();
            let audio: Value = serde_json::from_str(audio_msg.to_text().unwrap()).unwrap();
            assert_eq!(
                audio["realtimeInput"]["audio"]["mimeType"],
                "audio/pcm;rate=16000"
            );
            let decoded = BASE64
                .decode(audio["realtimeInput"]["audio"]["data"].as_str().unwrap())
                .unwrap();
            assert_eq!(bytes_to_i16_le(&decoded), [100, -200, 300]);

            // 4. Send input transcript, model audio, interrupted, then tool call.
            let reply_pcm = BASE64.encode(pcm_bytes(&[1000i16, -1000]).collect::<Vec<u8>>());
            let sc = json!({
                "serverContent": {
                    "inputTranscription": {"text": "Привет"},
                    "modelTurn": {
                        "parts": [{
                            "inlineData": {
                                "mimeType": "audio/pcm;rate=24000",
                                "data": reply_pcm
                            }
                        }]
                    },
                    "outputTranscription": {"text": "Привет! Чем помочь?"},
                    "turnComplete": true
                }
            });
            ws.send(Message::binary(sc.to_string().into_bytes()))
                .await
                .unwrap();

            ws.send(Message::text(
                json!({"serverContent": {"interrupted": true}}).to_string(),
            ))
            .await
            .unwrap();

            ws.send(Message::text(
                json!({
                    "toolCall": {
                        "functionCalls": [{
                            "id": "call-42",
                            "name": "set_volume",
                            "args": {"level": 5}
                        }]
                    }
                })
                .to_string(),
            ))
            .await
            .unwrap();

            // 5. Expect toolResponse from client.
            let resp_msg = ws.next().await.unwrap().unwrap();
            let resp: Value = serde_json::from_str(resp_msg.to_text().unwrap()).unwrap();
            assert_eq!(
                resp["toolResponse"]["functionResponses"][0]["id"],
                "call-42"
            );
            assert_eq!(
                resp["toolResponse"]["functionResponses"][0]["response"]["result"],
                "ok"
            );

            let _ = ws.close(None).await;
        });

        let endpoint = LiveEndpoint {
            url: format!("ws://{addr}/ws"),
            key: Some(Secret::new("secret-key")),
            auth: LiveAuth::GoogleKey,
        };
        let setup = LiveSetup {
            model: "test-model".into(),
            system_instruction: "Hi".into(),
            voice: None,
            google_search: false,
            tools: Vec::new(),
        };
        let (mut sink, mut stream) = connect(&endpoint, &setup).await.unwrap();
        sink.send_audio(&[100, -200, 300]).await.unwrap();

        assert_eq!(
            stream.next().await.unwrap().unwrap(),
            LiveEvent::InputTranscript("Привет".into())
        );
        assert_eq!(
            stream.next().await.unwrap().unwrap(),
            LiveEvent::Audio(Pcm {
                rate: 24_000,
                samples: vec![1000, -1000],
            })
        );
        assert_eq!(
            stream.next().await.unwrap().unwrap(),
            LiveEvent::OutputTranscript("Привет! Чем помочь?".into())
        );
        assert_eq!(
            stream.next().await.unwrap().unwrap(),
            LiveEvent::TurnComplete
        );
        assert_eq!(
            stream.next().await.unwrap().unwrap(),
            LiveEvent::Interrupted
        );
        assert_eq!(
            stream.next().await.unwrap().unwrap(),
            LiveEvent::ToolCall(vec![LiveFunctionCall {
                id: "call-42".into(),
                name: "set_volume".into(),
                args: json!({"level": 5}),
            }])
        );

        sink.send_tool_responses(&[LiveToolResult {
            id: "call-42".into(),
            name: "set_volume".into(),
            response: json!({"result": "ok"}),
        }])
        .await
        .unwrap();
        assert!(stream.next().await.is_none());
        server.await.unwrap();
    }
}
