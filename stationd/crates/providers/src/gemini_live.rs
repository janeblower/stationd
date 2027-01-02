//! A conversation with Gemini over the WebSocket of its Live API: sound goes
//! both ways at once.

use std::collections::VecDeque;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use reqwest::Url;
use reqwest::header::{AUTHORIZATION, HeaderName, HeaderValue};
use serde_json::{Map, Value, json};
use stationd_core::{MIC_RATE, Pcm, ProviderError};
use stationd_helpers::audio::{pcm_bytes, pcm_from_le_bytes};
use stationd_helpers::http;
use stationd_helpers::text::cut;
use stationd_helpers::web::HIDDEN;
use tokio::net::TcpStream;
use tokio::time::{Instant, timeout, timeout_at};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, WebSocketConfig};
use tokio_tungstenite::tungstenite::{Error as WsError, Message};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

use crate::Secret;
use crate::api::{ERROR_CHARS, MAX_AUDIO, MAX_JSON, bad, lost, reported_error, transport};

const HOST: &str = "generativelanguage.googleapis.com";
const PATH: &str = "/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent";
pub const DEFAULT_MODEL: &str = "gemini-live-1";
/// Of a sound that does not tell its own.
const RATE: u32 = 24_000;

/// Until the session is ready for sound.
const CONNECT_WITHIN: Duration = Duration::from_secs(10);
const SEND_WITHIN: Duration = Duration::from_secs(5);
const CLOSE_WITHIN: Duration = Duration::from_secs(1);
/// A server this long without a word is gone; [`LiveSink::ping`] has to be
/// called more often.
const LOST_AFTER: Duration = Duration::from_secs(15);

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveEndpoint {
    pub url: String,
    pub key: Option<Secret>,
    /// A gateway of somebody else takes the key as its own.
    pub bearer: bool,
}

#[derive(Debug, Clone)]
pub struct LiveSetup {
    pub model: String,
    pub prompt: String,
    pub voice: Option<String>,
    /// Google's own search.
    pub search: bool,
    /// OpenAI function definitions.
    pub tools: Vec<Value>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LiveCall {
    pub id: String,
    pub name: String,
    pub args: Value,
}

#[derive(Debug, Clone, PartialEq)]
pub enum LiveEvent {
    Audio(Pcm),
    /// The user began to speak, or is silent again. Older models do not tell.
    Speaks(bool),
    /// More of what the user said.
    Heard(String),
    /// More of what the model said.
    Said(String),
    /// The user spoke over the answer, and the rest of it will not come.
    Interrupted,
    TurnComplete,
    Calls(Vec<LiveCall>),
    /// The results of these calls are of no use any more.
    Cancelled(Vec<String>),
    /// The server is about to close.
    Leaving,
}

pub struct LiveSink {
    tx: SplitSink<Socket, Message>,
    key: Option<Secret>,
}

pub struct LiveStream {
    rx: SplitStream<Socket>,
    queued: VecDeque<LiveEvent>,
    heard_at: Instant,
    /// Bytes of sound in the answer so far.
    answer: usize,
    key: Option<Secret>,
}

/// Where the session is: at the address made for it, else at the provider's
/// own, else at Google.
pub(crate) fn address(own: Option<&str>, provider: Option<&str>) -> Result<String, ProviderError> {
    let typed = |url: Option<&str>| {
        url.map(str::trim)
            .filter(|u| !u.is_empty())
            .map(str::to_owned)
    };
    match typed(own).or_else(|| typed(provider)) {
        Some(url) => normalize_ws_url(&url),
        None => Ok(format!("wss://{HOST}{PATH}")),
    }
}

/// The WebSocket of what people type: an `http` address of a whole API gets
/// the path of its Live API.
pub fn normalize_ws_url(typed: &str) -> Result<String, ProviderError> {
    let whole = match typed.contains("://") {
        true => typed.to_owned(),
        false => format!("wss://{typed}"),
    };
    let unclear = || bad(format!("непонятный адрес: {typed}"));
    let mut url = Url::parse(&whole).map_err(|_| unclear())?;
    let (scheme, api) = match url.scheme() {
        "ws" => ("ws", false),
        "wss" => ("wss", false),
        "http" => ("ws", true),
        "https" => ("wss", true),
        _ => return Err(bad("адрес должен начинаться с wss:// или https://")),
    };
    if url.host_str().is_none() || url.set_scheme(scheme).is_err() {
        return Err(unclear());
    }
    let path = url.path().trim_end_matches('/');
    let base = ["/v1beta/openai", "/openai", "/v1"]
        .iter()
        .find_map(|end| path.strip_suffix(end))
        .or(path.is_empty().then_some(""));
    if api && let Some(base) = base {
        let path = format!("{base}{PATH}");
        url.set_path(&path);
    }
    Ok(url.into())
}

/// Opens a session and waits until it is ready.
pub async fn connect(
    endpoint: &LiveEndpoint,
    setup: &LiveSetup,
) -> Result<(LiveSink, LiveStream), ProviderError> {
    let opened = timeout(CONNECT_WITHIN, open(endpoint, setup)).await;
    opened
        .unwrap_or(Err(ProviderError::Timeout))
        .map_err(|err| hide(err, endpoint.key.as_ref()))
}

async fn open(
    endpoint: &LiveEndpoint,
    setup: &LiveSetup,
) -> Result<(LiveSink, LiveStream), ProviderError> {
    let url = Url::parse(&endpoint.url).map_err(bad)?;
    let (Some(host), Some(port)) = (url.host_str(), url.port_or_known_default()) else {
        return Err(bad("no host in the address"));
    };
    let tcp = http::dial(host, port).await?;
    let mut request = url.as_str().into_client_request().map_err(failed)?;
    if let Some(key) = &endpoint.key {
        let secret = |text: &str| {
            let mut value = HeaderValue::from_str(text).map_err(|_| bad("the key is garbled"))?;
            value.set_sensitive(true);
            Ok::<_, ProviderError>(value)
        };
        let headers = request.headers_mut();
        match endpoint.bearer {
            true => headers.insert(AUTHORIZATION, secret(&format!("Bearer {}", key.expose()))?),
            false => headers.insert(
                HeaderName::from_static("x-goog-api-key"),
                secret(key.expose())?,
            ),
        };
    }
    let config = WebSocketConfig::default()
        .max_message_size(Some(MAX_JSON))
        .max_frame_size(Some(MAX_JSON));
    let (mut socket, _) =
        tokio_tungstenite::client_async_tls_with_config(request, tcp, Some(config), None)
            .await
            .map_err(failed)?;
    let setup = Message::text(setup_message(setup).to_string());
    socket.send(setup).await.map_err(failed)?;

    let (tx, rx) = socket.split();
    let key = endpoint.key.clone();
    let sink = LiveSink {
        tx,
        key: key.clone(),
    };
    let mut stream = LiveStream {
        rx,
        queued: VecDeque::new(),
        heard_at: Instant::now(),
        answer: 0,
        key,
    };
    loop {
        match stream.frame().await? {
            Some(frame) if frame.get("setupComplete").is_some() => return Ok((sink, stream)),
            Some(_) => {}
            None => return Err(transport("the server closed the session")),
        }
    }
}

impl LiveSink {
    async fn send(&mut self, message: Message) -> Result<(), ProviderError> {
        let sent = timeout(SEND_WITHIN, self.tx.send(message)).await;
        let sent = sent.map_err(|_| ProviderError::Timeout)?;
        sent.map_err(|err| hide(failed(err), self.key.as_ref()))
    }

    /// `pcm` is 16 kHz mono.
    pub async fn sound(&mut self, pcm: &[i16]) -> Result<(), ProviderError> {
        let data = BASE64.encode(pcm_bytes(pcm).collect::<Vec<u8>>());
        let audio = json!({"mimeType": format!("audio/pcm;rate={MIC_RATE}"), "data": data});
        let message = json!({"realtimeInput": {"audio": audio}});
        self.send(Message::text(message.to_string())).await
    }

    /// Tells what came of the call `id`.
    pub async fn answer(
        &mut self,
        id: &str,
        name: &str,
        response: Value,
    ) -> Result<(), ProviderError> {
        let response = json!({"id": id, "name": name, "response": response});
        let message = json!({"toolResponse": {"functionResponses": [response]}});
        self.send(Message::text(message.to_string())).await
    }

    /// The server answers it, which tells a silent session from a lost one.
    pub async fn ping(&mut self) -> Result<(), ProviderError> {
        self.send(Message::Ping(Vec::new().into())).await
    }

    pub async fn close(mut self) {
        let _ = timeout(CLOSE_WITHIN, self.tx.close()).await;
    }
}

impl LiveStream {
    /// `None` when the server has closed the session. Nothing is lost when it
    /// is dropped before it is ready.
    pub async fn next(&mut self) -> Option<Result<LiveEvent, ProviderError>> {
        loop {
            if let Some(event) = self.queued.pop_front() {
                return Some(Ok(event));
            }
            match self.frame().await {
                Ok(Some(frame)) => read(&frame, &mut self.queued),
                Ok(None) => return None,
                Err(err) => return Some(Err(hide(err, self.key.as_ref()))),
            }
            if let Err(err) = self.measure() {
                return Some(Err(err));
            }
        }
    }

    /// An answer without an end would fill the memory.
    fn measure(&mut self) -> Result<(), ProviderError> {
        for event in &self.queued {
            match event {
                LiveEvent::Audio(pcm) => self.answer += 2 * pcm.samples.len(),
                LiveEvent::Interrupted | LiveEvent::TurnComplete => self.answer = 0,
                _ => {}
            }
        }
        match self.answer > MAX_AUDIO {
            true => Err(bad("the answer does not end")),
            false => Ok(()),
        }
    }

    async fn frame(&mut self) -> Result<Option<Value>, ProviderError> {
        loop {
            let message = timeout_at(self.heard_at + LOST_AFTER, self.rx.next()).await;
            let Some(message) = message.map_err(|_| ProviderError::Timeout)? else {
                return Ok(None);
            };
            self.heard_at = Instant::now();
            let json = match message.map_err(failed)? {
                Message::Text(text) => text.as_bytes().to_vec(),
                Message::Binary(json) => json.to_vec(),
                Message::Close(Some(frame)) => return closed(&frame),
                Message::Close(None) => return Ok(None),
                _ => continue,
            };
            let value = serde_json::from_slice(&json).map_err(bad)?;
            return match reported_error(&value) {
                Some(err) => Err(err),
                None => Ok(Some(value)),
            };
        }
    }
}

/// What a frame of the server tells, in the order it is to be heard.
fn read(frame: &Value, out: &mut VecDeque<LiveEvent>) {
    let text = |at: &str| {
        let text = frame.pointer(at).and_then(Value::as_str);
        text.filter(|t| !t.is_empty()).map(str::to_owned)
    };
    let flag = |at: &str| frame.pointer(at) == Some(&Value::Bool(true));
    match text("/voiceActivity/type").as_deref() {
        Some("ACTIVITY_START") => out.push_back(LiveEvent::Speaks(true)),
        Some("ACTIVITY_END") => out.push_back(LiveEvent::Speaks(false)),
        _ => {}
    }
    if flag("/serverContent/interrupted") {
        out.push_back(LiveEvent::Interrupted);
    }
    out.extend(text("/serverContent/inputTranscription/text").map(LiveEvent::Heard));
    let parts = frame.pointer("/serverContent/modelTurn/parts");
    let parts = parts.and_then(Value::as_array).into_iter().flatten();
    out.extend(parts.filter_map(sound).map(LiveEvent::Audio));
    out.extend(text("/serverContent/outputTranscription/text").map(LiveEvent::Said));
    if flag("/serverContent/turnComplete") {
        out.push_back(LiveEvent::TurnComplete);
    }
    if let Some(calls) = frame["toolCall"]["functionCalls"].as_array() {
        out.push_back(LiveEvent::Calls(calls.iter().filter_map(call).collect()));
    }
    if let Some(ids) = frame["toolCallCancellation"]["ids"].as_array() {
        let ids = ids.iter().filter_map(|id| Some(id.as_str()?.to_owned()));
        out.push_back(LiveEvent::Cancelled(ids.collect()));
    }
    if frame.get("goAway").is_some() {
        out.push_back(LiveEvent::Leaving);
    }
}

fn sound(part: &Value) -> Option<Pcm> {
    let inline = &part["inlineData"];
    let mime = inline["mimeType"].as_str().unwrap_or("audio/pcm");
    if !mime.starts_with("audio/pcm") {
        return None;
    }
    let samples = pcm_from_le_bytes(&BASE64.decode(inline["data"].as_str()?).ok()?);
    let rate = mime
        .split(';')
        .find_map(|part| part.trim().strip_prefix("rate=")?.parse().ok())
        .filter(|rate| (8_000..=96_000).contains(rate));
    (!samples.is_empty()).then(|| Pcm {
        rate: rate.unwrap_or(RATE),
        samples,
    })
}

fn call(call: &Value) -> Option<LiveCall> {
    let name = call["name"].as_str()?;
    Some(LiveCall {
        id: call["id"].as_str().unwrap_or(name).to_owned(),
        name: name.to_owned(),
        args: call.get("args").cloned().unwrap_or_else(|| json!({})),
    })
}

fn setup_message(setup: &LiveSetup) -> Value {
    let model = setup.model.trim();
    let model = match model.starts_with("models/") {
        true => model.to_owned(),
        false => format!("models/{model}"),
    };
    let mut generation = json!({"responseModalities": ["AUDIO"]});
    let voice = setup.voice.as_deref().map(str::trim);
    if let Some(voice) = voice.filter(|v| !v.is_empty()) {
        let voice = json!({"prebuiltVoiceConfig": {"voiceName": voice}});
        generation["speechConfig"] = json!({"voiceConfig": voice});
    }
    let mut tools = Vec::new();
    if setup.search {
        tools.push(json!({"googleSearch": {}}));
    }
    let functions: Vec<Value> = setup.tools.iter().map(declaration).collect();
    if !functions.is_empty() {
        tools.push(json!({"functionDeclarations": functions}));
    }
    json!({"setup": {
        "model": model,
        "generationConfig": generation,
        "systemInstruction": {"parts": [{"text": setup.prompt}]},
        "inputAudioTranscription": {},
        "outputAudioTranscription": {},
        "tools": tools,
    }})
}

fn declaration(tool: &Value) -> Value {
    let function = &tool["function"];
    json!({
        "name": function["name"],
        "description": function["description"].as_str().unwrap_or_default(),
        "parameters": schema(&function["parameters"]),
    })
}

/// What Gemini takes of a JSON Schema: a word it does not know, a list without
/// its items or a required field that is not there ends the session.
fn schema(given: &Value) -> Value {
    let mut out = Map::new();
    let mut put = |key: &str, value: Value| out.insert(key.to_owned(), value);
    let null = |kind: &&Value| **kind != "null";
    let kind = match &given["type"] {
        Value::Array(kinds) => kinds.iter().find(null),
        kind => Some(kind),
    };
    let kind = kind.and_then(Value::as_str).unwrap_or_default();
    if !kind.is_empty() {
        put("type", kind.to_uppercase().into());
    }
    if given["description"].is_string() {
        put("description", given["description"].clone());
    }
    if kind == "string" && given["enum"].is_array() {
        put("enum", strings(&given["enum"], |_| true));
    }
    if let Some(fields) = given["properties"].as_object() {
        let known = fields
            .iter()
            .map(|(name, field)| (name.clone(), schema(field)));
        put("properties", Value::Object(known.collect()));
        put(
            "required",
            strings(&given["required"], |name| fields.contains_key(name)),
        );
    }
    if kind == "array" {
        put("items", schema(&given["items"]));
    }
    if let Some(any) = given["anyOf"].as_array() {
        let any = any.iter().filter(|one| null(&&one["type"]));
        put("anyOf", any.map(schema).collect());
    }
    Value::Object(out)
}

fn strings(list: &Value, keep: impl Fn(&str) -> bool) -> Value {
    let list = list.as_array().into_iter().flatten();
    let list = list.filter(|one| one.as_str().is_some_and(&keep));
    list.cloned().collect()
}

/// The server tells in the reason of its close what is wrong with a setup.
fn closed(frame: &CloseFrame) -> Result<Option<Value>, ProviderError> {
    let code = u16::from(frame.code);
    if matches!(code, 1000 | 1001) {
        return Ok(None);
    }
    let body = frame.reason.to_string();
    let said = body.to_lowercase();
    Err(if said.contains("api key") {
        ProviderError::Status { status: 401, body }
    } else if said.contains("quota") {
        ProviderError::NoCredits
    } else {
        ProviderError::Status { status: code, body }
    })
}

fn failed(err: WsError) -> ProviderError {
    match err {
        WsError::Http(answer) => {
            let body = answer.body().as_deref().unwrap_or_default();
            http::Error::Status {
                code: answer.status().as_u16(),
                retry_after: None,
                body: cut(&String::from_utf8_lossy(body), ERROR_CHARS),
            }
            .into()
        }
        err => lost(err),
    }
}

/// A server may echo the key.
fn hide(err: ProviderError, key: Option<&Secret>) -> ProviderError {
    let clean = |text: String| match key {
        Some(key) => text.replace(key.expose(), HIDDEN),
        None => text,
    };
    match err {
        ProviderError::Status { status, body } => ProviderError::Status {
            status,
            body: clean(body),
        },
        ProviderError::Transport(why) => ProviderError::Transport(clean(why)),
        ProviderError::BadResponse(why) => ProviderError::BadResponse(clean(why)),
        err => err,
    }
}

#[cfg(test)]
mod tests;
