//! Calls to OpenAI-compatible speech-to-text, chat and text-to-speech APIs.

use std::time::Duration;

use reqwest::header::{CONTENT_TYPE, RETRY_AFTER};
use reqwest::multipart::{Form, Part};
use reqwest::{Client, RequestBuilder, Response, StatusCode};
use serde::Serialize;
use serde_json::{Value, json};
use tokio::time::Instant;

use crate::audio::pcm_from_le_bytes;
use crate::config::{LlmRoute, Secret, SttRoute, TtsRoute};

/// Cloudflare in front of some providers rejects clients without a user agent.
const USER_AGENT: &str = concat!("stationd/", env!("CARGO_PKG_VERSION"));
const ERROR_BODY_CHARS: usize = 300;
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
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    System,
    User,
    Assistant,
}

impl ChatMessage {
    pub fn new(role: Role, content: impl Into<String>) -> Self {
        Self {
            role,
            content: content.into(),
        }
    }
}

/// Transcribes one Ogg/Opus utterance.
pub async fn transcribe(
    http: &Client,
    ep: Endpoint<'_>,
    route: &SttRoute,
    ogg: Vec<u8>,
) -> Result<String, ProviderError> {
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
    let req = ep.post(http, "audio/transcriptions", route.timeout_ms);
    let body = json_body(send(req.multipart(form)).await?).await?;
    body.get("text")
        .and_then(Value::as_str)
        .map(|t| t.trim().to_owned())
        .ok_or_else(|| ProviderError::BadResponse("no text in transcription".into()))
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
    mut on_text: impl FnMut(&str),
) -> Result<String, ProviderError> {
    let mut body = route.extra.clone();
    body.insert("model".into(), json!(route.model));
    body.insert("messages".into(), json!(messages));
    body.insert("stream".into(), json!(true));
    if let Some(n) = route.max_tokens {
        body.insert("max_tokens".into(), json!(n));
    }
    if let Some(t) = route.temperature {
        body.insert("temperature".into(), json!(t));
    }
    let pause = Duration::from_millis(route.timeout_ms);
    let first_text_by = Instant::now() + pause;
    let req = ep.post(http, "chat/completions", ANSWER_LIMIT_MS);
    let mut resp = timeout_at(first_text_by, send(req.json(&body))).await??;
    if !is_event_stream(&resp) {
        let reply = json_body(resp).await?;
        let text = reply
            .pointer("/choices/0/message/content")
            .and_then(Value::as_str)
            .unwrap_or_default();
        on_text(text);
        return whole_reply(text.to_owned());
    }
    let mut text = String::new();
    let mut unread = Vec::new();
    loop {
        let until = if text.is_empty() {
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
            match stream_event(&String::from_utf8_lossy(&line))? {
                StreamEvent::Text(piece) => {
                    text.push_str(&piece);
                    on_text(&piece);
                }
                StreamEvent::Done => return whole_reply(text),
                StreamEvent::Other => {}
            }
        }
    }
    whole_reply(text)
}

enum StreamEvent {
    Text(String),
    Done,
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
    let chunk: Value = serde_json::from_str(data)
        .map_err(|e| ProviderError::BadResponse(format!("stream chunk: {e}")))?;
    if let Some(err) = reported_error(&chunk) {
        return Err(err);
    }
    Ok(chunk
        .pointer("/choices/0/delta/content")
        .and_then(Value::as_str)
        .filter(|piece| !piece.is_empty())
        .map_or(StreamEvent::Other, |piece| {
            StreamEvent::Text(piece.to_owned())
        }))
}

fn whole_reply(text: String) -> Result<String, ProviderError> {
    let text = text.trim();
    if text.is_empty() {
        return Err(ProviderError::BadResponse("empty completion".into()));
    }
    Ok(text.to_owned())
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
            extra: serde_json::from_value(json!({"reasoning": {"enabled": false}})).unwrap(),
        }
    }

    fn tts() -> TtsRoute {
        TtsRoute {
            name: "nadine".into(),
            provider: "p".into(),
            model: "heygen".into(),
            voice: "nadine".into(),
            pcm_rate: 44_100,
            timeout_ms: 2_000,
            speed: None,
            instructions: None,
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
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"text": " Сколько времени? "})),
            )
            .expect(1)
            .mount(&server)
            .await;
        let k = key();
        let base = format!("{}/v1", server.uri());
        let ep = Endpoint {
            base_url: &base,
            key: &k,
        };
        let text = transcribe(&client(), ep, &stt(), b"OggS-bytes".to_vec())
            .await
            .unwrap();
        assert_eq!(text, "Сколько времени?");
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
        let err = transcribe(&client(), ep, &stt(), vec![1])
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
        let err = transcribe(&client(), ep, &stt(), vec![1])
            .await
            .unwrap_err();
        assert_eq!(err, ProviderError::NoCredits);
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
