//! The STT → LLM → TTS cascade behind every voice request.

use std::collections::BTreeMap;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use reqwest::Client;
use tokio::sync::OnceCell;
use tokio::time::Instant;

use crate::audio::encode_ogg_opus;
use crate::config::{Config, Secret};
use crate::dialog::{Dialog, speakable, system_prompt};
use crate::fallback::{self, ChainError, Cooldowns, Success};
use crate::providers::{self, Endpoint, ProviderError};
use crate::session::Reply;

pub struct Brain {
    config: Config,
    keys: BTreeMap<String, Secret>,
    http: Client,
    cooldowns: Cooldowns,
    dialog: Mutex<Dialog>,
    error_reply: OnceCell<Reply>,
}

impl Brain {
    pub fn new(config: Config, keys: BTreeMap<String, Secret>, http: Client) -> Self {
        let dialog = Dialog::new(
            config.assistant.history_turns,
            Duration::from_secs(config.assistant.history_ttl_s),
        );
        Self {
            config,
            keys,
            http,
            cooldowns: Cooldowns::default(),
            dialog: Mutex::new(dialog),
            error_reply: OnceCell::new(),
        }
    }

    pub async fn transcribe(&self, ogg: &[u8]) -> Result<Success<String>, ChainError> {
        let label = |r: &crate::config::SttRoute| format!("stt {}/{}", r.provider, r.model);
        fallback::run(
            &self.config.stt,
            label,
            &self.cooldowns,
            |route| async move {
                let ep = self.endpoint(&route.provider)?;
                providers::transcribe(&self.http, ep, route, ogg.to_vec()).await
            },
        )
        .await
    }

    /// Asks the model and remembers the exchange for follow-up questions.
    pub async fn think(&self, user: &str) -> Result<Success<String>, ChainError> {
        let system = system_prompt(&self.config.assistant.system_prompt, &self.local_now());
        let messages = self.dialog().messages(system, user, Instant::now());
        let label = |r: &crate::config::LlmRoute| format!("llm {}/{}", r.provider, r.model);
        let answer = fallback::run(&self.config.llm, label, &self.cooldowns, |route| {
            let messages = &messages;
            async move {
                let ep = self.endpoint(&route.provider)?;
                let text = providers::chat(&self.http, ep, route, messages).await?;
                Ok(speakable(&text))
            }
        })
        .await?;
        self.dialog().remember(user, &answer.value, Instant::now());
        Ok(answer)
    }

    /// Synthesizes `text` into a complete Ogg/Opus stream.
    pub async fn voice(&self, text: &str) -> Result<Success<Vec<u8>>, ChainError> {
        let label = |r: &crate::config::TtsRoute| format!("tts {}/{}", r.provider, r.model);
        fallback::run(
            &self.config.tts,
            label,
            &self.cooldowns,
            |route| async move {
                let ep = self.endpoint(&route.provider)?;
                let speech = providers::speak(&self.http, ep, route, text).await?;

                tokio::task::spawn_blocking(move || {
                    encode_ogg_opus(&speech.pcm, speech.rate, rand_serial())
                })
                .await
                .map_err(|e| ProviderError::BadResponse(format!("encoder task: {e}")))?
                .map_err(|e| ProviderError::BadResponse(format!("encode: {e}")))
            },
        )
        .await
    }

    /// Spoken apology for failed requests, synthesized once and reused.
    pub async fn error_reply(&self) -> Result<Reply, ChainError> {
        self.error_reply
            .get_or_try_init(|| async {
                let text = self.config.assistant.error_phrase.clone();
                let audio = self.voice(&text).await?.value;
                Ok(Reply { text, audio })
            })
            .await
            .cloned()
    }

    fn endpoint(&self, provider: &str) -> Result<Endpoint<'_>, ProviderError> {
        let missing = || ProviderError::Transport(format!("provider {provider} is not configured"));
        let p = self.config.providers.get(provider).ok_or_else(missing)?;
        let key = self.keys.get(provider).ok_or_else(missing)?;
        Ok(Endpoint {
            base_url: &p.base_url,
            key,
        })
    }

    fn local_now(&self) -> jiff::ZonedDateTime {
        let now = jiff::Timestamp::now();
        now.in_tz(&self.config.timezone)
            .unwrap_or_else(|_| now.to_zoned_datetime(jiff::tz::TimeZone::UTC))
    }

    fn dialog(&self) -> std::sync::MutexGuard<'_, Dialog> {
        self.dialog.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn rand_serial() -> u32 {
    uuid::Uuid::new_v4().as_u128() as u32
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Assistant, LlmRoute, Provider, SttRoute, TtsRoute};
    use serde_json::json;
    use wiremock::matchers::{body_string_contains, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn config(server: &MockServer) -> Config {
        let provider = |p: &str| Provider {
            base_url: format!("{}/{p}", server.uri()),
            key_file: String::new(),
        };
        Config {
            listen: "127.0.0.1:0".into(),
            timezone: "Asia/Bangkok".into(),
            providers: [
                ("free".into(), provider("free")),
                ("paid".into(), provider("paid")),
            ]
            .into(),
            stt: vec![SttRoute {
                provider: "paid".into(),
                model: "stt".into(),
                language: None,
                timeout_ms: 2_000,
            }],
            llm: ["free", "paid"]
                .map(|p| LlmRoute {
                    provider: p.into(),
                    model: "llm".into(),
                    timeout_ms: 2_000,
                    max_tokens: None,
                    temperature: None,
                    extra: Default::default(),
                })
                .into(),
            tts: vec![TtsRoute {
                provider: "paid".into(),
                model: "tts".into(),
                voice: "v".into(),
                pcm_rate: 24_000,
                timeout_ms: 2_000,
                speed: None,
                instructions: None,
            }],
            assistant: Assistant {
                system_prompt: "Будь краток.".into(),
                error_phrase: "Не получилось.".into(),
                history_turns: 4,
                history_ttl_s: 300,
            },
        }
    }

    fn brain(server: &MockServer) -> Brain {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let keys = [("free", "k1"), ("paid", "k2")]
            .map(|(p, k)| (p.to_owned(), Secret::new(k)))
            .into();
        Brain::new(config(server), keys, providers::http_client().unwrap())
    }

    fn completion(text: &str) -> ResponseTemplate {
        ResponseTemplate::new(200)
            .set_body_json(json!({"choices": [{"message": {"content": text}}]}))
    }

    #[tokio::test]
    async fn cascade_falls_back_and_keeps_context() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/paid/audio/transcriptions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"text": "Привет"})))
            .mount(&server)
            .await;
        Mock::given(path("/free/chat/completions"))
            .respond_with(ResponseTemplate::new(429))
            .mount(&server)
            .await;
        Mock::given(path("/paid/chat/completions"))
            .and(body_string_contains("Сейчас"))
            .respond_with(completion("**Здравствуй!**"))
            .mount(&server)
            .await;
        Mock::given(path("/paid/audio/speech"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![0u8; 4_800]))
            .mount(&server)
            .await;
        let b = brain(&server);

        let heard = b.transcribe(b"ogg").await.unwrap();
        assert_eq!(heard.value, "Привет");
        let answer = b.think(&heard.value).await.unwrap();
        assert_eq!(answer.value, "Здравствуй!");
        assert_eq!(answer.route, "llm paid/llm");
        assert_eq!(answer.failures[0].route, "llm free/llm");
        let audio = b.voice(&answer.value).await.unwrap().value;
        assert_eq!(&audio[..4], b"OggS");

        server.reset().await;
        Mock::given(path("/paid/chat/completions"))
            .and(body_string_contains("Здравствуй!"))
            .respond_with(completion("Второй ответ"))
            .expect(1)
            .mount(&server)
            .await;
        assert_eq!(b.think("Ещё").await.unwrap().value, "Второй ответ");
    }

    #[tokio::test]
    async fn failed_turns_are_not_remembered() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(500))
            .mount(&server)
            .await;
        let b = brain(&server);
        let err = b.think("Вопрос").await.unwrap_err();
        assert_eq!(err.0.len(), 2);
        assert_eq!(
            b.dialog().messages("s".into(), "x", Instant::now()).len(),
            2
        );
    }

    #[tokio::test]
    async fn error_reply_is_synthesized_once() {
        let server = MockServer::start().await;
        Mock::given(path("/paid/audio/speech"))
            .and(body_string_contains("Не получилось."))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![0u8; 480]))
            .expect(1)
            .mount(&server)
            .await;
        let b = brain(&server);
        let first = b.error_reply().await.unwrap();
        let second = b.error_reply().await.unwrap();
        assert_eq!(first, second);
        assert_eq!(first.text, "Не получилось.");
    }
}
