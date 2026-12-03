//! The STT → LLM → TTS cascade behind every voice request.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use futures_util::future::join_all;
use reqwest::Client;
use tokio::sync::{OnceCell, mpsc};
use tokio::time::Instant;

use crate::audio::encode_ogg_opus;
use crate::config::{Config, LlmRoute, Provider, Secret, SttRoute, TtsRoute};
use crate::dialog::{Dialog, speakable, system_prompt};
use crate::fallback::{self, ChainError, Cooldowns, Success};
use crate::providers::{self, ChatMessage, Completion, Endpoint, ProviderError, Speech, ToolCall};
use crate::schedule::Schedule;
use crate::sentences::Splitter;
use crate::session::Reply;
use crate::skills::night::{Night, quieter};
use crate::skills::{Health, Skills};
use crate::speech;
use crate::voices::{self, Moment};

mod stream;

pub use stream::Piece;

const SECONDS_PER_DAY: i64 = 86_400;
/// Tool rounds per answer: find a device, then switch it, then speak.
const MAX_TOOL_ROUNDS: usize = 3;
const TOOL_LOG_CHARS: usize = 160;
const WARM_UP_TIMEOUT: Duration = Duration::from_secs(5);

/// A canned reply, synthesized once and kept on disk so it plays even when
/// every provider is down.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phrase {
    Error,
    NoBalance,
}

impl Phrase {
    /// The phrase that explains why `err` happened.
    pub fn for_failure(err: &ChainError) -> Self {
        if err.0.iter().any(|a| a.error == ProviderError::NoCredits) {
            Self::NoBalance
        } else {
            Self::Error
        }
    }

    fn file_stem(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::NoBalance => "no_balance",
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum PhraseError {
    #[error("synthesize: {0}")]
    Synthesize(#[from] ChainError),
    #[error("save {path}: {source}")]
    Save {
        path: String,
        source: std::io::Error,
    },
}

/// What the model said, as spoken.
#[derive(Debug, Clone, PartialEq)]
pub struct Thought {
    pub text: String,
    /// Why the model stopped before finishing, if it did.
    pub cut: Option<ProviderError>,
    /// The tools called on the way, for the log.
    pub tools: Vec<String>,
}

pub struct Brain {
    config: Config,
    keys: BTreeMap<String, Secret>,
    http: Client,
    skills: Skills,
    cooldowns: Cooldowns,
    dialog: Mutex<Dialog>,
    balances: Mutex<BTreeMap<String, f64>>,
    conversation_seed: AtomicU64,
    error_phrase: OnceCell<Reply>,
    no_balance_phrase: OnceCell<Reply>,
}

impl Brain {
    pub fn new(config: Config, keys: BTreeMap<String, Secret>, http: Client) -> Self {
        let dialog = Dialog::new(
            config.assistant.history_turns,
            Duration::from_secs(config.assistant.history_ttl_s),
        );
        Self {
            skills: Skills::new(
                &config.plugins,
                Duration::from_millis(config.tool_timeout_ms),
                &http,
                &config.dir,
            ),
            config,
            keys,
            http,
            cooldowns: Cooldowns::default(),
            dialog: Mutex::new(dialog),
            balances: Mutex::new(BTreeMap::new()),
            conversation_seed: AtomicU64::new(random_u64()),
            error_phrase: OnceCell::new(),
            no_balance_phrase: OnceCell::new(),
        }
    }

    pub async fn transcribe(&self, ogg: &[u8]) -> Result<Success<String>, ChainError> {
        let label = |r: &SttRoute| format!("stt {}/{}", r.provider, r.model);
        fallback::run(&self.config.stt, label, &self.cooldowns, |route| {
            self.hear(&self.config, route, ogg)
        })
        .await
    }

    /// Offers the timer and reminder tools over `schedule`.
    pub fn with_schedule(mut self, schedule: Arc<Schedule>) -> Self {
        self.skills.schedule = Some(schedule);
        self
    }

    /// Plays the generated sleep sounds from loopback `port`.
    pub fn with_sounds(mut self, port: u16) -> Self {
        self.skills.sound_port = Some(port);
        self
    }

    /// Night mode, while its skill is on.
    pub fn night(&self) -> Option<Night> {
        self.skills.plan().enabled_settings("night").map(Night::new)
    }

    /// How loud speech is now: quieter inside the night mode window.
    pub(crate) fn tts_gain(&self) -> f32 {
        match self.night() {
            Some(night) if night.active(self.local_now().time()) => night.tts_gain(),
            _ => 1.0,
        }
    }

    /// Built-in tools held back although their connections are up.
    pub fn unavailable(&self) -> BTreeMap<String, String> {
        self.skills.unavailable()
    }

    /// Checks the connections tools depend on; see [`Skills::check_connections`].
    pub async fn check_connections(&self) {
        self.skills.check_connections().await;
    }

    /// Routes resting after a failure, shared by every chain.
    pub fn cooldowns(&self) -> &Cooldowns {
        &self.cooldowns
    }

    pub fn connections(&self) -> BTreeMap<String, Health> {
        self.skills.health()
    }

    /// An MCP connection's client and each MCP connection's listed tools.
    pub fn mcp(&self, id: &str) -> Option<Arc<crate::skills::mcp::Client>> {
        self.skills.mcp(id)
    }

    pub fn mcp_tools(&self) -> BTreeMap<String, Option<Vec<crate::skills::mcp::Tool>>> {
        self.skills.mcp_tools()
    }

    /// Home Assistant scripts that could become tools.
    pub async fn ha_scripts(&self) -> anyhow::Result<Vec<crate::skills::scripts::Found>> {
        self.skills.ha_scripts().await
    }

    /// A sandbox host for trying a `rhai` tool from the panel: the speaker
    /// is left alone.
    pub(crate) fn rhai_test_host(
        &self,
        uses: &[String],
        apis: &BTreeMap<String, crate::skills::web::Api>,
    ) -> crate::skills::rhai_tool::Host {
        self.skills.rhai_host(uses, apis, true)
    }

    /// The tool definitions the model would be offered now.
    pub async fn tools(&self) -> Vec<serde_json::Value> {
        self.skills.definitions().await
    }

    /// Asks the model, sending each sentence of the answer to `sentences` as
    /// soon as it is written, and remembers the exchange for follow-up
    /// questions.
    ///
    /// The next model is tried only while nothing has been said yet; a model
    /// that breaks off later leaves its answer cut short.
    pub async fn think(
        &self,
        user: &str,
        sentences: &mpsc::UnboundedSender<String>,
    ) -> Result<Success<Thought>, ChainError> {
        let base = system_prompt(&self.config.assistant.system_prompt, &self.local_now());
        let system = [base]
            .into_iter()
            .chain(self.skills.prompts())
            .collect::<Vec<_>>()
            .join(
                "

",
            );
        let messages = {
            let mut dialog = self.dialog();
            if dialog.is_fresh(Instant::now()) {
                self.conversation_seed
                    .store(random_u64(), Ordering::Relaxed);
            }
            dialog.messages(system, user, Instant::now())
        };
        let tools = self.skills.definitions().await;
        // Shared by every model in the chain, so a fallback model sees the
        // tools already run instead of switching a light twice.
        let transcript = Mutex::new(messages);
        let used = Mutex::new(Vec::new());
        let label = |r: &LlmRoute| format!("llm {}/{}", r.provider, r.model);
        let answer = fallback::run(&self.config.llm, label, &self.cooldowns, |route| {
            let (tools, transcript, used) = (&tools, &transcript, &used);
            async move {
                let ep = self.paid_endpoint(&route.provider, &route.model)?;
                let mut said = Vec::new();
                for round in 0..=MAX_TOOL_ROUNDS {
                    let messages = lock(transcript).clone();
                    // Without tools the last round has to answer in words.
                    let offered = if round == MAX_TOOL_ROUNDS {
                        &[][..]
                    } else {
                        &tools[..]
                    };
                    let mut splitter = Splitter::default();
                    let streamed = providers::chat_with_tools(
                        &self.http,
                        ep,
                        route,
                        &messages,
                        offered,
                        |p| {
                            for sentence in splitter.push(p) {
                                say(sentences, &mut said, &sentence);
                            }
                        },
                    )
                    .await;
                    let done = match streamed {
                        Ok(done) => done,
                        Err(err) if said.is_empty() => return Err(err),
                        Err(err) => return Ok(thought(said, Some(err), used)),
                    };
                    // Said now, so it plays while the tools run.
                    if let Some(rest) = splitter.finish() {
                        say(sentences, &mut said, &rest);
                    }
                    if done.cut {
                        lock(used).push(format!("{} cut by max_tokens", label(route)));
                    }
                    if done.tool_calls.is_empty() || round == MAX_TOOL_ROUNDS {
                        break;
                    }
                    if said.is_empty()
                        && let Some(filler) =
                            done.tool_calls.iter().find_map(|c| self.skills.filler(c))
                    {
                        say(sentences, &mut said, &filler);
                    }
                    self.use_tools(done, transcript, used).await;
                }
                if said.is_empty() {
                    return Err(ProviderError::BadResponse("no answer after tools".into()));
                }
                Ok(thought(said, None, used))
            }
        })
        .await?;
        self.dialog()
            .remember(user, &answer.value.text, Instant::now());
        Ok(answer)
    }

    /// Runs the tools the model asked for, all at once, and adds the calls
    /// and their results to the conversation.
    async fn use_tools(
        &self,
        done: Completion,
        transcript: &Mutex<Vec<ChatMessage>>,
        used: &Mutex<Vec<String>>,
    ) {
        let calls: Vec<ToolCall> = done
            .tool_calls
            .into_iter()
            .enumerate()
            .map(|(i, call)| match call.id.is_empty() {
                true => ToolCall {
                    id: format!("call_{i}"),
                    ..call
                },
                false => call,
            })
            .collect();
        let started = Instant::now();
        let results = join_all(calls.iter().map(|c| self.skills.run(c))).await;
        let ms = started.elapsed().as_millis();
        lock(used).extend(calls.iter().zip(&results).map(|(c, r)| {
            let r: String = r.chars().take(TOOL_LOG_CHARS).collect();
            format!("{}{} {ms} ms: {r}", c.function.name, c.function.arguments)
        }));
        let mut transcript = lock(transcript);
        let replies: Vec<ChatMessage> = calls
            .iter()
            .zip(results)
            .map(|(c, r)| ChatMessage::tool_result(c.id.clone(), r))
            .collect();
        transcript.push(ChatMessage::calling(done.text, calls));
        transcript.extend(replies);
    }

    /// Synthesizes `text` into a complete Ogg/Opus stream, in the voice the
    /// policy prefers right now.
    pub async fn voice(&self, text: &str) -> Result<Success<Vec<u8>>, ChainError> {
        let policy = self.config.voice_policy.as_ref();
        let routes = voices::ordered(&self.config.tts, policy, self.moment());
        let label = |r: &&TtsRoute| format!("tts {}", r.name);
        fallback::run(&routes, label, &self.cooldowns, |route| async move {
            let mut speech = self.speak(&self.config, route, text, true).await?;
            let gain = self.tts_gain();
            tokio::task::spawn_blocking(move || {
                quieter(&mut speech.pcm, gain);
                encode_ogg_opus(&speech.pcm, speech.rate, rand_serial())
            })
            .await
            .map_err(|e| ProviderError::BadResponse(format!("encoder task: {e}")))?
            .map_err(|e| ProviderError::BadResponse(format!("encode: {e}")))
        })
        .await
    }

    /// Synthesizes `text` with exactly `route`, no fallback, so a voice can be
    /// heard before it is saved. The route's provider must already be running.
    pub async fn preview(&self, route: &TtsRoute, text: &str) -> Result<Speech, ProviderError> {
        self.speak(&self.config, route, text, false).await
    }

    /// Recognizes `ogg` with exactly `route`. OpenAI-compatible providers
    /// are the running ones; other engines are looked up in `config`, so
    /// one can be tried before it is saved.
    pub async fn hear(
        &self,
        config: &Config,
        route: &SttRoute,
        ogg: &[u8],
    ) -> Result<String, ProviderError> {
        match config.providers.get(&route.provider) {
            Some(Provider::Openai(_)) | None => {
                let ep = self.paid_endpoint(&route.provider, &route.model)?;
                providers::transcribe(&self.http, ep, route, ogg.to_vec()).await
            }
            Some(engine) => speech::transcribe(self.engines(config), engine, route, ogg).await,
        }
    }

    /// Synthesizes `text` with exactly `route`; see [`Self::hear`]. `paid`
    /// refuses paid models of a provider whose balance ran out.
    pub async fn speak(
        &self,
        config: &Config,
        route: &TtsRoute,
        text: &str,
        paid: bool,
    ) -> Result<Speech, ProviderError> {
        let mut pcm = Vec::new();
        let rate = self
            .speak_stream(config, route, text, paid, |piece, _| {
                pcm.extend_from_slice(piece)
            })
            .await?;
        Ok(Speech { pcm, rate })
    }

    async fn speak_stream(
        &self,
        config: &Config,
        route: &TtsRoute,
        text: &str,
        paid: bool,
        on_pcm: impl FnMut(&[i16], u32),
    ) -> Result<u32, ProviderError> {
        match config.providers.get(&route.provider) {
            Some(Provider::Openai(_)) | None => {
                let ep = if paid {
                    self.paid_endpoint(&route.provider, &route.model)?
                } else {
                    self.endpoint(&route.provider)?
                };
                providers::speak_stream(&self.http, ep, route, text, on_pcm).await
            }
            Some(engine) => {
                speech::speak_stream(self.engines(config), engine, route, text, on_pcm).await
            }
        }
    }

    pub(crate) fn engines<'a>(&'a self, config: &'a Config) -> speech::Ctx<'a> {
        speech::Ctx {
            http: &self.http,
            config,
        }
    }

    /// The canned reply, from memory, from disk, or synthesized and saved.
    pub async fn phrase(&self, phrase: Phrase) -> Result<Reply, PhraseError> {
        let (cell, text) = match phrase {
            Phrase::Error => (&self.error_phrase, &self.config.assistant.error_phrase),
            Phrase::NoBalance => (
                &self.no_balance_phrase,
                &self.config.assistant.no_balance_phrase,
            ),
        };
        cell.get_or_try_init(|| self.load_or_record(phrase.file_stem(), text))
            .await
            .cloned()
    }

    async fn load_or_record(&self, stem: &str, text: &str) -> Result<Reply, PhraseError> {
        let dir = PathBuf::from(&self.config.assistant.phrases_dir);
        let audio_path = dir.join(format!("{stem}.ogg"));
        let text_path = dir.join(format!("{stem}.txt"));
        let saved_text = tokio::fs::read_to_string(&text_path).await.ok();
        if saved_text.as_deref() == Some(text)
            && let Ok(audio) = tokio::fs::read(&audio_path).await
        {
            return Ok(Reply {
                text: text.to_owned(),
                audio,
            });
        }
        let audio = self.voice(text).await?.value;
        let save = |path: PathBuf| {
            move |source| PhraseError::Save {
                path: path.display().to_string(),
                source,
            }
        };
        tokio::fs::create_dir_all(&dir)
            .await
            .map_err(save(dir.clone()))?;
        tokio::fs::write(&audio_path, &audio)
            .await
            .map_err(save(audio_path.clone()))?;
        tokio::fs::write(&text_path, text)
            .await
            .map_err(save(text_path.clone()))?;
        Ok(Reply {
            text: text.to_owned(),
            audio,
        })
    }

    /// Opens a connection to the first model's provider, so a question does
    /// not wait for a TLS handshake. Any answer will do, so no key is sent.
    pub async fn warm_up(&self) -> reqwest::Result<()> {
        let Some(provider) = self
            .config
            .llm
            .first()
            .and_then(|r| self.config.providers.get(&r.provider))
            .and_then(Provider::openai)
        else {
            return Ok(());
        };
        self.http
            .head(&provider.base_url)
            .timeout(WARM_UP_TIMEOUT)
            .send()
            .await
            .map(drop)
    }

    /// Queries every provider that reports its balance and remembers the result.
    pub async fn refresh_balances(&self) -> Vec<(String, Result<f64, ProviderError>)> {
        let mut results = Vec::new();
        for (name, provider) in &self.config.providers {
            if !provider.openai().is_some_and(|p| p.balance_check) {
                continue;
            }
            let result = match self.endpoint(name) {
                Ok(ep) => providers::balance(&self.http, ep).await,
                Err(err) => Err(err),
            };
            if let Ok(left) = result {
                self.balances().insert(name.clone(), left);
            }
            results.push((name.clone(), result));
        }
        results
    }

    /// Like [`Self::endpoint`], but refuses paid models of a provider whose
    /// balance is known to be exhausted, so they cost no round trip.
    fn paid_endpoint(&self, provider: &str, model: &str) -> Result<Endpoint<'_>, ProviderError> {
        let free = model.ends_with(":free");
        let broke = self
            .balances()
            .get(provider)
            .is_some_and(|left| *left <= 0.0);
        if broke && !free {
            return Err(ProviderError::NoCredits);
        }
        self.endpoint(provider)
    }

    fn endpoint(&self, provider: &str) -> Result<Endpoint<'_>, ProviderError> {
        let missing = || ProviderError::Transport(format!("provider {provider} is not configured"));
        let p = self
            .config
            .providers
            .get(provider)
            .and_then(Provider::openai)
            .ok_or_else(missing)?;
        let key = self.keys.get(provider).ok_or_else(missing)?;
        Ok(Endpoint {
            base_url: &p.base_url,
            key,
        })
    }

    fn moment(&self) -> Moment {
        let now = self.local_now();
        let local_secs = now.timestamp().as_second() + i64::from(now.offset().seconds());
        Moment {
            local_day: local_secs.div_euclid(SECONDS_PER_DAY),
            weekday: usize::from(now.weekday().to_monday_zero_offset().unsigned_abs()),
            conversation_seed: self.conversation_seed.load(Ordering::Relaxed),
        }
    }

    fn local_now(&self) -> jiff::ZonedDateTime {
        let now = jiff::Timestamp::now();
        now.in_tz(&self.config.timezone)
            .unwrap_or_else(|_| now.to_zoned_datetime(jiff::tz::TimeZone::UTC))
    }

    fn dialog(&self) -> std::sync::MutexGuard<'_, Dialog> {
        self.dialog.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn balances(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, f64>> {
        self.balances.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn say(to: &mpsc::UnboundedSender<String>, said: &mut Vec<String>, sentence: &str) {
    let sentence = speakable(sentence);
    if !sentence.is_empty() {
        let _ = to.send(sentence.clone());
        said.push(sentence);
    }
}

fn thought(said: Vec<String>, cut: Option<ProviderError>, used: &Mutex<Vec<String>>) -> Thought {
    Thought {
        text: said.join(" "),
        cut,
        tools: lock(used).clone(),
    }
}

fn rand_serial() -> u32 {
    uuid::Uuid::new_v4().as_u128() as u32
}

fn random_u64() -> u64 {
    uuid::Uuid::new_v4().as_u128() as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Assistant, OpenAiProvider};
    use crate::fallback::Attempt;
    use serde_json::json;
    use wiremock::matchers::{body_string_contains, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn phrases_dir() -> String {
        std::env::temp_dir()
            .join(format!("stationd-phrases-{}", uuid::Uuid::new_v4()))
            .display()
            .to_string()
    }

    pub(super) fn config(server: &MockServer) -> Config {
        let provider = |p: &str| {
            Provider::Openai(OpenAiProvider {
                base_url: format!("{}/{p}", server.uri()),
                key_file: String::new(),
                balance_check: p == "paid",
            })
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
                name: "main".into(),
                provider: "paid".into(),
                model: "tts:free".into(),
                voice: "v".into(),
                language: None,
                pcm_rate: 24_000,
                timeout_ms: 2_000,
                speed: None,
                instructions: None,
            }],
            voice_policy: None,
            local_asr: None,
            tool_timeout_ms: 3_000,
            plugins: BTreeMap::new(),
            assistant: Assistant {
                system_prompt: "Будь краток.".into(),
                error_phrase: "Не получилось.".into(),
                no_balance_phrase: "Нет денег.".into(),
                phrases_dir: phrases_dir(),
                history_turns: 4,
                history_ttl_s: 300,
            },
            ui: None,
            dir: Default::default(),
        }
    }

    pub(super) fn brain_with(config: Config) -> Brain {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let keys = [("free", "k1"), ("paid", "k2")]
            .map(|(p, k)| (p.to_owned(), Secret::new(k)))
            .into();
        Brain::new(config, keys, providers::http_client().unwrap())
    }

    fn brain(server: &MockServer) -> Brain {
        brain_with(config(server))
    }

    fn completion(text: &str) -> ResponseTemplate {
        ResponseTemplate::new(200)
            .set_body_json(json!({"choices": [{"message": {"content": text}}]}))
    }

    async fn think(b: &Brain, user: &str) -> (Vec<String>, Result<Success<Thought>, ChainError>) {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let result = b.think(user, &tx).await;
        drop(tx);
        let mut said = Vec::new();
        while let Some(sentence) = rx.recv().await {
            said.push(sentence);
        }
        (said, result)
    }

    fn event_stream(events: &[serde_json::Value]) -> ResponseTemplate {
        let body: String = events
            .iter()
            .map(|e| {
                format!(
                    "data: {e}

"
                )
            })
            .collect();
        ResponseTemplate::new(200).set_body_raw(body, "text/event-stream")
    }

    fn delta(text: &str) -> serde_json::Value {
        json!({"choices": [{"delta": {"content": text}}]})
    }

    #[tokio::test]
    async fn warm_up_touches_the_first_model_provider_without_the_key() {
        let server = MockServer::start().await;
        Mock::given(method("HEAD"))
            .respond_with(ResponseTemplate::new(404))
            .expect(1)
            .mount(&server)
            .await;
        brain(&server).warm_up().await.unwrap();
        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests[0].url.path(), "/free");
        assert!(!requests[0].headers.contains_key("authorization"));
    }

    #[tokio::test]
    async fn answer_is_said_sentence_by_sentence_and_kept_when_cut() {
        let server = MockServer::start().await;
        Mock::given(path("/free/chat/completions"))
            .respond_with(event_stream(&[
                delta("Первое предложение **ответа**. "),
                delta("Второе предложение ответа. Треть"),
                json!({"error": {"code": 502, "message": "upstream died"}}),
            ]))
            .mount(&server)
            .await;
        Mock::given(path("/paid/chat/completions"))
            .respond_with(completion("не нужен"))
            .expect(0)
            .mount(&server)
            .await;
        let b = brain(&server);

        let (said, answer) = think(&b, "Вопрос").await;
        let answer = answer.unwrap();
        assert_eq!(
            said,
            ["Первое предложение ответа.", "Второе предложение ответа."]
        );
        assert_eq!(answer.route, "llm free/llm");
        assert_eq!(answer.value.text, said.join(" "));
        assert!(matches!(
            answer.value.cut,
            Some(ProviderError::Status { status: 502, .. })
        ));
        let history = b.dialog().messages("s".into(), "x", Instant::now());
        assert_eq!(history[2].content, answer.value.text);
    }

    fn tool_call(name: &str, arguments: &str) -> serde_json::Value {
        json!({"choices": [{"delta": {"tool_calls": [
            {"index": 0, "id": "call_1", "type": "function",
             "function": {"name": name, "arguments": arguments}}
        ]}}]})
    }

    /// A brain whose news feed is `server`'s `/rss`.
    fn brain_with_news(server: &MockServer, timeout_ms: u64) -> Brain {
        let mut cfg = config(server);
        cfg.tool_timeout_ms = timeout_ms;
        cfg.plugins = serde_json::from_value(json!({"news": {"connections": {"rss":
            {"type": "rss", "feeds": [format!("{}/rss", server.uri())]}}}}))
        .unwrap();
        brain_with(cfg)
    }

    const FEED: &str = "<rss><channel><title>ТАСС</title>                        <item><title>Снег в Москве</title></item></channel></rss>";

    /// The model asks for a tool first and answers once it has the result.
    async fn mount_two_rounds(server: &MockServer, provider: &str, answer: &str) {
        Mock::given(path(format!("/{provider}/chat/completions")))
            .and(body_string_contains("\"role\":\"tool\""))
            .respond_with(event_stream(&[delta(answer)]))
            .with_priority(1)
            .mount(server)
            .await;
        Mock::given(path(format!("/{provider}/chat/completions")))
            .respond_with(event_stream(&[tool_call("get_news", "{}")]))
            .with_priority(2)
            .mount(server)
            .await;
    }

    async fn llm_bodies(server: &MockServer) -> Vec<String> {
        server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|r| r.url.path().ends_with("chat/completions"))
            .map(|r| String::from_utf8_lossy(&r.body).into_owned())
            .collect()
    }

    #[tokio::test]
    async fn tool_result_goes_back_to_the_model() {
        let server = MockServer::start().await;
        mount_two_rounds(&server, "free", "В Москве снег.").await;
        Mock::given(path("/rss"))
            .respond_with(ResponseTemplate::new(200).set_body_string(FEED))
            .expect(1)
            .mount(&server)
            .await;
        let b = brain_with_news(&server, 2_000);

        let (said, answer) = think(&b, "Что в новостях").await;
        let answer = answer.unwrap();
        assert_eq!(said, ["В Москве снег."]);
        assert_eq!(answer.value.tools.len(), 1);
        assert!(answer.value.tools[0].starts_with("get_news"));
        let bodies = llm_bodies(&server).await;
        assert_eq!(bodies.len(), 2);
        assert!(bodies[0].contains("\"tools\""));
        assert!(bodies[1].contains("Снег в Москве"), "{}", bodies[1]);
        let history = b.dialog().messages("s".into(), "x", Instant::now());
        assert_eq!(history.len(), 4, "tool turns are not remembered");
    }

    #[tokio::test]
    async fn slow_tool_times_out_and_the_model_still_answers() {
        let server = MockServer::start().await;
        mount_two_rounds(&server, "free", "Новости не загрузились.").await;
        Mock::given(path("/rss"))
            .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(2)))
            .mount(&server)
            .await;
        let b = brain_with_news(&server, 100);

        let (said, answer) = think(&b, "Что в новостях").await;
        assert!(answer.is_ok());
        assert_eq!(said, ["Новости не загрузились."]);
        assert!(llm_bodies(&server).await[1].contains("timed out"));
    }

    #[tokio::test]
    async fn fallback_model_reuses_tool_results() {
        let server = MockServer::start().await;
        Mock::given(path("/free/chat/completions"))
            .and(body_string_contains("\"role\":\"tool\""))
            .respond_with(ResponseTemplate::new(500))
            .with_priority(1)
            .mount(&server)
            .await;
        Mock::given(path("/free/chat/completions"))
            .respond_with(event_stream(&[tool_call("get_news", "{}")]))
            .with_priority(2)
            .mount(&server)
            .await;
        Mock::given(path("/paid/chat/completions"))
            .and(body_string_contains("\"role\":\"tool\""))
            .respond_with(completion("Готово."))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(path("/rss"))
            .respond_with(ResponseTemplate::new(200).set_body_string(FEED))
            .expect(1)
            .mount(&server)
            .await;
        let b = brain_with_news(&server, 2_000);

        let (said, answer) = think(&b, "Включи свет").await;
        assert_eq!(said, ["Готово."]);
        assert_eq!(answer.unwrap().route, "llm paid/llm");
    }

    #[tokio::test]
    async fn last_round_offers_no_tools_so_the_model_answers() {
        let server = MockServer::start().await;
        Mock::given(path("/free/chat/completions"))
            .and(body_string_contains("\"tools\""))
            .respond_with(event_stream(&[tool_call("get_news", "{}")]))
            .with_priority(1)
            .mount(&server)
            .await;
        Mock::given(path("/free/chat/completions"))
            .respond_with(completion("Не успела всё сделать."))
            .with_priority(2)
            .mount(&server)
            .await;
        Mock::given(path("/rss"))
            .respond_with(ResponseTemplate::new(200).set_body_string(FEED))
            .mount(&server)
            .await;
        let b = brain_with_news(&server, 2_000);

        let (said, answer) = think(&b, "Включи везде свет").await;
        assert_eq!(said, ["Не успела всё сделать."]);
        assert_eq!(answer.unwrap().route, "llm free/llm");
        let bodies = llm_bodies(&server).await;
        assert_eq!(bodies.len(), MAX_TOOL_ROUNDS + 1);
        assert!(!bodies[MAX_TOOL_ROUNDS].contains("\"tools\""));
    }

    #[tokio::test]
    async fn without_skills_no_tools_are_offered() {
        let server = MockServer::start().await;
        Mock::given(path("/free/chat/completions"))
            .respond_with(completion("Ответ."))
            .mount(&server)
            .await;
        let b = brain(&server);
        think(&b, "Вопрос").await.1.unwrap();
        assert!(!llm_bodies(&server).await[0].contains("\"tools\""));
    }

    pub(super) fn speech() -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_bytes(vec![0u8; 480])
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
            .respond_with(speech())
            .mount(&server)
            .await;
        let b = brain(&server);

        let heard = b.transcribe(b"ogg").await.unwrap();
        assert_eq!(heard.value, "Привет");
        let (said, answer) = think(&b, &heard.value).await;
        let answer = answer.unwrap();
        assert_eq!(said, ["Здравствуй!"]);
        assert_eq!(answer.value.text, "Здравствуй!");
        assert_eq!(answer.route, "llm paid/llm");
        assert_eq!(answer.failures[0].route, "llm free/llm");
        let audio = b.voice(&answer.value.text).await.unwrap().value;
        assert_eq!(&audio[..4], b"OggS");

        server.reset().await;
        Mock::given(path("/paid/chat/completions"))
            .and(body_string_contains("Здравствуй!"))
            .respond_with(completion("Второй ответ"))
            .expect(1)
            .mount(&server)
            .await;
        assert_eq!(think(&b, "Ещё").await.1.unwrap().value.text, "Второй ответ");
    }

    #[tokio::test]
    async fn failed_turns_are_not_remembered() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(500))
            .mount(&server)
            .await;
        let b = brain(&server);
        let err = think(&b, "Вопрос").await.1.unwrap_err();
        assert_eq!(err.0.len(), 2);
        assert_eq!(
            b.dialog().messages("s".into(), "x", Instant::now()).len(),
            2
        );
    }

    #[tokio::test]
    async fn exhausted_balance_skips_paid_models_only() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/paid/credits"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": {"total_credits": 5.0, "total_usage": 5.0}
            })))
            .mount(&server)
            .await;
        Mock::given(path("/paid/audio/speech"))
            .respond_with(speech())
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(path("/paid/audio/transcriptions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"text": "x"})))
            .expect(0)
            .mount(&server)
            .await;
        let b = brain(&server);
        let balances = b.refresh_balances().await;
        assert_eq!(balances.len(), 1, "only providers with balance_check");
        assert_eq!(balances[0].1, Ok(0.0));

        let err = b.transcribe(b"ogg").await.unwrap_err();
        assert_eq!(err.0[0].error, ProviderError::NoCredits);
        assert_eq!(Phrase::for_failure(&err), Phrase::NoBalance);
        assert!(b.voice("free model still works").await.is_ok());
    }

    #[tokio::test]
    async fn voice_policy_picks_the_preferred_voice() {
        let server = MockServer::start().await;
        Mock::given(path("/paid/audio/speech"))
            .and(body_string_contains("\"voice\":\"second\""))
            .respond_with(speech())
            .expect(1)
            .mount(&server)
            .await;
        let mut cfg = config(&server);
        let first = cfg.tts[0].clone();
        cfg.tts.push(TtsRoute {
            name: "alt".into(),
            voice: "second".into(),
            ..first
        });
        cfg.voice_policy = Some(voices::VoicePolicy::Fixed {
            voice: "alt".into(),
        });
        let voiced = brain_with(cfg).voice("x").await.unwrap();
        assert_eq!(voiced.route, "tts alt");
        assert!(voiced.failures.is_empty());
    }

    #[test]
    fn other_failures_get_the_generic_phrase() {
        let err = ChainError(vec![Attempt {
            route: "r".into(),
            error: ProviderError::Timeout,
        }]);
        assert_eq!(Phrase::for_failure(&err), Phrase::Error);
    }

    #[tokio::test]
    async fn phrases_are_recorded_once_and_survive_restart() {
        let server = MockServer::start().await;
        Mock::given(path("/paid/audio/speech"))
            .and(body_string_contains("Нет денег."))
            .respond_with(speech())
            .expect(1)
            .mount(&server)
            .await;
        let cfg = config(&server);
        let first = brain_with(cfg.clone());
        let recorded = first.phrase(Phrase::NoBalance).await.unwrap();
        assert_eq!(first.phrase(Phrase::NoBalance).await.unwrap(), recorded);

        server.reset().await;
        let restarted = brain_with(cfg.clone());
        assert_eq!(
            restarted.phrase(Phrase::NoBalance).await.unwrap(),
            recorded,
            "loaded from disk without the network"
        );
        std::fs::remove_dir_all(&cfg.assistant.phrases_dir).unwrap();
    }

    #[tokio::test]
    async fn changed_phrase_text_is_recorded_again() {
        let server = MockServer::start().await;
        Mock::given(path("/paid/audio/speech"))
            .respond_with(speech())
            .expect(2)
            .mount(&server)
            .await;
        let mut cfg = config(&server);
        brain_with(cfg.clone()).phrase(Phrase::Error).await.unwrap();
        cfg.assistant.error_phrase = "Другая фраза.".into();
        let reply = brain_with(cfg.clone()).phrase(Phrase::Error).await.unwrap();
        assert_eq!(reply.text, "Другая фраза.");
        std::fs::remove_dir_all(&cfg.assistant.phrases_dir).unwrap();
    }

    #[tokio::test]
    async fn self_hosted_engines_share_chains_with_openai_routes() {
        let server = MockServer::start().await;
        Mock::given(path("/paid/audio/transcriptions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"text": "облако"})))
            .expect(0)
            .mount(&server)
            .await;
        let (wyoming, _seen) = crate::speech::wyoming::fake::serve().await;
        let closed = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let dead = closed.local_addr().unwrap().to_string();
        drop(closed);
        let mut cfg = config(&server);
        for (name, address) in [("dead", dead), ("wy", wyoming)] {
            cfg.providers.insert(
                name.into(),
                Provider::Wyoming(crate::config::WyomingProvider { address }),
            );
        }
        let local = |provider: &str| SttRoute {
            provider: provider.into(),
            model: String::new(),
            language: Some("ru".into()),
            timeout_ms: 300,
        };
        cfg.stt.splice(0..0, [local("dead"), local("wy")]);
        let piper = TtsRoute {
            name: "piper".into(),
            provider: "wy".into(),
            model: String::new(),
            voice: "ru_RU-irina".into(),
            language: None,
            ..cfg.tts[0].clone()
        };
        cfg.tts.insert(0, piper);
        cfg.validate().unwrap();
        let b = brain_with(cfg);

        let heard = b.transcribe(crate::speech::TEST_CLIP).await.unwrap();
        assert!(heard.value.ends_with("samples"), "{}", heard.value);
        assert_eq!(heard.route, "stt wy/");
        assert_eq!(heard.failures[0].route, "stt dead/");
        let voiced = b.voice("Привет").await.unwrap();
        assert_eq!(voiced.route, "tts piper");
        assert_eq!(&voiced.value[..4], b"OggS");
    }
}
