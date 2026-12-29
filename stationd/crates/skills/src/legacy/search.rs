//! Web search through Tavily's REST API, a web search model and Yandex
//! Alice, in the order the search skill sets; the next one is asked when
//! one fails or its credits run out.

use std::time::Duration;

use anyhow::{Context, bail};
use reqwest::Client;
use serde_json::{Value, json};

use stationd_cloud::legacy::alice::Alice;
use stationd_helpers::legacy::web::{Api, script_request};
use stationd_providers::legacy::config::{LlmRoute, Secret};
use stationd_providers::legacy::providers::{self, ChatMessage, Endpoint, Role};

pub const CONNECTION: &str = "tavily";
pub const TOOL: &str = "web_search";
pub const DEFAULT_FALLBACK_PROVIDER: &str = "openrouter";
pub const DEFAULT_FALLBACK_MODEL: &str = "google/gemini-2.5-flash-lite:online";
/// Tavily, then the fallback model: both fit.
pub const TIMEOUT: Duration = Duration::from_secs(20);
/// The sources asked when the skill names none.
pub const DEFAULT_BACKENDS: [&str; 2] = ["tavily", "model"];
const ALICE_TIMEOUT: Duration = Duration::from_secs(8);
const TAVILY_TIMEOUT: Duration = Duration::from_secs(7);
const FALLBACK_TIMEOUT_MS: u64 = 12_000;
const FALLBACK_MAX_TOKENS: u32 = 400;
const MAX_QUERY_CHARS: usize = 400;
const MAX_ANSWER_BYTES: u64 = 256 << 10;
/// Per result; five of them stay well inside what the model is given.
const CONTENT_CHARS: usize = 500;
const FALLBACK_PROMPT: &str = "Найди в интернете ответ на вопрос и изложи найденные факты \
                               коротко, по-русски, без ссылок.";

pub fn definition() -> Value {
    json!({"type": "function", "function": {
        "name": TOOL,
        "description": "Search the web for fresh facts: news, events, prices, results, \
                        anything after your knowledge cutoff.",
        "parameters": {"type": "object", "properties": {
            "query": {"type": "string", "description": "What to search for, in the user's language"}
        }, "required": ["query"]}
    }})
}

/// A web search model, used when Tavily fails.
pub struct Online {
    pub base_url: String,
    pub key: Secret,
    pub provider: String,
    pub model: String,
}

/// The places `web_search` may look.
pub struct Sources<'a> {
    pub tavily: Option<&'a Api>,
    pub online: Option<&'a Online>,
    pub alice: Option<&'a Alice>,
}

pub async fn call(
    sources: &Sources<'_>,
    order: &[String],
    http: &Client,
    args: &Value,
) -> anyhow::Result<Value> {
    let query: String = args
        .get("query")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .chars()
        .take(MAX_QUERY_CHARS)
        .collect();
    if query.is_empty() {
        bail!("say what to search for");
    }
    let mut failed: Vec<String> = Vec::new();
    for backend in order {
        if !failed.is_empty() {
            stationd_helpers::journal::log(format_args!(
                "web_search: {}; asking {backend}",
                failed.join("; ")
            ));
        }
        let found = match backend.as_str() {
            "tavily" => match sources.tavily {
                Some(api) => tokio::time::timeout(TAVILY_TIMEOUT, ask_tavily(api, &query))
                    .await
                    .unwrap_or_else(|_| Err(anyhow::anyhow!("Tavily timed out"))),
                None => Err(anyhow::anyhow!("Tavily is down or not set up")),
            },
            "model" => match sources.online {
                Some(online) => ask_model(http, online, &query)
                    .await
                    .with_context(|| online.model.clone()),
                None => Err(anyhow::anyhow!("no search model")),
            },
            "alice" => match sources.alice {
                Some(p) => ask_alice(p, &query).await,
                None => Err(anyhow::anyhow!("Alice is off")),
            },
            other => Err(anyhow::anyhow!("unknown source {other}")),
        };
        match found {
            Ok(found) => return Ok(found),
            Err(err) => failed.push(format!("{err:#}")),
        }
    }
    bail!("{}", failed.join("; "))
}

async fn ask_alice(p: &Alice, query: &str) -> anyhow::Result<Value> {
    let by = tokio::time::Instant::now() + ALICE_TIMEOUT;
    let answer =
        stationd_cloud::legacy::alice::ask(p, &format!("найди в интернете: {query}"), by).await?;
    if answer.text.is_empty() {
        bail!("Alice found nothing");
    }
    Ok(json!({"answer": answer.text, "source": "alice"}))
}

async fn ask_tavily(api: &Api, query: &str) -> anyhow::Result<Value> {
    let body = json!({"query": query, "search_depth": "basic", "max_results": 5,
                      "include_answer": true});
    let (status, answer) =
        script_request(api, "POST", "/search", &[], Some(body), MAX_ANSWER_BYTES).await?;
    match status {
        200 => Ok(shorten(&answer)),
        401 | 403 => bail!("Tavily refused the key (HTTP {status})"),
        // 432 and 433 are Tavily's plan and pay-as-you-go limits.
        429 | 432 | 433 => bail!("Tavily is out of credits or rate limited (HTTP {status})"),
        _ => bail!("Tavily answered HTTP {status}"),
    }
}

/// Tavily's answer and results, without what the voice cannot use.
fn shorten(found: &Value) -> Value {
    let results: Vec<Value> = found["results"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .map(|r| {
            let content: String = r["content"]
                .as_str()
                .unwrap_or_default()
                .chars()
                .take(CONTENT_CHARS)
                .collect();
            json!({"title": r["title"], "content": content})
        })
        .collect();
    json!({"answer": found["answer"], "results": results})
}

async fn ask_model(http: &Client, online: &Online, query: &str) -> anyhow::Result<Value> {
    let route = LlmRoute {
        provider: online.provider.clone(),
        model: online.model.clone(),
        timeout_ms: FALLBACK_TIMEOUT_MS,
        max_tokens: Some(FALLBACK_MAX_TOKENS),
        temperature: None,
        api: Default::default(),
        extra: Default::default(),
    };
    let ep = Endpoint {
        base_url: &online.base_url,
        key: &online.key,
    };
    let messages = [
        ChatMessage::new(Role::System, FALLBACK_PROMPT),
        ChatMessage::new(Role::User, query),
    ];
    let text = providers::chat(http, ep, &route, &messages, |_| {}).await?;
    Ok(json!({"answer": text.trim(), "source": online.model}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use stationd_helpers::legacy::web::{HttpAuth, HttpConnection};
    use wiremock::matchers::{body_partial_json, header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn tavily(server: &MockServer, dir: &std::path::Path) -> Api {
        let key_file = dir.join("tavily");
        std::fs::write(&key_file, "tvly-test\n").unwrap();
        let conn = HttpConnection {
            base_url: server.uri(),
            auth: Some(HttpAuth {
                header: "Authorization".into(),
                scheme: Some("Bearer".into()),
            }),
            allowed_hosts: Vec::new(),
            health_path: None,
            allow_private: true,
        };
        Api::new(conn, key_file)
    }

    fn online(server: &MockServer) -> Online {
        Online {
            base_url: format!("{}/or", server.uri()),
            key: Secret::new("sk-or"),
            provider: "openrouter".into(),
            model: "m:online".into(),
        }
    }

    fn client() -> Client {
        let _ = rustls::crypto::ring::default_provider().install_default();
        stationd_helpers::legacy::http::http_client().unwrap()
    }

    fn temp_dir() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("stationd-search-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[tokio::test]
    async fn tavily_gets_the_pinned_search_and_gives_a_short_result() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/search"))
            .and(header("authorization", "Bearer tvly-test"))
            .and(body_partial_json(json!({"query": "курс биткоина",
                "search_depth": "basic", "max_results": 5, "include_answer": true})))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "query": "курс биткоина", "answer": "Около 90 000 долларов.",
                "results": [{"title": "BTC", "url": "https://x", "score": 0.9,
                             "content": "б".repeat(900)}],
                "response_time": 1.2})))
            .expect(1)
            .mount(&server)
            .await;
        let dir = temp_dir();
        let api = tavily(&server, &dir);
        let out = search(Some(&api), None, &json!({"query": " курс биткоина "}))
            .await
            .unwrap();
        assert_eq!(out["answer"], "Около 90 000 долларов.");
        assert_eq!(out["results"][0]["title"], "BTC");
        assert_eq!(
            out["results"][0]["content"]
                .as_str()
                .unwrap()
                .chars()
                .count(),
            500
        );
        assert!(out["results"][0].get("url").is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn out_of_credits_falls_back_to_the_online_model() {
        let server = MockServer::start().await;
        Mock::given(path("/search"))
            .respond_with(ResponseTemplate::new(432).set_body_json(json!({"detail": {}})))
            .mount(&server)
            .await;
        Mock::given(path("/or/chat/completions"))
            .and(body_partial_json(json!({"model": "m:online"})))
            .and(header("authorization", "Bearer sk-or"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(
                    json!({"choices": [{"message": {"content": " Около 90 тысяч. "}}]}),
                ),
            )
            .expect(1)
            .mount(&server)
            .await;
        let dir = temp_dir();
        let api = tavily(&server, &dir);
        let args = json!({"query": "курс биткоина"});
        let out = search(Some(&api), Some(&online(&server)), &args)
            .await
            .unwrap();
        assert_eq!(
            out,
            json!({"answer": "Около 90 тысяч.", "source": "m:online"})
        );
        let err = search(Some(&api), None, &args).await.unwrap_err();
        assert!(format!("{err:#}").contains("out of credits"), "{err:#}");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// `web_search` in the default order.
    async fn search(
        tavily: Option<&Api>,
        online: Option<&Online>,
        args: &Value,
    ) -> anyhow::Result<Value> {
        let sources = Sources {
            tavily,
            online,
            alice: None,
        };
        let order = DEFAULT_BACKENDS.map(String::from);
        call(&sources, &order, &client(), args).await
    }

    #[tokio::test]
    async fn alice_answers_when_she_comes_first_and_is_skipped_when_off() {
        use stationd_cloud::legacy::testing::{response, server_event};
        use stationd_cloud::proto::client_event::Event as C;
        let (_station, alice) =
            stationd_cloud::legacy::testing::pipeline(|id, _, event| match event {
                C::TextInput(_) => vec![server_event(
                    id,
                    None,
                    response(Some("Около 90 тысяч."), Vec::new()),
                )],
                _ => Vec::new(),
            })
            .await;
        let order = ["alice".to_owned(), "tavily".to_owned()];
        let args = json!({"query": "курс биткоина"});
        let on = Sources {
            tavily: None,
            online: None,
            alice: Some(&alice),
        };
        let out = call(&on, &order, &client(), &args).await.unwrap();
        assert_eq!(out, json!({"answer": "Около 90 тысяч.", "source": "alice"}));
        let off = Sources { alice: None, ..on };
        let err = call(&off, &order, &client(), &args).await.unwrap_err();
        assert!(
            format!("{err:#}").contains("Alice is off; Tavily"),
            "{err:#}"
        );
    }
}
