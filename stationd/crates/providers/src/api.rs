//! Requests to a provider, and what its errors mean.

use std::time::Duration;

use reqwest::header::CONTENT_TYPE;
use reqwest::{Method, RequestBuilder, Response, Url};
use serde_json::Value;
use stationd_core::ProviderError;
use stationd_helpers::http;
use stationd_helpers::text::cut;

use crate::{Need, Preset, Proto, Secret, Usage, Wire};

const ANTHROPIC_VERSION: &str = "2023-06-01";
/// The most an answer in JSON may hold.
pub(crate) const MAX_JSON: usize = 4 << 20;
/// The most audio one synthesis may return: minutes of speech.
pub(crate) const MAX_AUDIO: usize = 16 << 20;
/// Bounds a whole answer; a route's timeout bounds its first piece and every
/// pause after it.
pub(crate) const ANSWER_LIMIT: Duration = Duration::from_secs(60);
pub(crate) const ERROR_CHARS: usize = 300;
/// How CommandCode, OpenAI, Moonshot, Z.ai and Anthropic say that the money is
/// gone: none of them by the code 402.
const NO_MONEY: [&str; 5] = [
    "insufficient credits",
    "insufficient_quota",
    "insufficient balance",
    "exceeded_current_quota",
    "credit balance is too low",
];
/// How Google and xAI refuse a key: not by the code 401.
const BAD_KEY: [&str; 3] = ["api key not valid", "incorrect api key", "invalid api key"];

/// An HTTP provider with its key.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Api {
    pub(crate) base: String,
    pub(crate) key: Option<Secret>,
    pub(crate) preset: &'static Preset,
}

impl Api {
    /// `path` is under the base, or under the host when it starts with `/`.
    pub(crate) fn request(&self, method: Method, path: &str) -> RequestBuilder {
        let url = match Url::parse(&self.base) {
            Ok(base) if path.starts_with('/') => {
                format!("{}{path}", base.origin().ascii_serialization())
            }
            _ => format!("{}/{path}", self.base),
        };
        let request = http::client().request(method, url);
        let Some(key) = &self.key else {
            return request;
        };
        if self.preset.proto == Proto::Http(Wire::Messages) {
            return request
                .header("x-api-key", key.expose())
                .header("anthropic-version", ANTHROPIC_VERSION);
        }
        request.bearer_auth(key.expose())
    }

    /// Whether it cannot be asked for want of a key.
    pub(crate) fn locked(&self) -> bool {
        self.key.is_none() && self.preset.needs.contains(&Need::Key)
    }
}

/// The address of `preset` when the user typed `url`, whole; the error is for
/// people.
pub(crate) fn address(preset: &Preset, url: Option<&str>) -> Result<String, String> {
    let typed = url.map(str::trim).filter(|u| !u.is_empty());
    let url = typed.or(preset.url).unwrap_or_default();
    let url = url.trim_end_matches('/');
    if url.is_empty() {
        return Err("Нужен адрес сервера".into());
    }
    let (scheme, others): (&str, &[&str]) = match preset.proto {
        Proto::Http(_) | Proto::HomeAssistant => ("http", &["https"]),
        Proto::Vosk => ("ws", &["wss"]),
        Proto::Wyoming => ("tcp", &[]),
    };
    let whole = match url.contains("://") {
        true => url.to_owned(),
        false => format!("{scheme}://{url}"),
    };
    let parsed = Url::parse(&whole).map_err(|_| format!("Непонятный адрес: {url}"))?;
    if parsed.scheme() != scheme && !others.contains(&parsed.scheme()) {
        return Err(format!("Адрес должен начинаться с {scheme}://"));
    }
    match preset.proto {
        Proto::Wyoming => match (parsed.host_str(), parsed.port()) {
            (Some(host), Some(port)) => Ok(format!("{host}:{port}")),
            _ => Err("Нужны адрес и порт, например 192.168.1.10:10300".into()),
        },
        // `192.168.1.10:11434` is enough: every such server answers there.
        Proto::Http(_) if preset.url.is_none() && matches!(parsed.path(), "" | "/") => {
            Ok(format!("{whole}/v1"))
        }
        _ => Ok(whole),
    }
}

pub(crate) async fn send(request: RequestBuilder) -> Result<Response, ProviderError> {
    http::send(request).await.map_err(meaning)
}

/// Sends the request and reads the JSON of its answer.
pub(crate) async fn json(request: RequestBuilder) -> Result<Value, ProviderError> {
    read_json(send(request).await?).await
}

/// The JSON of an answer; an error some providers send with the code 200 is an
/// error.
pub(crate) async fn read_json(response: Response) -> Result<Value, ProviderError> {
    let body = http::body(response, MAX_JSON).await?;
    let value = serde_json::from_slice(&body).map_err(bad)?;
    match reported_error(&value) {
        Some(err) => Err(err),
        None => Ok(value),
    }
}

pub(crate) fn bad(why: impl std::fmt::Display) -> ProviderError {
    ProviderError::BadResponse(why.to_string())
}

pub(crate) fn transport(why: impl std::fmt::Display) -> ProviderError {
    ProviderError::Transport(why.to_string())
}

/// A connection that could not be made.
pub(crate) fn lost(err: impl std::error::Error + 'static) -> ProviderError {
    match http::plain(&err) {
        Some(why) => transport(why),
        None => transport(err),
    }
}

fn meaning(err: http::Error) -> ProviderError {
    if let http::Error::Status { code, body, .. } = &err {
        let said = body.to_lowercase();
        let any = |phrases: &[&str]| phrases.iter().any(|p| said.contains(p));
        if matches!(code, 400 | 403 | 429) && any(&NO_MONEY) {
            return ProviderError::NoCredits;
        }
        if *code == 400 && any(&BAD_KEY) {
            return ProviderError::Status {
                status: 401,
                body: body.clone(),
            };
        }
    }
    err.into()
}

/// The `error` of an answer or of an event in a stream.
pub(crate) fn reported_error(value: &Value) -> Option<ProviderError> {
    let error = value.get("error").filter(|e| !e.is_null())?;
    let number = error["code"].as_u64().and_then(|c| u16::try_from(c).ok());
    let name = error["code"].as_str().or(error["type"].as_str());
    let code = number.unwrap_or(match name.unwrap_or_default() {
        "authentication_error" | "invalid_api_key" => 401,
        "billing_error" | "insufficient_quota" => 402,
        "rate_limit_error" | "rate_limit_exceeded" => 429,
        _ => 500,
    });
    let message = error["message"].as_str().or(error.as_str());
    Some(meaning(http::Error::Status {
        code,
        retry_after: None,
        body: cut(message.unwrap_or_default(), ERROR_CHARS),
    }))
}

/// The tokens an answer or an event reports in its `usage`, by the names of any
/// of the APIs. Whisper reports seconds, which are not tokens.
pub(crate) fn usage(value: &Value) -> Option<Usage> {
    let usage = value.get("usage")?;
    let count = |at: &str| usage.pointer(at).and_then(Value::as_u64);
    let cache_read = count("/cache_read_input_tokens");
    // Anthropic's `input_tokens` leaves out what its cache read and wrote.
    let input = count("/input_tokens")
        .map(|n| n + cache_read.unwrap_or(0) + count("/cache_creation_input_tokens").unwrap_or(0));
    let prompt = count("/prompt_tokens").or(input);
    let completion = count("/completion_tokens").or_else(|| count("/output_tokens"));
    prompt.or(completion)?;
    Some(Usage {
        prompt: prompt.unwrap_or(0),
        completion: completion.unwrap_or(0),
        cached: count("/prompt_tokens_details/cached_tokens")
            .or_else(|| count("/input_tokens_details/cached_tokens"))
            .or_else(|| count("/prompt_cache_hit_tokens"))
            .or(cache_read),
    })
}

pub(crate) fn content_type(response: &Response) -> &str {
    let value = response.headers().get(CONTENT_TYPE);
    value.and_then(|v| v.to_str().ok()).unwrap_or_default()
}

#[cfg(test)]
pub(crate) mod tests {
    use serde_json::json;
    use wiremock::{Mock, MockServer, ResponseTemplate, matchers};

    use super::*;
    use crate::preset;

    /// The provider `id` as if it were on `server`, with the key `k3y`.
    pub(crate) fn api(id: &str, server: &MockServer) -> Api {
        Api {
            base: server.uri(),
            key: Some(Secret::new("k3y")),
            preset: preset(id).unwrap(),
        }
    }

    pub(crate) async fn answering(answer: ResponseTemplate) -> MockServer {
        let server = MockServer::start().await;
        Mock::given(matchers::any())
            .respond_with(answer)
            .mount(&server)
            .await;
        server
    }

    async fn asked(code: u16, body: Value) -> ProviderError {
        let server = answering(ResponseTemplate::new(code).set_body_json(body)).await;
        let request = api("openrouter", &server).request(Method::GET, "x");
        json(request).await.unwrap_err()
    }

    #[tokio::test]
    async fn errors_of_every_shape_are_told_apart() {
        let error = |message: &str| json!({"error": {"message": message}});
        for (code, body) in [
            (402, json!({})),
            (400, error("You have insufficient credits to go on.")),
            (400, error("Your credit balance is too low")),
            (429, json!({"error": {"code": "insufficient_quota"}})),
            (
                200,
                json!({"error": {"code": 402, "message": "add credits"}}),
            ),
        ] {
            assert_eq!(
                asked(code, body.clone()).await,
                ProviderError::NoCredits,
                "{body}"
            );
        }
        let limited = json!({"error": {"code": 429, "message": "free tier exhausted"}});
        assert_eq!(
            asked(200, limited).await,
            ProviderError::RateLimited { retry_after: None }
        );
        for body in [
            json!([{"error": {"code": 400, "message": "API key not valid."}}]),
            json!({"code": "invalid-argument", "error": "Incorrect API key provided"}),
        ] {
            let err = asked(400, body).await;
            assert!(
                matches!(err, ProviderError::Status { status: 401, .. }),
                "{err:?}"
            );
        }
        for (name, expected) in [
            (
                "rate_limit_exceeded",
                ProviderError::RateLimited { retry_after: None },
            ),
            ("insufficient_quota", ProviderError::NoCredits),
        ] {
            let body = json!({"error": {"code": name, "message": "no"}});
            assert_eq!(asked(200, body).await, expected);
        }
        let text = asked(200, json!({"error": "no such thing"})).await;
        let body = "no such thing".to_owned();
        assert_eq!(text, ProviderError::Status { status: 500, body });
    }

    #[tokio::test]
    async fn an_endless_answer_is_refused() {
        let body = vec![b' '; MAX_JSON + 1];
        let server = answering(ResponseTemplate::new(200).set_body_bytes(body)).await;
        let read = json(api("openai", &server).request(Method::GET, "x")).await;
        assert!(matches!(read, Err(ProviderError::BadResponse(_))));
    }

    #[test]
    fn addresses_are_completed_by_the_kind_of_server() {
        let own = |url: &str| address(preset("openai-compatible").unwrap(), Some(url));
        assert_eq!(
            own("192.168.1.10:11434").unwrap(),
            "http://192.168.1.10:11434/v1"
        );
        assert_eq!(
            own(" https://ai.home/api/v3/ ").unwrap(),
            "https://ai.home/api/v3"
        );
        assert_eq!(own("http://nas/").unwrap(), "http://nas/v1");
        assert!(own("ftp://nas").is_err() && own(" ").is_err() && own("a b").is_err());
        let wyoming = |url: &str| address(preset("wyoming").unwrap(), Some(url));
        assert_eq!(wyoming("tcp://nas:10300").unwrap(), "nas:10300");
        assert_eq!(wyoming("nas:10300").unwrap(), "nas:10300");
        assert!(wyoming("nas").is_err() && wyoming("http://nas:1").is_err());
        let vosk = address(preset("vosk").unwrap(), Some("nas:2700"));
        assert_eq!(vosk.unwrap(), "ws://nas:2700");
        let deepseek = address(preset("deepseek").unwrap(), None);
        assert_eq!(deepseek.unwrap(), "https://api.deepseek.com");
    }

    #[test]
    fn usage_is_read_under_every_name() {
        let read = |usage: Value| usage_of(usage).map(|u| (u.prompt, u.completion, u.cached));
        fn usage_of(usage: Value) -> Option<Usage> {
            super::usage(&json!({ "usage": usage }))
        }
        let openai = json!({"prompt_tokens": 1200, "completion_tokens": 8,
                            "prompt_tokens_details": {"cached_tokens": 1024}});
        assert_eq!(read(openai), Some((1200, 8, Some(1024))));
        let deepseek = json!({"prompt_tokens": 900, "prompt_cache_hit_tokens": 768});
        assert_eq!(read(deepseek), Some((900, 0, Some(768))));
        let responses = json!({"input_tokens": 190, "output_tokens": 24,
                               "input_tokens_details": {"cached_tokens": 64}});
        assert_eq!(read(responses), Some((190, 24, Some(64))));
        let anthropic = json!({"input_tokens": 100, "cache_read_input_tokens": 50,
                               "cache_creation_input_tokens": 7, "output_tokens": 9});
        assert_eq!(read(anthropic), Some((157, 9, Some(50))));
        assert_eq!(read(json!({"type": "duration", "seconds": 3})), None);
    }
}
