//! Calls to OpenAI-compatible speech-to-text, chat and text-to-speech APIs.

use std::time::Duration;

use reqwest::header::{CONTENT_TYPE, RETRY_AFTER};
use reqwest::multipart::{Form, Part};
use reqwest::{Client, RequestBuilder, Response, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::time::Instant;

use crate::audio::pcm_from_le_bytes;
use crate::config::{LlmApi, LlmRoute, Secret, SttRoute, TtsRoute};

mod messages;
mod responses;

/// Cloudflare in front of some providers rejects clients without a user agent.
pub(crate) const USER_AGENT: &str = concat!("stationd/", env!("CARGO_PKG_VERSION"));
const ERROR_BODY_CHARS: usize = 300;
/// CommandCode refuses chat requests without it: one value per conversation.
const SESSION_HEADER: &str = "CommandCode-Session-Id";
const BALANCE_TIMEOUT: Duration = Duration::from_secs(10);
/// Hard cap on a whole streamed answer; pauses are bounded by the route timeout.
const ANSWER_LIMIT_MS: u64 = 60_000;

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum ProviderError {
    #[error("rate limited")]
    RateLimited { retry_after: Option<Duration> },
    #[error("no credits left")]
    NoCredits,
    #[error("http {status}: {body}")]
    Status { status: u16, body: String },
    #[error("timed out")]
    Timeout,
    #[error("transport: {0}")]
    Transport(String),
    #[error("bad response: {0}")]
    BadResponse(String),
}

impl From<reqwest::Error> for ProviderError {
    fn from(err: reqwest::Error) -> Self {
        if err.is_timeout() {
            Self::Timeout
        } else {
            Self::Transport(err.without_url().to_string())
        }
    }
}

pub fn http_client() -> reqwest::Result<Client> {
    Client::builder().user_agent(USER_AGENT).build()
}

/// Where and with which key to call a provider.
#[derive(Debug, Clone, Copy)]
pub struct Endpoint<'a> {
    pub base_url: &'a str,
    pub key: &'a Secret,
}

impl Endpoint<'_> {
    fn post(&self, http: &Client, path: &str, timeout_ms: u64) -> RequestBuilder {
        let url = format!("{}/{path}", self.base_url.trim_end_matches('/'));
        http.post(url)
            .bearer_auth(self.key.expose())
            .timeout(Duration::from_millis(timeout_ms))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ChatMessage {
    pub role: Role,
    pub content: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<ToolCall>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    System,
    User,
    Assistant,
    Tool,
}

impl ChatMessage {
    pub fn new(role: Role, content: impl Into<String>) -> Self {
        Self {
            role,
            content: content.into(),
            tool_calls: Vec::new(),
            tool_call_id: None,
        }
    }

    /// The assistant's turn that asked for `calls` after saying `text`.
    pub fn calling(text: impl Into<String>, calls: Vec<ToolCall>) -> Self {
        Self {
            tool_calls: calls,
            ..Self::new(Role::Assistant, text)
        }
    }

    /// The result of the tool call `id`.
    pub fn tool_result(id: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            tool_call_id: Some(id.into()),
            ..Self::new(Role::Tool, content)
        }
    }
}

/// A function call the model asked for, in the OpenAI wire format.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCall {
    #[serde(default)]
    pub id: String,
    #[serde(rename = "type", default = "function_type")]
    pub kind: String,
    pub function: FunctionCall,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FunctionCall {
    #[serde(default)]
    pub name: String,
    /// JSON-encoded arguments, as the model wrote them.
    #[serde(default)]
    pub arguments: String,
}

fn function_type() -> String {
    "function".into()
}

/// A finished model turn: what it said and the tools it wants called.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Completion {
    pub text: String,
    pub tool_calls: Vec<ToolCall>,
    /// The token limit stopped the model mid-turn.
    pub cut: bool,
    /// Tokens the provider reports for this turn, when it does.
    pub usage: Option<Usage>,
}

/// Tokens a chat completion spent.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Usage {
    pub prompt: u64,
    pub completion: u64,
    /// Of `prompt`, read from the provider's prompt cache; `None` when the
    /// provider does not say.
    pub cached: Option<u64>,
}

impl std::ops::Add for Usage {
    type Output = Usage;
    fn add(self, other: Usage) -> Usage {
        Usage {
            prompt: self.prompt + other.prompt,
            completion: self.completion + other.completion,
            cached: match (self.cached, other.cached) {
                (None, None) => None,
                (a, b) => Some(a.unwrap_or(0) + b.unwrap_or(0)),
            },
        }
    }
}

fn usage_of(value: &Value) -> Option<Usage> {
    let usage = value.get("usage")?;
    let count = |k: &str| usage.get(k).and_then(Value::as_u64);
    Some(Usage {
        prompt: count("prompt_tokens")?,
        completion: count("completion_tokens").unwrap_or(0),
        // OpenAI and OpenRouter nest it; DeepSeek reports hits at the top.
        cached: usage
            .pointer("/prompt_tokens_details/cached_tokens")
            .and_then(Value::as_u64)
            .or_else(|| count("prompt_cache_hit_tokens")),
    })
}

/// Floor for `max_tokens` while tools are offered: parallel calls cost about
/// 50 tokens each, and a cut leaves the last one's JSON unfinished.
const TOOL_ROUND_MAX_TOKENS: u32 = 1_024;

/// Transcribes one Ogg/Opus utterance; `prompt` is what was probably said,
/// to bias the recognition.
/// What recognition heard, and the tokens it spent when the provider says.
#[derive(Debug, Clone, PartialEq)]
pub struct Transcript {
    pub text: String,
    pub usage: Option<Usage>,
    /// An offline recognizer's confidence: closer to zero is surer.
    pub score: Option<f64>,
}

impl From<String> for Transcript {
    fn from(text: String) -> Self {
        Transcript {
            text,
            usage: None,
            score: None,
        }
    }
}

/// Sent when there is no hint: `language` alone did not stop
/// gpt-4o-mini-transcribe from writing «выключи радио» in Polish.
const RUSSIAN_PROMPT: &str = "Команда умной колонке на русском языке.";

pub async fn transcribe(
    http: &Client,
    ep: Endpoint<'_>,
    route: &SttRoute,
    ogg: Vec<u8>,
    prompt: Option<&str>,
) -> Result<Transcript, ProviderError> {
    let file = Part::bytes(ogg)
        .file_name("utterance.ogg")
        .mime_str("audio/ogg")
        .map_err(|e| ProviderError::Transport(e.to_string()))?;
    let form = Form::new()
        .text("model", route.model.clone())
        .text("response_format", "json")
        .part("file", file);
    let form = match &route.language {
        Some(lang) => form.text("language", lang.clone()),
        None => form,
    };
    let form = form.text("prompt", prompt.unwrap_or(RUSSIAN_PROMPT).to_owned());
    let req = ep.post(http, "audio/transcriptions", route.timeout_ms);
    let body = json_body(send(req.multipart(form)).await?).await?;
    let text = body
        .get("text")
        .and_then(Value::as_str)
        .map(|t| t.trim().to_owned())
        .ok_or_else(|| ProviderError::BadResponse("no text in transcription".into()))?;
    // Given silence, the model may write out its prompt instead.
    if prompt.is_none() && words(&text) == words(RUSSIAN_PROMPT) {
        return Err(ProviderError::BadResponse(format!(
            "the prompt came back: {text}"
        )));
    }
    Ok(Transcript {
        text,
        usage: transcription_usage(&body),
        score: None,
    })
}

fn words(text: &str) -> String {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect::<Vec<_>>()
        .join(" ")
}

/// Token-billed models and `/responses` report `input_tokens`/`output_tokens`; Whisper reports
/// seconds, which are not tokens and are left out.
fn transcription_usage(body: &Value) -> Option<Usage> {
    let usage = body.get("usage")?;
    let count = |k: &str| usage.get(k).and_then(Value::as_u64);
    Some(Usage {
        prompt: count("input_tokens").or_else(|| count("prompt_tokens"))?,
        completion: count("output_tokens")
            .or_else(|| count("completion_tokens"))
            .unwrap_or(0),
        cached: usage
            .pointer("/input_tokens_details/cached_tokens")
            .and_then(Value::as_u64),
    })
}

/// Streams the assistant's reply to `messages`, handing each piece of text to
/// `on_text` as it arrives, and returns the whole reply.
///
/// `route.timeout_ms` bounds the wait for the first text and every pause
/// after it, not the whole answer.
pub async fn chat(
    http: &Client,
    ep: Endpoint<'_>,
    route: &LlmRoute,
    messages: &[ChatMessage],
    on_text: impl FnMut(&str),
) -> Result<String, ProviderError> {
    let session = uuid::Uuid::new_v4().to_string();
    chat_with_tools(http, ep, route, &session, messages, &[], on_text)
        .await
        .map(|c| c.text)
}

/// Like [`chat`] in the conversation `session`, offering the model `tools` (OpenAI function definitions);
/// the calls it asks for come back in the [`Completion`].
pub async fn chat_with_tools(
    http: &Client,
    ep: Endpoint<'_>,
    route: &LlmRoute,
    session: &str,
    messages: &[ChatMessage],
    tools: &[Value],
    mut on_text: impl FnMut(&str),
) -> Result<Completion, ProviderError> {
    let (path, limit_key, parse): (_, _, fn(&str) -> _) = match route.api {
        LlmApi::Chat => ("chat/completions", "max_tokens", stream_event),
        LlmApi::Responses => ("responses", "max_output_tokens", responses::stream_event),
        LlmApi::Messages => ("messages", "max_tokens", messages::stream_event),
    };
    let mut body = route.extra.clone();
    body.insert("model".into(), json!(route.model));
    body.insert("stream".into(), json!(true));
    match route.api {
        LlmApi::Chat => {
            body.insert("messages".into(), json!(messages));
            // Streams report usage only when asked, in a last chunk without choices.
            body.entry("stream_options")
                .or_insert_with(|| json!({"include_usage": true}));
        }
        LlmApi::Responses => {
            body.insert("input".into(), responses::input(messages));
        }
        LlmApi::Messages => {
            let (system, turns) = messages::conversation(messages);
            body.insert("system".into(), json!(system));
            body.insert("messages".into(), turns);
            // The only API that refuses a request without a limit.
            body.insert(limit_key.into(), json!(TOOL_ROUND_MAX_TOKENS));
        }
    }
    if !tools.is_empty() {
        let tools = match route.api {
            LlmApi::Chat => json!(tools),
            LlmApi::Responses => responses::tools(tools),
            LlmApi::Messages => messages::tools(tools),
        };
        body.insert("tools".into(), tools);
    }
    if let Some(n) = route.max_tokens {
        let n = if tools.is_empty() {
            n
        } else {
            n.max(TOOL_ROUND_MAX_TOKENS)
        };
        body.insert(limit_key.into(), json!(n));
    }
    if let Some(t) = route.temperature {
        body.insert("temperature".into(), json!(t));
    }
    let pause = Duration::from_millis(route.timeout_ms);
    let first_text_by = Instant::now() + pause;
    let req = ep
        .post(http, path, ANSWER_LIMIT_MS)
        .header(SESSION_HEADER, session);
    let mut resp = timeout_at(first_text_by, send(req.json(&body))).await??;
    if !is_event_stream(&resp) {
        let reply = json_body(resp).await?;
        let cut = is_cut(reply.pointer("/choices/0"));
        let message = reply.pointer("/choices/0/message");
        let text = message
            .and_then(|m| m.get("content"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        let calls = message
            .and_then(|m| m.get("tool_calls"))
            .and_then(|c| serde_json::from_value(c.clone()).ok())
            .unwrap_or_default();
        on_text(text);
        return finished(text.to_owned(), calls, cut, usage_of(&reply));
    }
    let mut text = String::new();
    let mut calls = Vec::new();
    let mut cut = false;
    let mut usage = None;
    let mut unread = Vec::new();
    loop {
        let until = if text.is_empty() && calls.is_empty() {
            first_text_by
        } else {
            Instant::now() + pause
        };
        let Some(chunk) = timeout_at(until, resp.chunk()).await?? else {
            break;
        };
        unread.extend_from_slice(&chunk);
        while let Some(newline) = unread.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = unread.drain(..=newline).collect();
            match parse(&String::from_utf8_lossy(&line))? {
                StreamEvent::Usage(u) => usage = Some(u),
                StreamEvent::Choice(choice, u) => {
                    usage = u.or(usage);
                    cut |= is_cut(Some(&choice));
                    let Some(delta) = choice.get("delta") else {
                        continue;
                    };
                    if let Some(piece) = delta
                        .get("content")
                        .and_then(Value::as_str)
                        .filter(|p| !p.is_empty())
                    {
                        text.push_str(piece);
                        on_text(piece);
                    }
                    if let Some(fragments) = delta.get("tool_calls").and_then(Value::as_array) {
                        for fragment in fragments {
                            merge_tool_call(&mut calls, fragment);
                        }
                    }
                }
                StreamEvent::Done => return finished(text, calls, cut, usage),
                StreamEvent::End { cut, usage } => return finished(text, calls, cut, usage),
                StreamEvent::Other => {}
            }
        }
    }
    finished(text, calls, cut, usage)
}

fn is_cut(choice: Option<&Value>) -> bool {
    choice
        .and_then(|c| c.get("finish_reason"))
        .and_then(Value::as_str)
        == Some("length")
}

/// Most calls a single answer may ask for, so a broken index cannot make us
/// allocate a huge list.
const MAX_TOOL_CALLS: usize = 16;

/// Folds one streamed `delta.tool_calls` fragment into `calls`: the first
/// fragment of a call brings its id and name, later ones more arguments.
fn merge_tool_call(calls: &mut Vec<ToolCall>, fragment: &Value) {
    let id = fragment
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let index = match fragment.get("index").and_then(Value::as_u64) {
        Some(i) => usize::try_from(i).unwrap_or(usize::MAX),
        // Some providers omit the index; a new id then starts a new call.
        None => calls
            .iter()
            .position(|c| c.id == id)
            .or_else(|| (id.is_empty() && !calls.is_empty()).then(|| calls.len() - 1))
            .unwrap_or(calls.len()),
    };
    if index >= MAX_TOOL_CALLS {
        return;
    }
    if index >= calls.len() {
        calls.resize_with(index + 1, || ToolCall {
            kind: function_type(),
            ..ToolCall::default()
        });
    }
    let call = &mut calls[index];
    if !id.is_empty() {
        call.id = id.to_owned();
    }
    let part = |key: &str| {
        fragment
            .pointer(&format!("/function/{key}"))
            .and_then(Value::as_str)
            .unwrap_or_default()
    };
    let name = part("name");
    // Some providers repeat the whole name in every fragment.
    if call.function.name != name {
        call.function.name.push_str(name);
    }
    call.function.arguments.push_str(part("arguments"));
}

enum StreamEvent {
    Choice(Value, Option<Usage>),
    Usage(Usage),
    Done,
    End { cut: bool, usage: Option<Usage> },
    Other,
}

/// Parses one line of a server-sent event stream of chat completion chunks.
fn stream_event(line: &str) -> Result<StreamEvent, ProviderError> {
    let Some(data) = line.trim().strip_prefix("data:").map(str::trim) else {
        return Ok(StreamEvent::Other);
    };
    if data == "[DONE]" {
        return Ok(StreamEvent::Done);
    }
    let mut chunk: Value = serde_json::from_str(data)
        .map_err(|e| ProviderError::BadResponse(format!("stream chunk: {e}")))?;
    if let Some(err) = reported_error(&chunk) {
        return Err(err);
    }
    let usage = usage_of(&chunk);
    Ok(match (chunk.pointer_mut("/choices/0"), usage) {
        (Some(c), u) => StreamEvent::Choice(c.take(), u),
        (None, Some(u)) => StreamEvent::Usage(u),
        (None, None) => StreamEvent::Other,
    })
}

fn finished(
    text: String,
    mut tool_calls: Vec<ToolCall>,
    cut: bool,
    usage: Option<Usage>,
) -> Result<Completion, ProviderError> {
    // Half-written arguments come from a token cut, and some providers also
    // leave an unfinished call behind before repeating it in full.
    tool_calls.retain(|c| {
        let args = c.function.arguments.trim();
        !c.function.name.is_empty()
            && (args.is_empty() || serde_json::from_str::<Value>(args).is_ok())
    });
    let text = text.trim();
    if text.is_empty() && tool_calls.is_empty() {
        let why = if cut {
            "cut off by max_tokens"
        } else {
            "empty completion"
        };
        return Err(ProviderError::BadResponse(why.into()));
    }
    Ok(Completion {
        text: text.to_owned(),
        tool_calls,
        cut,
        usage,
    })
}

fn is_event_stream(resp: &Response) -> bool {
    resp.headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("text/event-stream"))
}

async fn timeout_at<T>(
    deadline: Instant,
    work: impl Future<Output = T>,
) -> Result<T, ProviderError> {
    tokio::time::timeout_at(deadline, work)
        .await
        .map_err(|_| ProviderError::Timeout)
}

/// 16-bit mono PCM produced by a speech model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Speech {
    pub pcm: Vec<i16>,
    pub rate: u32,
}

/// Synthesizes `text`. The sample rate comes from the response's content type
/// when the provider states it, otherwise from `route.pcm_rate`.
pub async fn speak(
    http: &Client,
    ep: Endpoint<'_>,
    route: &TtsRoute,
    text: &str,
) -> Result<Speech, ProviderError> {
    let mut pcm = Vec::new();
    let rate = speak_stream(http, ep, route, text, |piece, _| {
        pcm.extend_from_slice(piece)
    })
    .await?;
    Ok(Speech { pcm, rate })
}

/// Synthesizes `text`, handing the PCM to `on_pcm` as it arrives together
/// with its sample rate, which it also returns.
///
/// `route.timeout_ms` bounds the wait for the first audio and every pause
/// after it, not the whole speech.
pub async fn speak_stream(
    http: &Client,
    ep: Endpoint<'_>,
    route: &TtsRoute,
    text: &str,
    mut on_pcm: impl FnMut(&[i16], u32),
) -> Result<u32, ProviderError> {
    let mut body = json!({
        "model": route.model,
        "input": text,
        "voice": route.voice,
        "response_format": "pcm",
    });
    if let Some(speed) = route.speed {
        body["speed"] = json!(speed);
    }
    if let Some(instructions) = &route.instructions {
        body["instructions"] = json!(instructions);
    }
    let pause = Duration::from_millis(route.timeout_ms);
    let first_audio_by = Instant::now() + pause;
    let req = ep.post(http, "audio/speech", ANSWER_LIMIT_MS);
    let mut resp = timeout_at(first_audio_by, send(req.json(&body))).await??;
    let rate = content_type_rate(&resp).unwrap_or(route.pcm_rate);
    let mut odd_byte: Option<u8> = None;
    let mut samples = 0usize;
    loop {
        let until = if samples == 0 {
            first_audio_by
        } else {
            Instant::now() + pause
        };
        let Some(chunk) = timeout_at(until, resp.chunk()).await?? else {
            break;
        };
        let mut bytes: Vec<u8> = odd_byte.take().into_iter().collect();
        bytes.extend_from_slice(&chunk);
        if bytes.len() % 2 == 1 {
            odd_byte = bytes.pop();
        }
        let pcm = pcm_from_le_bytes(&bytes);
        if !pcm.is_empty() {
            samples += pcm.len();
            on_pcm(&pcm, rate);
        }
    }
    if samples == 0 {
        return Err(ProviderError::BadResponse("empty audio".into()));
    }
    Ok(rate)
}

fn content_type_rate(resp: &Response) -> Option<u32> {
    let value = resp.headers().get(CONTENT_TYPE)?.to_str().ok()?;
    value
        .split(';')
        .filter_map(|param| param.trim().strip_prefix("rate="))
        .find_map(|rate| rate.parse().ok())
        .filter(|rate| *rate > 0)
}

/// Remaining balance in the provider's currency, as reported by OpenRouter's
/// `GET /credits`.
pub async fn balance(http: &Client, ep: Endpoint<'_>) -> Result<f64, ProviderError> {
    let url = format!("{}/credits", ep.base_url.trim_end_matches('/'));
    let req = http
        .get(url)
        .bearer_auth(ep.key.expose())
        .timeout(BALANCE_TIMEOUT);
    let body = json_body(send(req).await?).await?;
    let field = |name: &str| {
        body.pointer(&format!("/data/{name}"))
            .and_then(Value::as_f64)
    };
    match (field("total_credits"), field("total_usage")) {
        (Some(credits), Some(usage)) => Ok(credits - usage),
        _ => Err(ProviderError::BadResponse("no credits in balance".into())),
    }
}

/// Asks a decision model (OpenRouter's Decisions API or CommandCode's
/// `systemone`) `question` about `state`.
pub async fn decide(
    http: &Client,
    url: &str,
    key: &Secret,
    model: &str,
    state: &str,
    question: &Value,
    timeout: Duration,
) -> Result<(crate::router::Answer, Option<Usage>), ProviderError> {
    use crate::router::Answer;
    let body = json!({
        "model": model,
        "state": state,
        "questions": {"route": question},
    });
    let req = http
        .post(url)
        .bearer_auth(key.expose())
        .timeout(timeout)
        .json(&body);
    let body = json_body(send(req).await?).await?;
    let usage = usage_of(&body).or_else(|| transcription_usage(&body));
    let answer = body
        .pointer("/answers/route")
        .ok_or_else(|| ProviderError::BadResponse("no route in the decision".into()))?;
    if answer["type"] == "refusal" {
        return Ok((Answer::Refusal, usage));
    }
    match (answer["choice"].as_str(), answer["confidence"].as_f64()) {
        (Some(route), Some(confidence)) => Ok((
            Answer::Choice {
                route: route.to_owned(),
                confidence,
                probabilities: answer["probabilities"]
                    .as_object()
                    .into_iter()
                    .flatten()
                    .filter_map(|(r, p)| Some((r.clone(), p.as_f64()?)))
                    .collect(),
            },
            usage,
        )),
        _ => Err(ProviderError::BadResponse(format!(
            "unexpected decision: {}",
            answer
                .to_string()
                .chars()
                .take(ERROR_BODY_CHARS)
                .collect::<String>()
        ))),
    }
}

/// The key's spending limit and usage, and its free-model requests today,
/// as OpenRouter's `GET /key` reports them; ids and the label are left out.
pub async fn key_limits(http: &Client, ep: Endpoint<'_>) -> Result<Value, ProviderError> {
    let url = format!("{}/key", ep.base_url.trim_end_matches('/'));
    let req = http
        .get(url)
        .bearer_auth(ep.key.expose())
        .timeout(BALANCE_TIMEOUT);
    let body = json_body(send(req).await?).await?;
    let data = body
        .get("data")
        .ok_or_else(|| ProviderError::BadResponse("no data in key info".into()))?;
    let kept = [
        "limit",
        "limit_remaining",
        "limit_reset",
        "usage_daily",
        "usage_weekly",
        "usage_monthly",
        "free_model_daily_requests",
    ];
    let mut out: serde_json::Map<String, Value> = kept
        .iter()
        .filter_map(|k| Some(((*k).to_owned(), data.get(*k)?.clone())))
        .collect();
    if let Some(at) = data.pointer("/effective_budget/resets_at") {
        out.insert("resets_at".into(), at.clone());
    }
    Ok(Value::Object(out))
}

/// Whether `base_url` is CommandCode's API, which reports usage its own way.
pub fn is_commandcode(base_url: &str) -> bool {
    reqwest::Url::parse(base_url).is_ok_and(|u| u.host_str() == Some("api.commandcode.ai"))
}

/// Credits left on a CommandCode subscription and its usage windows, from
/// the undocumented `/alpha/billing` endpoints behind its CLI's `/usage`.
pub async fn commandcode_usage(
    http: &Client,
    ep: Endpoint<'_>,
) -> Result<(f64, Value), ProviderError> {
    let (credits, sub) = tokio::join!(
        alpha(http, ep, "/alpha/billing/credits"),
        alpha(http, ep, "/alpha/billing/subscriptions")
    );
    let credits = credits?;
    let left = ["monthlyCredits", "purchasedCredits", "freeCredits"]
        .iter()
        .map(|k| {
            credits
                .pointer(&format!("/credits/{k}"))
                .and_then(Value::as_f64)
        })
        .sum::<Option<f64>>()
        .ok_or_else(|| ProviderError::BadResponse("no credits in usage".into()))?;
    let mut out = serde_json::Map::new();
    for (name, window) in [("five_hour", "fiveHour"), ("weekly", "weekly")] {
        if let Some(w) = credits.pointer(&format!("/windowLimits/{window}")) {
            let kept = ["used", "cap", "exceeded", "resetAt"]
                .iter()
                .filter_map(|k| Some(((*k).to_owned(), w.get(*k)?.clone())))
                .collect();
            out.insert(name.into(), Value::Object(kept));
        }
    }
    // Usage stays useful without the subscription, e.g. on purchased credits only.
    if let Ok(sub) = sub {
        for (name, field) in [
            ("plan", "planId"),
            ("status", "status"),
            ("period_end", "currentPeriodEnd"),
        ] {
            if let Some(v) = sub.pointer(&format!("/data/{field}")) {
                out.insert(name.into(), v.clone());
            }
        }
    }
    Ok((left, Value::Object(out)))
}

async fn alpha(http: &Client, ep: Endpoint<'_>, path: &str) -> Result<Value, ProviderError> {
    let url = reqwest::Url::parse(ep.base_url)
        .and_then(|u| u.join(path))
        .map_err(|e| ProviderError::Transport(format!("bad base_url: {e}")))?;
    let req = http
        .get(url)
        .bearer_auth(ep.key.expose())
        .timeout(BALANCE_TIMEOUT);
    json_body(send(req).await?).await
}

async fn send(req: RequestBuilder) -> Result<Response, ProviderError> {
    let resp = req.send().await?;
    let status = resp.status();
    if status.is_success() {
        return Ok(resp);
    }
    if status == StatusCode::PAYMENT_REQUIRED {
        return Err(ProviderError::NoCredits);
    }
    if status == StatusCode::TOO_MANY_REQUESTS {
        return Err(ProviderError::RateLimited {
            retry_after: retry_after(&resp),
        });
    }
    let body = resp.text().await.unwrap_or_default();
    // CommandCode reports an empty balance as 400, not 402.
    if status == StatusCode::BAD_REQUEST && body.to_lowercase().contains("insufficient credits") {
        return Err(ProviderError::NoCredits);
    }
    Err(ProviderError::Status {
        status: status.as_u16(),
        body: body.chars().take(ERROR_BODY_CHARS).collect(),
    })
}

fn retry_after(resp: &Response) -> Option<Duration> {
    let value = resp.headers().get(RETRY_AFTER)?.to_str().ok()?;
    value.trim().parse().ok().map(Duration::from_secs)
}

/// Parses a JSON body, surfacing errors that OpenRouter reports with status 200.
async fn json_body(resp: Response) -> Result<Value, ProviderError> {
    let value: Value = resp
        .json()
        .await
        .map_err(|e| ProviderError::BadResponse(e.without_url().to_string()))?;
    match reported_error(&value) {
        Some(err) => Err(err),
        None => Ok(value),
    }
}

/// The `{"error": {"code", "message"}}` OpenRouter sends with status 200,
/// including inside a stream.
fn reported_error(value: &Value) -> Option<ProviderError> {
    let err = value.get("error")?;
    let code = err.get("code").and_then(Value::as_u64).unwrap_or(500);
    let message = err
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or_default();
    Some(match u16::try_from(code) {
        Ok(402) => ProviderError::NoCredits,
        Ok(429) => ProviderError::RateLimited { retry_after: None },
        Ok(status) => ProviderError::Status {
            status,
            body: message.chars().take(ERROR_BODY_CHARS).collect(),
        },
        Err(_) => ProviderError::BadResponse(message.to_owned()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{body_partial_json, body_string_contains, header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn key() -> Secret {
        Secret::new("sk-test")
    }

    #[test]
    fn cache_hits_are_read_in_either_shape_and_summed() {
        let deepseek = json!({"usage": {"prompt_tokens": 900, "completion_tokens": 9,
                                        "prompt_cache_hit_tokens": 768}});
        let silent = json!({"usage": {"prompt_tokens": 800, "completion_tokens": 7}});
        let (a, b) = (usage_of(&deepseek).unwrap(), usage_of(&silent).unwrap());
        assert_eq!(a.cached, Some(768));
        assert_eq!(b.cached, None);
        assert_eq!((a + b).cached, Some(768));
        assert_eq!((b + b).cached, None);
    }

    fn client() -> Client {
        let _ = rustls::crypto::ring::default_provider().install_default();
        http_client().unwrap()
    }

    fn stt() -> SttRoute {
        SttRoute {
            provider: "p".into(),
            model: "openai/gpt-4o-mini-transcribe".into(),
            language: Some("ru".into()),
            timeout_ms: 2_000,
        }
    }

    fn llm() -> LlmRoute {
        LlmRoute {
            provider: "p".into(),
            model: "deepseek/x".into(),
            timeout_ms: 2_000,
            max_tokens: Some(200),
            temperature: None,
            api: LlmApi::Chat,
            extra: serde_json::from_value(json!({"reasoning": {"enabled": false}})).unwrap(),
        }
    }

    fn tts() -> TtsRoute {
        TtsRoute {
            name: "nadine".into(),
            provider: "p".into(),
            model: "heygen".into(),
            voice: "nadine".into(),
            language: None,
            pcm_rate: 44_100,
            timeout_ms: 2_000,
            speed: None,
            instructions: None,
            prefix: None,
        }
    }

    #[tokio::test]
    async fn transcribe_posts_multipart_audio() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/audio/transcriptions"))
            .and(header("authorization", "Bearer sk-test"))
            .and(body_string_contains("openai/gpt-4o-mini-transcribe"))
            .and(body_string_contains("OggS-bytes"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "text": " Сколько времени? ",
                "usage": {"type": "tokens", "input_tokens": 41, "output_tokens": 6}
            })))
            .expect(1)
            .mount(&server)
            .await;
        let k = key();
        let base = format!("{}/v1", server.uri());
        let ep = Endpoint {
            base_url: &base,
            key: &k,
        };
        let heard = transcribe(&client(), ep, &stt(), b"OggS-bytes".to_vec(), None)
            .await
            .unwrap();
        assert_eq!(heard.text, "Сколько времени?");
        assert_eq!(
            heard.usage,
            Some(Usage {
                prompt: 41,
                completion: 6,
                cached: None
            })
        );
    }

    #[tokio::test]
    async fn transcribe_sends_the_hint_or_a_russian_prompt() {
        let server = MockServer::start().await;
        Mock::given(path("/v1/audio/transcriptions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"text": "да"})))
            .mount(&server)
            .await;
        let k = key();
        let base = format!("{}/v1", server.uri());
        let ep = || Endpoint {
            base_url: &base,
            key: &k,
        };
        let hint = Some("включи кино группа крови");
        transcribe(&client(), ep(), &stt(), vec![1], hint)
            .await
            .unwrap();
        transcribe(&client(), ep(), &stt(), vec![1], None)
            .await
            .unwrap();
        let bodies: Vec<String> = server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .map(|r| String::from_utf8_lossy(&r.body).into_owned())
            .collect();
        assert!(bodies[0].contains("name=\"prompt\""), "{}", bodies[0]);
        assert!(bodies[0].contains("включи кино группа крови"));
        assert!(!bodies[0].contains(RUSSIAN_PROMPT));
        assert!(bodies[1].contains(RUSSIAN_PROMPT), "{}", bodies[1]);
    }

    #[tokio::test]
    async fn the_prompt_written_back_is_no_transcript() {
        let server = MockServer::start().await;
        let echo = json!({"text": "команда умной колонке на русском языке"});
        Mock::given(path("/v1/audio/transcriptions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(echo))
            .mount(&server)
            .await;
        let k = key();
        let base = format!("{}/v1", server.uri());
        let ep = || Endpoint {
            base_url: &base,
            key: &k,
        };
        let echoed = transcribe(&client(), ep(), &stt(), vec![1], None).await;
        assert!(
            matches!(echoed, Err(ProviderError::BadResponse(_))),
            "{echoed:?}"
        );
        let hint = Some("Команда умной колонке на русском языке.");
        assert!(
            transcribe(&client(), ep(), &stt(), vec![1], hint)
                .await
                .is_ok()
        );
    }

    #[tokio::test]
    async fn chat_sends_messages_and_extra_fields() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .and(header("user-agent", USER_AGENT))
            .and(body_partial_json(json!({
                "model": "deepseek/x",
                "stream": true,
                "max_tokens": 200,
                "reasoning": {"enabled": false},
                "messages": [{"role": "system", "content": "s"}, {"role": "user", "content": "u"}],
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "choices": [{"message": {"role": "assistant", "content": "Ответ."}}]
            })))
            .mount(&server)
            .await;
        let k = key();
        let base = server.uri() + "/";
        let ep = Endpoint {
            base_url: &base,
            key: &k,
        };
        let msgs = [
            ChatMessage::new(Role::System, "s"),
            ChatMessage::new(Role::User, "u"),
        ];
        assert_eq!(
            chat(&client(), ep, &llm(), &msgs, |_| {}).await.unwrap(),
            "Ответ."
        );
    }

    fn event_stream(events: &[&str]) -> ResponseTemplate {
        let body: String = events.iter().map(|e| format!("{e}\n\n")).collect();
        ResponseTemplate::new(200).set_body_raw(body, "text/event-stream")
    }

    fn delta(text: &str) -> String {
        format!(
            "data: {}",
            json!({"choices": [{"delta": {"content": text}}]})
        )
    }

    async fn stream_chat(
        server: &MockServer,
        route: &LlmRoute,
    ) -> (Vec<String>, Result<String, ProviderError>) {
        let k = key();
        let base = server.uri();
        let ep = Endpoint {
            base_url: &base,
            key: &k,
        };
        let mut pieces = Vec::new();
        let result = chat(&client(), ep, route, &[], |p| pieces.push(p.to_owned())).await;
        (pieces, result)
    }

    #[tokio::test]
    async fn a_stream_asks_for_and_reports_its_usage() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(body_partial_json(
                json!({"stream_options": {"include_usage": true}}),
            ))
            .respond_with(event_stream(&[
                &delta("Да."),
                &format!(
                    "data: {}",
                    json!({"choices": [], "usage": {"prompt_tokens": 1200, "completion_tokens": 8,
                        "prompt_tokens_details": {"cached_tokens": 1024}}})
                ),
                "data: [DONE]",
            ]))
            .mount(&server)
            .await;
        let k = key();
        let base = server.uri();
        let ep = Endpoint {
            base_url: &base,
            key: &k,
        };
        let done = chat_with_tools(&client(), ep, &llm(), "s", &[], &[], |_| {})
            .await
            .unwrap();
        assert_eq!(
            done.usage,
            Some(Usage {
                prompt: 1200,
                completion: 8,
                cached: Some(1024)
            })
        );
    }

    #[tokio::test]
    async fn chat_streams_text_as_it_arrives() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(event_stream(&[
                ": OPENROUTER PROCESSING",
                &format!(
                    "data: {}",
                    json!({"choices": [{"delta": {"role": "assistant"}}]})
                ),
                &delta("Зимой "),
                &delta("холодно."),
                "data: [DONE]",
            ]))
            .mount(&server)
            .await;
        let (pieces, result) = stream_chat(&server, &llm()).await;
        assert_eq!(pieces, ["Зимой ", "холодно."]);
        assert_eq!(result.unwrap(), "Зимой холодно.");
    }

    fn tool_delta(fragment: Value) -> String {
        format!(
            "data: {}",
            json!({"choices": [{"delta": {"content": null, "tool_calls": [fragment]}}]})
        )
    }

    #[tokio::test]
    async fn tool_calls_are_assembled_from_fragments() {
        let server = MockServer::start().await;
        let fragments = [
            json!({"index": 0, "id": "call_a", "type": "function",
                   "function": {"name": "get_wea", "arguments": ""}}),
            json!({"index": 0, "function": {"name": "ther", "arguments": "{\"ci"}}),
            json!({"index": 1, "id": "call_b", "function": {"name": "ha_find", "arguments": "{}"}}),
            json!({"index": 0, "function": {"arguments": "ty\": \"Омск\"}"}}),
        ];
        let mut events: Vec<String> = fragments.into_iter().map(tool_delta).collect();
        events.push(format!(
            "data: {}",
            json!({"choices": [{"delta": {}, "finish_reason": "tool_calls"}]})
        ));
        events.push("data: [DONE]".into());
        let events: Vec<&str> = events.iter().map(String::as_str).collect();
        Mock::given(method("POST"))
            .and(body_partial_json(json!({"tools": [{"type": "function"}]})))
            .respond_with(event_stream(&events))
            .mount(&server)
            .await;
        let k = key();
        let base = server.uri();
        let ep = Endpoint {
            base_url: &base,
            key: &k,
        };
        let tools = [json!({"type": "function", "function": {"name": "get_weather"}})];
        let done = chat_with_tools(&client(), ep, &llm(), "s", &[], &tools, |_| {})
            .await
            .unwrap();
        assert_eq!(done.text, "");
        let calls: Vec<(&str, &str, &str)> = done
            .tool_calls
            .iter()
            .map(|c| {
                (
                    c.id.as_str(),
                    c.function.name.as_str(),
                    c.function.arguments.as_str(),
                )
            })
            .collect();
        assert_eq!(
            calls,
            [
                ("call_a", "get_weather", "{\"city\": \"Омск\"}"),
                ("call_b", "ha_find", "{}")
            ]
        );
        assert_eq!(done.tool_calls[1].kind, "function");
    }

    #[tokio::test]
    async fn calls_cut_off_by_the_token_limit_are_dropped() {
        let server = MockServer::start().await;
        let fragments = [
            json!({"index": 0, "id": "a", "function": {"name": "ha_call", "arguments": "{\"x\": 1}"}}),
            json!({"index": 1, "id": "b", "function": {"name": "ha_call", "arguments": "{\"x\": "}}),
        ];
        let mut events: Vec<String> = fragments.into_iter().map(tool_delta).collect();
        events.push(format!(
            "data: {}",
            json!({"choices": [{"delta": {}, "finish_reason": "length"}]})
        ));
        events.push("data: [DONE]".into());
        let events: Vec<&str> = events.iter().map(String::as_str).collect();
        Mock::given(method("POST"))
            .and(body_partial_json(
                json!({"max_tokens": TOOL_ROUND_MAX_TOKENS}),
            ))
            .respond_with(event_stream(&events))
            .mount(&server)
            .await;
        let k = key();
        let base = server.uri();
        let ep = Endpoint {
            base_url: &base,
            key: &k,
        };
        let tools = [json!({"type": "function", "function": {"name": "ha_call"}})];
        let done = chat_with_tools(&client(), ep, &llm(), "s", &[], &tools, |_| {})
            .await
            .unwrap();
        assert!(done.cut);
        let ids: Vec<&str> = done.tool_calls.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, ["a"]);
    }

    #[test]
    fn fragments_without_index_follow_their_id() {
        let mut calls = Vec::new();
        for f in [
            json!({"id": "a", "function": {"name": "x", "arguments": "{"}}),
            json!({"function": {"name": "x", "arguments": "}"}}),
            json!({"id": "b", "function": {"name": "y", "arguments": "{}"}}),
            json!({"index": 999, "id": "c", "function": {"name": "z"}}),
        ] {
            merge_tool_call(&mut calls, &f);
        }
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].function.name, "x");
        assert_eq!(calls[0].function.arguments, "{}");
        assert_eq!(calls[1].id, "b");
    }

    #[tokio::test]
    async fn tool_calls_in_a_plain_json_reply() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "choices": [{"message": {"content": null, "tool_calls": [
                    {"id": "c1", "type": "function",
                     "function": {"name": "get_weather", "arguments": "{}"}}
                ]}}]
            })))
            .mount(&server)
            .await;
        let k = key();
        let base = server.uri();
        let ep = Endpoint {
            base_url: &base,
            key: &k,
        };
        let done = chat_with_tools(&client(), ep, &llm(), "s", &[], &[], |_| {})
            .await
            .unwrap();
        assert_eq!(done.tool_calls[0].function.name, "get_weather");
    }

    #[test]
    fn tool_messages_use_the_openai_shape() {
        let call = ToolCall {
            id: "c1".into(),
            kind: "function".into(),
            function: FunctionCall {
                name: "f".into(),
                arguments: "{}".into(),
            },
        };
        assert_eq!(
            json!([
                ChatMessage::calling("", vec![call]),
                ChatMessage::tool_result("c1", "42")
            ]),
            json!([
                {"role": "assistant", "content": "", "tool_calls": [
                    {"id": "c1", "type": "function", "function": {"name": "f", "arguments": "{}"}}
                ]},
                {"role": "tool", "content": "42", "tool_call_id": "c1"}
            ])
        );
        assert_eq!(
            json!(ChatMessage::new(Role::User, "u")),
            json!({"role": "user", "content": "u"})
        );
    }

    #[tokio::test]
    async fn error_inside_the_stream_is_an_error() {
        let server = MockServer::start().await;
        let error = json!({"error": {"code": 502, "message": "upstream died"}});
        Mock::given(method("POST"))
            .respond_with(event_stream(&[&delta("Нача"), &format!("data: {error}")]))
            .mount(&server)
            .await;
        let (pieces, result) = stream_chat(&server, &llm()).await;
        assert_eq!(pieces, ["Нача"]);
        assert!(matches!(
            result,
            Err(ProviderError::Status { status: 502, .. })
        ));
    }

    #[tokio::test]
    async fn slow_first_text_times_out() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(event_stream(&[&delta("поздно")]).set_delay(Duration::from_millis(500)))
            .mount(&server)
            .await;
        let route = LlmRoute {
            timeout_ms: 50,
            ..llm()
        };
        assert_eq!(
            stream_chat(&server, &route).await.1,
            Err(ProviderError::Timeout)
        );
    }

    #[tokio::test]
    async fn speak_returns_pcm_samples() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/audio/speech"))
            .and(body_partial_json(
                json!({"voice": "nadine", "response_format": "pcm", "input": "Привет"}),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![1, 0, 0xff, 0xff]))
            .mount(&server)
            .await;
        let k = key();
        let base = server.uri();
        let ep = Endpoint {
            base_url: &base,
            key: &k,
        };
        let speech = speak(&client(), ep, &tts(), "Привет").await.unwrap();
        assert_eq!(speech.pcm, [1, -1]);
        assert_eq!(speech.rate, 44_100, "configured rate without a header");
    }

    #[tokio::test]
    async fn speak_prefers_rate_from_content_type() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_raw(vec![0, 0], "audio/pcm;rate=24000;channels=1"),
            )
            .mount(&server)
            .await;
        let k = key();
        let base = server.uri();
        let ep = Endpoint {
            base_url: &base,
            key: &k,
        };
        let speech = speak(&client(), ep, &tts(), "x").await.unwrap();
        assert_eq!(speech.rate, 24_000);
    }

    #[tokio::test]
    async fn rate_limit_carries_retry_after() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "17"))
            .mount(&server)
            .await;
        let k = key();
        let base = server.uri();
        let ep = Endpoint {
            base_url: &base,
            key: &k,
        };
        let err = speak(&client(), ep, &tts(), "x").await.unwrap_err();
        assert_eq!(
            err,
            ProviderError::RateLimited {
                retry_after: Some(Duration::from_secs(17))
            }
        );
    }

    #[tokio::test]
    async fn error_in_ok_body_is_an_error() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "error": {"code": 429, "message": "free tier exhausted"}
            })))
            .mount(&server)
            .await;
        let k = key();
        let base = server.uri();
        let ep = Endpoint {
            base_url: &base,
            key: &k,
        };
        let err = chat(&client(), ep, &llm(), &[], |_| {}).await.unwrap_err();
        assert_eq!(err, ProviderError::RateLimited { retry_after: None });
    }

    #[tokio::test]
    async fn http_errors_keep_status_and_body() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(404).set_body_string("no such model"))
            .mount(&server)
            .await;
        let k = key();
        let base = server.uri();
        let ep = Endpoint {
            base_url: &base,
            key: &k,
        };
        let err = transcribe(&client(), ep, &stt(), vec![1], None)
            .await
            .unwrap_err();
        assert_eq!(
            err,
            ProviderError::Status {
                status: 404,
                body: "no such model".into()
            }
        );
    }

    #[tokio::test]
    async fn slow_provider_times_out() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_millis(500)))
            .mount(&server)
            .await;
        let k = key();
        let base = server.uri();
        let ep = Endpoint {
            base_url: &base,
            key: &k,
        };
        let route = TtsRoute {
            timeout_ms: 50,
            ..tts()
        };
        assert_eq!(
            speak(&client(), ep, &route, "x").await.unwrap_err(),
            ProviderError::Timeout
        );
    }

    #[tokio::test]
    async fn empty_completion_is_rejected() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "choices": [{"message": {"content": "  "}}]
            })))
            .mount(&server)
            .await;
        let k = key();
        let base = server.uri();
        let ep = Endpoint {
            base_url: &base,
            key: &k,
        };
        let err = chat(&client(), ep, &llm(), &[], |_| {}).await.unwrap_err();
        assert!(matches!(err, ProviderError::BadResponse(_)));
    }

    #[tokio::test]
    async fn payment_required_means_no_credits() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(402).set_body_string("insufficient credits"))
            .mount(&server)
            .await;
        let k = key();
        let base = server.uri();
        let ep = Endpoint {
            base_url: &base,
            key: &k,
        };
        let err = transcribe(&client(), ep, &stt(), vec![1], None)
            .await
            .unwrap_err();
        assert_eq!(err, ProviderError::NoCredits);
    }

    #[tokio::test]
    async fn commandcode_insufficient_credits_mean_no_credits() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(400).set_body_json(json!({"error": {
                "message": "You have insufficient credits to make this request.",
                "type": "invalid_request_error", "code": "BAD_REQUEST"}})))
            .mount(&server)
            .await;
        let k = key();
        let base = server.uri();
        let ep = Endpoint {
            base_url: &base,
            key: &k,
        };
        let err = chat(&client(), ep, &llm(), &[], |_| {}).await.unwrap_err();
        assert_eq!(err, ProviderError::NoCredits);
    }

    #[tokio::test]
    async fn commandcode_usage_sums_credits_and_keeps_windows_and_period() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/alpha/billing/credits"))
            .and(header("authorization", "Bearer sk-test"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "credits": {"monthlyCredits": 70, "purchasedCredits": 5, "freeCredits": 0.5},
                "windowLimits": {"limited": true,
                    "fiveHour": {"used": 1.5, "cap": 14, "exceeded": false, "resetAt": 0},
                    "weekly": {"used": 3, "cap": 35, "exceeded": false, "resetAt": 0}}})))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/alpha/billing/subscriptions"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"success": true,
                "data": {"id": "sub_1", "userId": "u1", "status": "active",
                "planId": "individual-goat", "currentPeriodEnd": "2027-01-04T01:55:54.000Z"}})),
            )
            .mount(&server)
            .await;
        let k = key();
        let base = format!("{}/provider/v1", server.uri());
        let ep = Endpoint {
            base_url: &base,
            key: &k,
        };
        let (left, limits) = commandcode_usage(&client(), ep).await.unwrap();
        assert_eq!(left, 75.5);
        assert_eq!(
            limits,
            json!({
                "five_hour": {"used": 1.5, "cap": 14, "exceeded": false, "resetAt": 0},
                "weekly": {"used": 3, "cap": 35, "exceeded": false, "resetAt": 0},
                "plan": "individual-goat", "status": "active",
                "period_end": "2027-01-04T01:55:54.000Z"
            })
        );
        assert!(is_commandcode("https://api.commandcode.ai/provider/v1"));
        assert!(!is_commandcode("https://openrouter.ai/api/v1"));
    }

    #[tokio::test]
    async fn no_credits_reported_in_ok_body() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "error": {"code": 402, "message": "add credits"}
            })))
            .mount(&server)
            .await;
        let k = key();
        let base = server.uri();
        let ep = Endpoint {
            base_url: &base,
            key: &k,
        };
        let err = chat(&client(), ep, &llm(), &[], |_| {}).await.unwrap_err();
        assert_eq!(err, ProviderError::NoCredits);
    }

    #[tokio::test]
    async fn decisions_give_a_choice_or_a_refusal() {
        use crate::router::Answer;
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/alpha/decisions"))
            .and(header("authorization", "Bearer sk-test"))
            .and(body_partial_json(
                json!({"model": "m", "state": "включи свет",
                "questions": {"route": {"type": "choice", "instructions": "Куда?",
                                        "criteria": {"home": "дом"}}}}),
            ))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"answers": {"route":
                {"type": "choice", "choice": "home", "confidence": 0.93,
                 "probabilities": {"home": 0.93, "chat": 0.07}}},
                 "usage": {"prompt_tokens": 310, "completion_tokens": 2}})),
            )
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"answers": {"route": {"type": "refusal"}}})),
            )
            .mount(&server)
            .await;
        let url = format!("{}/alpha/decisions", server.uri());
        let question = json!({"type": "choice", "instructions": "Куда?",
                              "criteria": {"home": "дом"}});
        let (http, key) = (client(), key());
        let ask = || {
            decide(
                &http,
                &url,
                &key,
                "m",
                "включи свет",
                &question,
                Duration::from_secs(2),
            )
        };
        assert_eq!(
            ask().await.unwrap(),
            (
                Answer::Choice {
                    route: "home".into(),
                    confidence: 0.93,
                    probabilities: vec![("chat".into(), 0.07), ("home".into(), 0.93)],
                },
                Some(Usage {
                    prompt: 310,
                    completion: 2,
                    cached: None
                })
            )
        );
        assert_eq!(ask().await.unwrap(), (Answer::Refusal, None));
    }

    #[tokio::test]
    async fn key_limits_keep_usage_and_free_requests_only() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/key"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data": {
                "label": "sk-or-v1-abc...", "creator_user_id": "user_1", "limit": 10,
                "limit_remaining": 9.5, "limit_reset": "monthly", "usage_daily": 0.02,
                "usage_weekly": 0.1, "usage_monthly": 0.5,
                "effective_budget": {"resets_at": "2027-01-01T00:00:00.000Z"},
                "free_model_daily_requests": {"used": 545, "limit": 1000, "remaining": 455}}})))
            .mount(&server)
            .await;
        let key = key();
        let ep = Endpoint {
            base_url: &server.uri(),
            key: &key,
        };
        let limits = key_limits(&client(), ep).await.unwrap();
        assert_eq!(limits["free_model_daily_requests"]["remaining"], 455);
        assert_eq!(limits["resets_at"], "2027-01-01T00:00:00.000Z");
        assert_eq!(limits["usage_daily"], 0.02);
        assert!(limits.get("label").is_none() && limits.get("creator_user_id").is_none());
    }

    #[tokio::test]
    async fn balance_is_credits_minus_usage() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/credits"))
            .and(header("authorization", "Bearer sk-test"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": {"total_credits": 10.0, "total_usage": 2.5}
            })))
            .mount(&server)
            .await;
        let k = key();
        let base = format!("{}/api/v1", server.uri());
        let ep = Endpoint {
            base_url: &base,
            key: &k,
        };
        assert_eq!(balance(&client(), ep).await.unwrap(), 7.5);
    }
}
