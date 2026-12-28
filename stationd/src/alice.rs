//! Yandex Alice through the real Uniproxy: recognition, text answers and
//! synthesis. With the native runtime on, every call goes through its session.
//! Otherwise each opens its own, with the credentials aliced sends us, on a
//! socket marked for the one firewall exception.

use std::net::{IpAddr, SocketAddr};
use std::sync::Mutex;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use prost::Message as _;
use serde_json::{Map, Value};
use tokio::net::TcpStream;
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::{HeaderMap, HeaderName, HeaderValue};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

use crate::config::AliceProvider;
use crate::journal::log;
use crate::proto::{
    AsrRecognize, ClientEvent, ClientMessage, Directive, EventHeader, RequestRef, ServerMessage,
    StreamControl, TtsGenerate, client_event::Event as C, client_message, server_event::Event as S,
    server_message, stream_control,
};
use crate::providers::ProviderError;
use crate::wire::{self, ClientFrame, PREFIX};
use crate::yandex::runtime;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const HELLO_TIMEOUT: Duration = Duration::from_secs(5);
/// Audio goes up in pieces about the size aliced sends.
const AUDIO_CHUNK: usize = 4_000;
const AUDIO_STREAM: u32 = 1;
/// aliced's own WebSocket client; Uniproxy sees the same as from aliced.
const USER_AGENT: &str = "WebSocket++/0.8.2";
pub const CHAIN: &str = "stationd_alice";
/// The tool through which models ask Alice.
pub const TOOL: &str = "ask_alice";
const TOOL_TIMEOUT: Duration = Duration::from_secs(8);
/// `TEvent.Type` of a typed phrase.
const TEXT_INPUT: u64 = 2;

/// aliced's `x-uprx-*` handshake headers and its SynchronizeState frame,
/// which hold its OAuth token: only in memory, never logged or saved.
#[derive(Clone, Default)]
struct Hello {
    headers: Vec<(String, String)>,
    frame: Option<Vec<u8>>,
}

static HELLO: Mutex<Option<Hello>> = Mutex::new(None);

fn hello_lock() -> std::sync::MutexGuard<'static, Option<Hello>> {
    HELLO.lock().unwrap_or_else(|e| e.into_inner())
}

/// Keeps aliced's `x-uprx-*` headers from its WebSocket handshake.
pub fn remember_headers(headers: &HeaderMap) {
    let kept = headers
        .iter()
        .filter(|(name, _)| name.as_str().starts_with("x-uprx-"))
        .filter_map(|(name, value)| Some((name.to_string(), value.to_str().ok()?.to_owned())))
        .collect();
    *hello_lock() = Some(Hello {
        headers: kept,
        frame: None,
    });
}

/// Keeps aliced's SynchronizeState frame; other frames are ignored.
pub fn observe(frame: &[u8]) {
    let Ok(ClientFrame::Proto(msg)) = wire::decode_client(frame) else {
        return;
    };
    if let Some(client_message::Message::Event(ClientEvent {
        event: Some(C::SynchronizeStateRequest(_)),
        ..
    })) = msg.message
    {
        hello_lock().get_or_insert_with(Hello::default).frame = Some(frame.to_vec());
    }
}

/// aliced's credentials, once it has connected and said hello.
fn hello() -> Result<Hello, ProviderError> {
    let missing = || ProviderError::Transport("aliced has not connected yet".into());
    let h = hello_lock().clone().ok_or_else(missing)?;
    if h.frame.is_none() {
        return Err(missing());
    }
    Ok(h)
}

#[cfg(test)]
pub(crate) fn set_hello(headers: Vec<(String, String)>, frame: Vec<u8>) {
    *hello_lock() = Some(Hello {
        headers,
        frame: Some(frame),
    });
}

type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// A TCP connection to `ip`, marked before it connects so the firewall
/// lets exactly this socket through.
async fn connect_marked(ip: IpAddr, port: u16, mark: u32) -> std::io::Result<TcpStream> {
    use socket2::{Domain, Protocol, Socket, Type};
    let addr = SocketAddr::new(ip, port);
    let socket = Socket::new(Domain::for_address(addr), Type::STREAM, Some(Protocol::TCP))?;
    // The config refuses 0; tests use it, as marking needs CAP_NET_ADMIN.
    #[cfg(target_os = "linux")]
    if mark != 0 {
        socket.set_mark(mark)?;
    }
    #[cfg(not(target_os = "linux"))]
    let _ = mark;
    socket.set_nonblocking(true)?;
    let socket = tokio::net::TcpSocket::from_std_stream(socket.into());
    tokio::time::timeout(CONNECT_TIMEOUT, socket.connect(addr))
        .await
        .map_err(|_| std::io::ErrorKind::TimedOut)?
}

/// A session with Uniproxy, past its handshake: one's own, or the native
/// runtime's, which others use at the same time.
enum Session {
    Own(Box<Ws>),
    Native(runtime::Link),
}

impl Session {
    async fn open(p: &AliceProvider, by: Instant) -> Result<Self, ProviderError> {
        match &p.native {
            Some(native) => native.link().await.map(Self::Native),
            None => tokio::time::timeout_at(by, open(p))
                .await
                .map_err(|_| ProviderError::Timeout)?
                .map(|ws| Self::Own(Box::new(ws))),
        }
    }

    fn new_stream(&self) -> u32 {
        match self {
            Self::Own(_) => AUDIO_STREAM,
            Self::Native(link) => link.new_stream(),
        }
    }

    async fn send(&mut self, frame: Vec<u8>) -> Result<(), ProviderError> {
        match self {
            Self::Own(ws) => send(ws, frame).await,
            Self::Native(link) => link.send(frame),
        }
    }

    async fn next(&mut self, by: Instant) -> Result<Incoming, ProviderError> {
        match self {
            Self::Own(ws) => next(ws, by).await,
            Self::Native(link) => link.next(by).await,
        }
    }

    async fn close(self) {
        if let Self::Own(ws) = self {
            let mut ws = *ws;
            let _ = ws.close(None).await;
        }
    }
}

/// One's own session, opened with aliced's credentials.
async fn open(p: &AliceProvider) -> Result<Ws, ProviderError> {
    let Hello { headers, frame } = hello()?;
    let frame = frame.unwrap_or_default();
    let url = reqwest::Url::parse(&p.url).map_err(|e| transport(format!("url: {e}")))?;
    let port = url.port_or_known_default().unwrap_or(443);
    let mut tcp = None;
    let mut failed = String::new();
    for ip in &p.addresses {
        let Ok(ip) = ip.parse::<IpAddr>() else {
            continue;
        };
        match connect_marked(ip, port, p.mark).await {
            Ok(stream) => {
                tcp = Some(stream);
                break;
            }
            Err(err) => failed = format!("{ip}: {err}"),
        }
    }
    let tcp = tcp.ok_or_else(|| transport(format!("no address answered ({failed})")))?;
    let mut request = p
        .url
        .as_str()
        .into_client_request()
        .map_err(|e| transport(e.to_string()))?;
    for (name, value) in &headers {
        if let (Ok(name), Ok(value)) = (
            HeaderName::try_from(name.as_str()),
            HeaderValue::from_str(value),
        ) {
            request.headers_mut().insert(name, value);
        }
    }
    request
        .headers_mut()
        .insert("user-agent", HeaderValue::from_static(USER_AGENT));
    let (mut ws, _) = tokio_tungstenite::client_async_tls_with_config(request, tcp, None, None)
        .await
        .map_err(|e| transport(format!("handshake: {e}")))?;
    send(&mut ws, frame).await?;
    let by = Instant::now() + HELLO_TIMEOUT;
    loop {
        if let Incoming::Event(_, S::SynchronizeStateResponse(_)) = next(&mut ws, by).await? {
            return Ok(ws);
        }
    }
}

pub(crate) fn transport(why: impl Into<String>) -> ProviderError {
    ProviderError::Transport(format!("alice: {}", why.into()))
}

async fn send(ws: &mut Ws, frame: Vec<u8>) -> Result<(), ProviderError> {
    ws.send(Message::binary(frame))
        .await
        .map_err(|e| transport(e.to_string()))
}

fn client_frame(message: client_message::Message) -> Vec<u8> {
    let msg = ClientMessage {
        message: Some(message),
    };
    let mut out = PREFIX.to_vec();
    msg.encode(&mut out)
        .expect("Vec<u8> grows on demand, encoding cannot run out of space");
    out
}

fn event_frame(message_id: &str, stream_id: Option<i64>, event: C) -> Vec<u8> {
    client_frame(client_message::Message::Event(ClientEvent {
        header: Some(EventHeader {
            message_id: message_id.to_owned(),
            stream_id,
            ..Default::default()
        }),
        event: Some(event),
    }))
}

fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

pub(crate) enum Incoming {
    Event(EventHeader, S),
    Audio(u32, Vec<u8>),
    Closed(i64),
    /// Anything else: pushes, pings and events this stationd does not read.
    Other,
}

async fn next(ws: &mut Ws, by: Instant) -> Result<Incoming, ProviderError> {
    let msg = tokio::time::timeout_at(by, ws.next())
        .await
        .map_err(|_| ProviderError::Timeout)?
        .ok_or_else(|| transport("closed by the server"))?
        .map_err(|e| transport(e.to_string()))?;
    let Message::Binary(data) = msg else {
        return Ok(Incoming::Other);
    };
    Ok(incoming(&data))
}

fn incoming(data: &[u8]) -> Incoming {
    let Some(body) = data.strip_prefix(PREFIX.as_slice()) else {
        return match data.split_first_chunk::<4>() {
            Some((head, audio)) => Incoming::Audio(u32::from_be_bytes(*head), audio.to_vec()),
            None => Incoming::Other,
        };
    };
    match ServerMessage::decode(body).ok().and_then(|m| m.message) {
        Some(server_message::Message::Event(ev)) => match (ev.header, ev.event) {
            (Some(header), Some(event)) => Incoming::Event(header, event),
            _ => Incoming::Other,
        },
        Some(server_message::Message::StreamControl(c)) => Incoming::Closed(c.stream_id),
        None => Incoming::Other,
    }
}

/// Whether Uniproxy takes the credentials now.
pub async fn probe(p: &AliceProvider, by: Instant) -> Result<String, ProviderError> {
    Session::open(p, by).await?.close().await;
    Ok("alice: hearing, text, voice".into())
}

/// The provider, or why it cannot be used.
pub fn enabled(p: &AliceProvider) -> Result<&AliceProvider, ProviderError> {
    if p.enabled {
        Ok(p)
    } else {
        Err(transport("the provider is off"))
    }
}

/// Recognizes one Ogg/Opus utterance, without Alice answering it.
pub async fn recognize(
    p: &AliceProvider,
    lang: Option<&str>,
    ogg: &[u8],
    by: Instant,
) -> Result<String, ProviderError> {
    let mut session = Session::open(p, by).await?;
    let stream = session.new_stream();
    let message_id = new_id();
    let asr = AsrRecognize {
        lang: lang.unwrap_or(&p.lang).to_owned(),
        topic: p.topic.clone(),
        format: "audio/opus".into(),
    };
    let asr = C::AsrRecognize(Box::new(asr));
    session
        .send(event_frame(&message_id, Some(stream.into()), asr))
        .await?;
    for chunk in ogg.chunks(AUDIO_CHUNK) {
        session.send(wire::audio_frame(stream, chunk)).await?;
    }
    let end = StreamControl {
        stream_id: stream.into(),
        message_id: new_id(),
        // A plain close, not SpotterEnd: only then does Uniproxy mark the end of the utterance.
        action: Some(stream_control::Action::Close(crate::proto::Close {
            reason: 0,
        })),
    };
    session
        .send(client_frame(client_message::Message::StreamControl(end)))
        .await?;
    loop {
        if let Incoming::Event(h, S::AsrResult(r)) = session.next(by).await?
            && h.ref_message_id == message_id
            && r.end_of_utt == Some(true)
        {
            session.close().await;
            return Ok(best_text(&r));
        }
    }
}

pub(crate) fn best_text(r: &crate::proto::AsrResult) -> String {
    let Some(best) = r.recognition.first() else {
        return String::new();
    };
    match best.normalized.as_deref().filter(|n| !n.is_empty()) {
        Some(text) => text.to_owned(),
        None => best
            .words
            .iter()
            .filter_map(|w| w.value.as_deref())
            .collect::<Vec<_>>()
            .join(" "),
    }
}

/// Synthesizes `text` in Alice's voices; Ogg/Opus as Uniproxy sends it.
pub async fn synthesize(
    p: &AliceProvider,
    text: &str,
    voice: &str,
    speed: f64,
    by: Instant,
) -> Result<Vec<u8>, ProviderError> {
    let mut session = Session::open(p, by).await?;
    let message_id = new_id();
    let tts = TtsGenerate {
        lang: p.lang.clone(),
        emotion: p.emotion.clone(),
        format: "audio/opus".into(),
        quality: "UltraHigh".into(),
        speed,
        text: text.to_owned(),
        voice: voice.to_owned(),
        volume: 1.0,
    };
    let tts = C::TtsGenerate(Box::new(tts));
    session.send(event_frame(&message_id, None, tts)).await?;
    let mut stream = None;
    let mut ogg = Vec::new();
    loop {
        match session.next(by).await? {
            Incoming::Event(h, S::TtsSpeak(_)) if h.ref_message_id == message_id => {
                stream = h.stream_id;
            }
            Incoming::Audio(id, data) if stream == Some(id.into()) => ogg.extend(data),
            Incoming::Closed(id) if stream == Some(id) => break,
            _ => {}
        }
    }
    session.close().await;
    if ogg.is_empty() {
        return Err(ProviderError::BadResponse("alice: no audio".into()));
    }
    Ok(ogg)
}

/// Alice's answer to a phrase: what she says and the directives she sends.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Answer {
    pub text: String,
    pub directives: Vec<Directive>,
}

/// Asks Alice `phrase` as if typed on the speaker; her directives come
/// back, none is executed here.
pub async fn ask(p: &AliceProvider, phrase: &str, by: Instant) -> Result<Answer, ProviderError> {
    let (mut session, message_id, request_id) = match &p.native {
        Some(native) => {
            let mut link = native.link().await?;
            let (message_id, request_id) = link.ask(phrase).await?;
            (Session::Native(link), message_id, request_id)
        }
        None => {
            let hello_frame = hello()?.frame.unwrap_or_default();
            let (message_id, request_id) = (new_id(), new_id());
            let frame = text_input(&hello_frame, &message_id, &request_id, phrase, p)
                .ok_or_else(|| transport("aliced's hello has no credentials"))?;
            let mut session = Session::open(p, by).await?;
            session.send(frame).await?;
            let go = C::ContinueRequest(RequestRef {
                request_message_id: message_id.clone(),
            });
            session.send(event_frame(&new_id(), None, go)).await?;
            (session, message_id, request_id)
        }
    };
    let mut answer = None;
    let mut deferred_by = by;
    loop {
        let got = match session.next(deferred_by).await {
            Err(ProviderError::Timeout) if answer.is_some() => break,
            got => got?,
        };
        match got {
            Incoming::Event(h, S::AliceResponse(r)) if h.ref_message_id == message_id => {
                let found = answer_of(&r);
                let speaks = r.voice_response.is_some_and(|v| v.has_voice_response);
                // An action done in silence: no text is on its way.
                let silent = p.native.is_some() && !found.directives.is_empty() && !speaks;
                if !found.text.is_empty() || silent {
                    answer = Some(found);
                    break;
                }
                answer = Some(found);
                deferred_by = by.min(Instant::now() + Duration::from_millis(p.deferred_ms));
            }
            Incoming::Event(_, S::DeferredAliceResponse(d))
                if answer.is_some() && d.request_id == request_id =>
            {
                if let (Some(a), Some(text)) = (answer.as_mut(), d.answer.map(|a| a.text)) {
                    a.text = text.trim().to_owned();
                }
                break;
            }
            _ => {}
        }
    }
    session.close().await;
    answer.ok_or_else(|| transport("no answer"))
}

pub(crate) fn answer_of(r: &crate::proto::AliceResponse) -> Answer {
    let response = r.response.clone().unwrap_or_default();
    let cards: Vec<String> = response
        .cards
        .iter()
        .filter_map(|c| c.text.clone())
        .collect();
    let text = if cards.is_empty() {
        r.voice_response
            .as_ref()
            .and_then(|v| v.output_speech.as_ref())
            .and_then(|o| o.text.clone())
            .unwrap_or_default()
    } else {
        cards.join(" ")
    };
    Answer {
        text: text.trim().to_owned(),
        directives: response.directives,
    }
}

fn struct_json(s: &prost_types::Struct) -> Value {
    Value::Object(
        s.fields
            .iter()
            .map(|(k, v)| (k.clone(), value_json(v)))
            .collect(),
    )
}

fn value_json(v: &prost_types::Value) -> Value {
    use prost_types::value::Kind;
    match &v.kind {
        Some(Kind::NumberValue(n)) => {
            serde_json::Number::from_f64(*n).map_or(Value::Null, Value::Number)
        }
        Some(Kind::StringValue(s)) => Value::String(s.clone()),
        Some(Kind::BoolValue(b)) => Value::Bool(*b),
        Some(Kind::StructValue(s)) => struct_json(s),
        Some(Kind::ListValue(l)) => Value::Array(l.values.iter().map(value_json).collect()),
        Some(Kind::NullValue(_)) | None => Value::Null,
    }
}

/// A protobuf field as it lies on the wire.
enum Raw<'a> {
    Varint,
    Bytes(&'a [u8]),
    Fixed,
}

fn varint(b: &[u8], i: &mut usize) -> Option<u64> {
    let mut n = 0u64;
    for shift in (0..64).step_by(7) {
        let c = *b.get(*i)?;
        *i += 1;
        n |= u64::from(c & 0x7F) << shift;
        if c < 0x80 {
            return Some(n);
        }
    }
    None
}

fn raw_fields(b: &[u8]) -> Option<Vec<(u64, Raw<'_>)>> {
    Some(raw_spans(b)?.into_iter().map(|(f, v, _)| (f, v)).collect())
}

/// The fields of `b`, each with the bytes it takes, key included.
fn raw_spans(b: &[u8]) -> Option<Vec<(u64, Raw<'_>, &[u8])>> {
    let mut i = 0;
    let mut out = Vec::new();
    while i < b.len() {
        let start = i;
        let key = varint(b, &mut i)?;
        let value = match key & 7 {
            0 => {
                varint(b, &mut i)?;
                Raw::Varint
            }
            1 | 5 => {
                i += if key & 7 == 1 { 8 } else { 4 };
                b.get(..i)?;
                Raw::Fixed
            }
            2 => {
                let n = usize::try_from(varint(b, &mut i)?).ok()?;
                let v = b.get(i..i.checked_add(n)?)?;
                i += n;
                Raw::Bytes(v)
            }
            _ => return None,
        };
        out.push((key >> 3, value, b.get(start..i)?));
    }
    Some(out)
}

fn put_varint(out: &mut Vec<u8>, mut n: u64) {
    loop {
        let c = (n & 0x7F) as u8;
        n >>= 7;
        if n == 0 {
            out.push(c);
            return;
        }
        out.push(c | 0x80);
    }
}

fn put_bytes(out: &mut Vec<u8>, field: u64, v: &[u8]) {
    put_varint(out, field << 3 | 2);
    put_varint(out, v.len() as u64);
    out.extend_from_slice(v);
}

fn put_uint(out: &mut Vec<u8>, field: u64, v: u64) {
    put_varint(out, field << 3);
    put_varint(out, v);
}

fn bytes_of<'a>(fields: &[(u64, Raw<'a>)], field: u64) -> Option<&'a [u8]> {
    fields.iter().find_map(|(f, v)| match v {
        Raw::Bytes(b) if *f == field => Some(*b),
        _ => None,
    })
}

/// A TextInput made of what aliced's SynchronizeState holds: its OAuth
/// token, application, supported features and experiments, as aliced
/// would send a typed phrase.
fn text_input(
    hello: &[u8],
    message_id: &str,
    request_id: &str,
    phrase: &str,
    p: &AliceProvider,
) -> Option<Vec<u8>> {
    let message = raw_fields(hello.strip_prefix(PREFIX.as_slice())?)?;
    let event = raw_fields(bytes_of(&message, 1)?)?;
    let sync = raw_fields(bytes_of(&event, 5)?)?;
    let mut options = Vec::new();
    put_bytes(&mut options, 1, bytes_of(&sync, 1)?);
    for (f, v) in &sync {
        if let (4, Raw::Bytes(feature)) = (f, v) {
            put_bytes(&mut options, 4, feature);
        }
    }
    let mut typed = Vec::new();
    put_uint(&mut typed, 1, TEXT_INPUT);
    put_bytes(&mut typed, 5, phrase.as_bytes());
    let mut request = Vec::new();
    put_bytes(&mut request, 1, &typed);
    if let Some(experiments) = bytes_of(&sync, 6) {
        put_bytes(&mut request, 3, experiments);
    }
    put_bytes(&mut request, 5, &options);
    let mut header = Vec::new();
    put_bytes(&mut header, 1, request_id.as_bytes());
    let mut alice = Vec::new();
    put_bytes(&mut alice, 1, &header);
    put_bytes(&mut alice, 2, &fresh_application(bytes_of(&sync, 3)?)?);
    put_bytes(&mut alice, 3, &request);
    put_bytes(&mut alice, 18, p.lang.as_bytes());
    put_bytes(&mut alice, 19, p.topic.as_bytes());
    let mut event_header = Vec::new();
    put_bytes(&mut event_header, 1, message_id.as_bytes());
    let mut client_event = Vec::new();
    put_bytes(&mut client_event, 1, &event_header);
    put_bytes(&mut client_event, 2, &alice);
    let mut out = PREFIX.to_vec();
    put_bytes(&mut out, 1, &client_event);
    Some(out)
}

/// How `ask_alice` is offered to a model.
pub fn definition() -> Value {
    serde_json::json!({"type": "function", "function": {
        "name": TOOL,
        "description": "Ask Yandex Alice and get her answer as text: facts, fresh news, \
                        weather, search on the web. Use it when the user asks to ask Alice.",
        "parameters": {"type": "object", "properties": {
            "question": {"type": "string", "description": "The question for Alice, in the user's language"}
        }, "required": ["question"]}
    }})
}

/// `ask_alice`: her text for a model to use; her directives never run.
pub async fn tool(p: Option<&AliceProvider>, args: &Value) -> anyhow::Result<Value> {
    let p = p.ok_or_else(|| anyhow::anyhow!("Alice is off"))?;
    let question = args["question"].as_str().unwrap_or_default().trim();
    if question.is_empty() {
        anyhow::bail!("say what to ask");
    }
    let answer = ask(p, question, Instant::now() + TOOL_TIMEOUT).await?;
    if answer.text.is_empty() {
        anyhow::bail!("Alice gave no answer");
    }
    Ok(serde_json::json!({ "answer": answer.text }))
}

/// aliced's application info with the time of now: aliced keeps one
/// connection for hours, and Alice tells the time by these fields.
fn fresh_application(app: &[u8]) -> Option<Vec<u8>> {
    let now = jiff::Timestamp::now();
    let mut out = Vec::new();
    for (field, _, span) in raw_spans(app)? {
        match field {
            8 => put_bytes(
                &mut out,
                8,
                now.strftime("%Y%m%dT%H%M%S").to_string().as_bytes(),
            ),
            10 => put_bytes(&mut out, 10, now.as_second().to_string().as_bytes()),
            _ => out.extend_from_slice(span),
        }
    }
    Some(out)
}

/// What to do with Alice's answer.
#[derive(Debug, PartialEq)]
pub enum Verdict {
    /// Say her text, after these steps.
    Say { steps: Vec<Step> },
    /// Give the phrase to the next model, for this reason.
    HandOver(String),
}

/// What an action of hers takes.
#[derive(Debug, PartialEq)]
pub enum Step {
    /// One of our tools, with its arguments.
    Tool(String, Value),
    /// The native runtime carries the directive out itself.
    Native(Directive),
}

/// Judges an answer by its directives and text before anything is done:
/// speech only is said, mapped actions run as our tools, the native runtime
/// does what it can, anything else is handed over.
pub fn judge(p: &AliceProvider, answer: &Answer) -> Verdict {
    let mut steps = Vec::new();
    for d in &answer.directives {
        if p.speech_directives.contains(&d.name) {
            continue;
        }
        let native = || p.native.as_ref().is_some_and(|n| n.can(d));
        steps.push(match p.directives.get(&d.name) {
            Some(t) => {
                let payload = d.payload.as_ref().map_or(Value::Null, struct_json);
                Step::Tool(t.tool.clone(), fill(&t.args, &payload))
            }
            None if native() => Step::Native(d.clone()),
            None => return Verdict::HandOver(format!("unmapped directive {}", d.name)),
        });
    }
    let acts = steps.iter().any(|s| matches!(s, Step::Native(_)));
    if answer.text.is_empty() && !acts {
        return Verdict::HandOver("no text".into());
    }
    let lower = answer.text.to_lowercase();
    if let Some(d) = p.declines.iter().find(|d| {
        regex::RegexBuilder::new(d)
            .case_insensitive(true)
            .build()
            .is_ok_and(|r| r.is_match(&lower))
    }) {
        return Verdict::HandOver(format!("declined ({d})"));
    }
    Verdict::Say { steps }
}

/// `args` with each whole `{/pointer}` string replaced by that value of
/// `payload`; a whole number stays an integer for integer parameters.
fn fill(args: &Map<String, Value>, payload: &Value) -> Value {
    let filled = args
        .iter()
        .map(|(k, v)| {
            let value = match v
                .as_str()
                .and_then(|s| s.strip_prefix('{')?.strip_suffix('}'))
                .filter(|p| p.starts_with('/'))
            {
                Some(pointer) => whole(payload.pointer(pointer).cloned().unwrap_or(Value::Null)),
                None => v.clone(),
            };
            (k.clone(), value)
        })
        .collect();
    Value::Object(filled)
}

fn whole(v: Value) -> Value {
    match v.as_f64() {
        Some(f) if f.fract() == 0.0 && f.abs() < 9e15 => Value::from(f as i64),
        _ => v,
    }
}

/// iptables arguments that remove the exception, then, for an enabled
/// provider, put it back: a chain jumped to first in OUTPUT accepting only
/// marked TCP to Uniproxy's addresses. Marked traffic to anything else
/// falls through to the usual rules, Yandex's block among them.
pub fn firewall(p: Option<&AliceProvider>, v6: bool) -> Vec<Vec<String>> {
    let a = |args: &[&str]| args.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
    let mut out = vec![
        a(&["-D", "OUTPUT", "-j", CHAIN]),
        a(&["-F", CHAIN]),
        a(&["-X", CHAIN]),
    ];
    let Some(p) = p else {
        return out;
    };
    let port = reqwest::Url::parse(&p.url)
        .ok()
        .and_then(|u| u.port_or_known_default())
        .unwrap_or(443)
        .to_string();
    let mark = format!("0x{:x}", p.mark);
    let addresses: Vec<&String> = p
        .addresses
        .iter()
        .filter(|ip| ip.parse::<IpAddr>().is_ok_and(|ip| ip.is_ipv6() == v6))
        .collect();
    if addresses.is_empty() {
        return out;
    }
    out.push(a(&["-N", CHAIN]));
    for ip in addresses {
        out.push(a(&[
            "-A", CHAIN, "-m", "mark", "--mark", &mark, "-p", "tcp", "-d", ip, "--dport", &port,
            "-j", "ACCEPT",
        ]));
    }
    out.push(a(&["-I", "OUTPUT", "1", "-j", CHAIN]));
    out
}

/// Puts the firewall in step with the provider: the exception only while
/// it is enabled. The first commands may fail when nothing is there yet.
pub fn apply_firewall(p: Option<&AliceProvider>) {
    if !cfg!(target_os = "linux") {
        return;
    }
    for (tool, v6) in [("iptables", false), ("ip6tables", true)] {
        let commands = firewall(p, v6);
        let removals = 3;
        for (i, args) in commands.iter().enumerate() {
            let ok = std::process::Command::new(tool)
                .args(args)
                .output()
                .is_ok_and(|o| o.status.success());
            if !ok && i >= removals {
                log(format_args!("alice: {tool} {} failed", args.join(" ")));
            }
        }
        if commands.len() > removals {
            log(format_args!(
                "alice: {tool} lets marked TCP reach {} address(es)",
                commands.len() - removals - 2
            ));
        }
    }
}

#[cfg(test)]
pub(crate) mod tests;
