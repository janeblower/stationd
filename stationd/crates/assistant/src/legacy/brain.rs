//! The STT → LLM → TTS cascade behind every voice request.

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use futures_util::future::join_all;
use reqwest::Client;
use tokio::sync::{Notify, OnceCell, mpsc};

use tokio::time::Instant;

use crate::dialog::{Dialog, speakable, system_prompt, time_note};
use crate::legacy::config::{
    AliceProvider, Config, LlmRoute, Provider, Secret, SttRoute, TtsRoute,
};
use crate::legacy::fillers::Store;
use crate::legacy::router::{Backend, Decision, Route, Router, Rule, Rules, decisions_url};
use crate::legacy::voice_features::{Style, Tracker};
use crate::legacy::voices::{self, Moment};
use crate::sentences::Splitter;
use stationd_cloud::legacy::alice::{self, Alice, Step, Verdict};
use stationd_cloud::legacy::runtime::Native;
use stationd_cloud::proto::Directive;
use stationd_core::legacy::schedule::Schedule;
use stationd_core::legacy::{Category, ProviderError, Speaker};
use stationd_helpers::audio::encode_ogg_opus;
use stationd_helpers::legacy::convert::Speech;
use stationd_providers::legacy::fallback::{self, ChainError, Cooldowns, Success};
use stationd_providers::legacy::local_asr::{self, Heard};
use stationd_providers::legacy::providers::{
    self, Answer, ChatMessage, Completion, Endpoint, FunctionCall, Role, ToolCall,
};
use stationd_providers::legacy::speech;
use stationd_skills::legacy::night::{Night, quieter};
use stationd_skills::legacy::{Health, Skills, search};

mod fill;
mod listen;
#[cfg(test)]
mod route_tests;
mod stream;

use fill::Mouth;

pub use stream::Piece;

const SECONDS_PER_DAY: i64 = 86_400;
/// Tool rounds per answer: find a device, then switch it, then speak.
const MAX_TOOL_ROUNDS: usize = 3;
const TOOL_LOG_CHARS: usize = 160;
const WARM_UP_TIMEOUT: Duration = Duration::from_secs(5);
/// A wake word check takes about 0.45 s, 0.3 s of it the clip's tail;
/// it is tried twice, and the ring waits for it.
const WAKE_CHECK_WITHIN: Duration = Duration::from_millis(1500);
/// Below this share of free-model requests left, the router puts free
/// decision models last.
const FREE_LOW: f64 = 0.1;
/// A decision model given less than this would only time out.
const MIN_DECISION_TIME: Duration = Duration::from_millis(30);
/// Said when the model twice claims an action without calling a tool.
const NOT_DONE: &str = "Не получилось это сделать.";
/// Said instead of a second model round once every call settled.
const DONE: &str = "Готово.";
/// Tools whose `ok` result leaves the model nothing to tell, so the turn ends
/// without paying for another round.
const SETTLING_TOOLS: [&str; 1] = ["ha_call"];
const CLAIM_CORRECTION: &str = "Ты сообщила о действии, но не вызвала инструмент, поэтому \
                                ничего не сделано. Вызови нужный инструмент сейчас или \
                                честно скажи, что сделать это не можешь.";

/// A canned reply, synthesized once and kept on disk so it plays even when
/// every provider is down.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phrase {
    Error,
    NoBalance,
    /// Said when the Wi-Fi setup network comes up: recorded while the
    /// network still works.
    NoWifi,
}

const NO_WIFI_PHRASE: &str =
    "Нет сети. Подключитесь к точке Station setup, чтобы настроить вай-фай.";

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
            Self::NoWifi => "no_wifi",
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
    /// Tokens of every round, when the provider reports them.
    pub tokens: Option<providers::Usage>,
}

pub struct Brain {
    config: Config,
    /// The `yandex` session, for the Alice providers.
    native: Native,
    keys: BTreeMap<String, Secret>,
    http: Client,
    skills: Skills,
    cooldowns: Cooldowns,
    dialog: Mutex<Dialog>,
    balances: Mutex<BTreeMap<String, f64>>,
    /// Key or subscription limits by provider, as last polled.
    limits: Mutex<BTreeMap<String, serde_json::Value>>,
    rules: Rules,
    player_rules: Rules,
    conversation_seed: AtomicU64,
    error_phrase: OnceCell<Reply>,
    no_balance_phrase: OnceCell<Reply>,
    no_wifi_phrase: OnceCell<Reply>,
    fillers: Store,
    /// One filler maker at a time.
    filler_gate: tokio::sync::Mutex<()>,
    filler_wake: Notify,
    making: Mutex<fill::Making>,
    /// The user's voice: medians of normal speech and the last utterances.
    heard: Tracker,
    /// The offline recognizer's command words, read at the first scored phrase.
    commands: std::sync::OnceLock<HashSet<String>>,
}

/// A phrase and its speech, Ogg/Opus.
#[derive(Debug, Clone, PartialEq)]
pub struct Reply {
    pub text: String,
    pub audio: Vec<u8>,
}

impl Brain {
    pub fn new(config: Config, keys: BTreeMap<String, Secret>, http: Client) -> Self {
        let dialog = Dialog::new(
            config.assistant.history_turns,
            Duration::from_secs(config.assistant.history_ttl_s),
        );
        let mut skills = Skills::new(
            &config.plugins,
            Duration::from_millis(config.tool_timeout_ms),
            &http,
            &config.dir,
        );
        skills.online = online_search(&config, &keys, &skills);
        skills.alice = config.alice().map(|a| Alice {
            settings: a.clone(),
            native: Native::default(),
        });
        let rules = Rules::new(config.router.as_ref().map_or(&[][..], |r| &r.rules));
        Self {
            fillers: Store::new(config.dir.join("fillers")),
            filler_gate: tokio::sync::Mutex::new(()),
            filler_wake: Notify::new(),
            making: Mutex::new(fill::Making::default()),
            heard: Tracker::load(config.dir.join("voice_baseline.json")),
            skills,
            rules,
            player_rules: Rules::new(&crate::legacy::router::player_rules()),
            limits: Mutex::new(BTreeMap::new()),
            config,
            native: Native::default(),
            keys,
            http,
            cooldowns: Cooldowns::default(),
            dialog: Mutex::new(dialog),
            balances: Mutex::new(BTreeMap::new()),
            conversation_seed: AtomicU64::new(random_u64()),
            error_phrase: OnceCell::new(),
            no_balance_phrase: OnceCell::new(),
            no_wifi_phrase: OnceCell::new(),
            commands: std::sync::OnceLock::new(),
        }
    }

    /// Recognizes `audio` as it comes on the first STT route alone, sure
    /// or not, silence as no words: the wake word asr-golos is asked to
    /// confirm.
    pub async fn hear_first(
        &self,
        audio: mpsc::UnboundedReceiver<Arc<[i16]>>,
    ) -> Result<String, String> {
        let route = self.config.stt.first().ok_or("no stt route")?;
        let Some(Provider::Websocket(p)) = self.config.providers.get(&route.provider) else {
            return Err("the first stt route is no websocket".into());
        };
        if !speech::websocket::streams(p, stationd_core::legacy::SAMPLE_RATE) {
            return Err("the first stt route does not stream".into());
        }
        speech::websocket::transcribe_check(p, audio, WAKE_CHECK_WITHIN)
            .await
            .map(|t| t.text)
            .map_err(|e| e.to_string())
    }

    /// Recognizes `ogg` along the STT chain. `live`, from
    /// [`Self::listen_live`], stands for the first route. Also returns the
    /// phrase of a route that scores it, as asr-golos does.
    ///
    /// A scored phrase below the `local_asr` thresholds is passed over: the
    /// next routes get it as their hint, and it is the answer only when they
    /// all fail.
    pub async fn transcribe(
        &self,
        ogg: &[u8],
        mut live: Option<speech::Live>,
    ) -> (
        Result<Success<providers::Transcript>, ChainError>,
        Option<Heard>,
    ) {
        let scored: Mutex<Option<(&SttRoute, providers::Transcript)>> = Mutex::new(None);
        let result = fallback::run(&self.config.stt, stt_label, &self.cooldowns, |route| {
            let live = live.take_if(|_| std::ptr::eq(route, &self.config.stt[0]));
            let scored = &scored;
            async move {
                let unsure = lock(scored).as_ref().map(|(_, t)| t.text.clone());
                let hint = unsure.as_deref();
                let heard = match live {
                    Some(live) => live.result(route).await?,
                    None => self.hear(&self.config, route, ogg, hint).await?,
                };
                let Some(score) = heard.score else {
                    return Ok(heard);
                };
                let trusted = self.trusts(&heard.text, score);
                *lock(scored) = Some((route, heard.clone()));
                if trusted {
                    return Ok(heard);
                }
                Err(ProviderError::BadResponse(format!(
                    "local phrase [{}] score {score:.3} not used",
                    heard.text
                )))
            }
        })
        .await;
        let scored = scored.into_inner().unwrap_or_else(PoisonError::into_inner);
        let local = scored.as_ref().map(|(_, t)| Heard {
            text: t.text.clone(),
            score: t.score,
        });
        let label = |route: &SttRoute, score: Option<f64>| {
            let score = score.unwrap_or_default();
            format!("{} {}, score {score:.3}", local_asr::ROUTE, route.provider)
        };
        let result = match (result, scored) {
            (Ok(mut ok), Some((route, _))) if ok.route == stt_label(route) => {
                ok.route = label(route, ok.value.score);
                Ok(ok)
            }
            (Err(ChainError(failures)), Some((route, heard))) => Ok(Success {
                route: format!("unsure {}", label(route, heard.score)),
                value: heard,
                failures,
            }),
            (result, _) => result,
        };
        (result, local)
    }

    /// Whether a scored phrase is sure enough to skip the next routes.
    fn trusts(&self, text: &str, score: f64) -> bool {
        let settings = self.config.local_asr.clone().unwrap_or_default();
        let commands = self.commands.get_or_init(|| {
            std::fs::read_to_string(&settings.command_words)
                .map(|words| local_asr::command_words(&words))
                .unwrap_or_else(|err| {
                    stationd_helpers::journal::log(format_args!(
                        "command words {}: {err}",
                        settings.command_words
                    ));
                    HashSet::new()
                })
        });
        let heard = Heard {
            text: text.to_owned(),
            score: Some(score),
        };
        let thresholds = (settings.golos_min_score, settings.golos_command_min_score);
        local_asr::accepts(&heard, thresholds, commands)
    }

    /// Gives the Alice providers the native session.
    pub fn with_native(mut self, native: Native) -> Self {
        self.native = native;
        if let Some(alice) = &mut self.skills.alice {
            alice.native = self.native.clone();
        }
        self
    }

    fn alice(&self, settings: &AliceProvider) -> Alice {
        Alice {
            settings: settings.clone(),
            native: self.native.clone(),
        }
    }

    /// Offers the tools that act on the speaker.
    pub fn with_speaker(mut self, speaker: Arc<dyn Speaker>, schedule: Arc<Schedule>) -> Self {
        self.skills.speaker = Some(speaker);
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
    pub fn tts_gain(&self) -> f32 {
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

    /// The speaker's player for the tools answering the next request.
    pub fn set_player(&self, player: Option<stationd_core::legacy::device::Player>) {
        if let (Some(schedule), Some(p)) = (&self.skills.schedule, &player) {
            schedule.observe(p);
        }
        *stationd_skills::legacy::lock(&self.skills.local.player) = player;
    }

    /// An MCP connection's client and each MCP connection's listed tools.
    pub fn mcp(&self, id: &str) -> Option<Arc<stationd_skills::mcp::Client>> {
        self.skills.mcp(id)
    }

    pub fn mcp_tools(&self) -> BTreeMap<String, Option<Vec<stationd_skills::mcp::Tool>>> {
        self.skills.mcp_tools()
    }

    /// Home Assistant scripts that could become tools.
    pub async fn ha_scripts(&self) -> anyhow::Result<Vec<stationd_skills::legacy::scripts::Found>> {
        self.skills.ha_scripts().await
    }

    /// A sandbox host for trying a `rhai` tool from the panel: the speaker
    /// is left alone.
    pub fn rhai_test_host(
        &self,
        package: &str,
        uses: &[String],
        apis: &BTreeMap<String, stationd_helpers::legacy::web::Api>,
    ) -> stationd_skills::legacy::rhai_tool::Host {
        self.skills.rhai_host(package, uses, apis, true)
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
        self.think_as(user, None, &Style::default(), sentences)
            .await
    }

    /// Like [`Self::think`], along the route the router picked: a rule may
    /// answer without the model, a route narrows the tools and may run one
    /// before the model.
    pub async fn think_as(
        &self,
        user: &str,
        decision: Option<&Decision>,
        style: &Style,
        sentences: &mpsc::UnboundedSender<String>,
    ) -> Result<Success<Thought>, ChainError> {
        let used = Mutex::new(Vec::new());
        self.skills
            .local
            .whisper_once
            .store(false, std::sync::atomic::Ordering::Relaxed);
        for rule in decision.map_or(&[][..], |d| &d.rules) {
            if let Some(done) = self.direct(user, rule, sentences, &used).await {
                return Ok(done);
            }
        }
        // A whisper is not interrupted by a filler in the normal voice.
        let mouth = Mouth::new(sentences, self.whispering(style));
        let first = decision.map_or(self.alice_first(), |d| d.route == ALICE_ROUTE);
        let rerouted;
        let mut decision = decision;
        if let Some((p, route)) = self.alice_first_model().filter(|_| first) {
            match self.alice_answer(&p, route, user, &mouth, &used).await {
                Ok(done) => return Ok(done),
                Err(err) => {
                    rerouted = self.decide(user).await;
                    let routed = rerouted
                        .as_ref()
                        .map(|d| format!("; route {} by {}", d.route, d.by))
                        .unwrap_or_default();
                    lock(&used).push(format!("{err}{routed}"));
                    decision = rerouted.as_ref();
                }
            }
        }
        let merged;
        let route = match (decision.filter(|d| !d.fallback), self.router()) {
            (Some(d), Some(router)) if !d.blend.is_empty() => {
                merged = router.merged(&d.blend);
                Some(&merged)
            }
            (Some(d), Some(router)) => router.routes.get(&d.route),
            _ => None,
        };
        let mut alice_tried = first;
        if !first
            && route.is_some_and(|r| r.alice_first)
            && let Some((p, llm)) = self.alice_model()
        {
            alice_tried = true;
            match self.alice_answer(&p, &llm, user, &mouth, &used).await {
                Ok(done) => return Ok(done),
                Err(err) => lock(&used).push(err.to_string()),
            }
        }
        if let Some(category) = route.and_then(|r| r.filler) {
            mouth.fill(self, category);
        }
        let answering = self.answer(user, route, &style.hints, &mouth, &used, alice_tried);
        let silence = || {
            mouth.fill(self, Category::Generic);
        };
        let (mut answer, steps) = fill::watched(answering, self.watchdog(), silence).await?;
        if let Some(filler) = mouth.filler() {
            answer.value.text = format!("{filler} {}", answer.value.text);
        }
        self.dialog()
            .remember(user, &steps, &answer.value.text, Instant::now());
        Ok(answer)
    }

    /// The model's answer along `route`, and the turn's steps for the history.
    async fn answer(
        &self,
        user: &str,
        route: Option<&Route>,
        hints: &[&str],
        mouth: &Mouth<'_>,
        used: &Mutex<Vec<String>>,
        alice_tried: bool,
    ) -> Result<(Success<Thought>, Vec<ChatMessage>), ChainError> {
        // A route whose skills offer nothing now gets every tool; one
        // listing no skills gets none.
        let skills = route
            .and_then(|r| r.skills.as_deref())
            .filter(|s| s.is_empty() || self.skills.offers_any(s));
        let (found, mut steps) = match route.and_then(|r| r.call.as_deref()) {
            Some(tool) => self.prefetch(tool, user, used).await,
            None => (None, Vec::new()),
        };
        let base = system_prompt(&self.config.assistant.system_prompt, &self.local_now());
        let system = [base]
            .into_iter()
            .chain(self.skills.prompts_in(skills))
            .chain(found.clone())
            .collect::<Vec<_>>()
            .join(
                "

",
            );
        let (mut messages, session) = {
            let mut dialog = self.dialog();
            if dialog.is_fresh(Instant::now()) {
                self.conversation_seed
                    .store(random_u64(), Ordering::Relaxed);
            }
            let messages = dialog.messages(system, user, Instant::now());
            (messages, dialog.session().to_owned())
        };
        if let Some(last) = messages.last_mut() {
            last.content.push_str(&time_note(&self.local_now()));
            for hint in hints {
                last.content.push_str(&format!(" ({hint})"));
            }
        }
        let turn_start = messages.len();
        // With the result in hand the model only has to answer.
        let tools = match found {
            Some(_) => Vec::new(),
            None => self.skills.definitions_in(skills).await,
        };
        // Shared by every model in the chain, so a fallback model sees the
        // tools already run instead of switching a light twice.
        let transcript = Mutex::new(messages);
        let chain: Vec<LlmRoute> = self
            .config
            .llm
            .iter()
            .filter(|r| !(alice_tried && self.alice_of(r).is_some()))
            .cloned()
            .collect();
        let answer = fallback::run(&chain, label, &self.cooldowns, |route| {
            let (tools, transcript, session) = (&tools, &transcript, &session);
            async move {
                if let Some(p) = self.alice_of(route) {
                    let (thought, steps) = self
                        .alice_turn(&p, user, route.timeout_ms, mouth, used)
                        .await?;
                    let mut t = lock(transcript);
                    t.extend(steps);
                    t.push(ChatMessage::new(Role::Assistant, thought.text.clone()));
                    return Ok(thought);
                }
                let ep = self.paid_endpoint(&route.provider, &route.model)?;
                let mut said = Vec::new();
                // A model taking over sees the tools the one before it ran.
                let mut called = lock(transcript)[turn_start..]
                    .iter()
                    .any(|m| m.role == Role::Tool);
                let mut corrected = false;
                let mut round = 0;
                let mut tokens: Option<providers::Usage> = None;
                while round <= MAX_TOOL_ROUNDS {
                    let messages = lock(transcript).clone();
                    // Without tools the last round has to answer in words.
                    let offered = if round == MAX_TOOL_ROUNDS {
                        &[][..]
                    } else {
                        &tools[..]
                    };
                    // An answer that claims an action no tool did is held back.
                    let guarding = !offered.is_empty() && !called;
                    let mut held: Option<Vec<String>> = None;
                    let mut speak = |sentence: String, said: &mut Vec<String>| {
                        if let Some(held) = held.as_mut() {
                            held.push(sentence);
                        } else if guarding && said.is_empty() && claims_action(&sentence) {
                            held = Some(vec![sentence]);
                        } else {
                            mouth.say(said, &sentence);
                        }
                    };
                    let mut splitter = Splitter::default();
                    let streamed = providers::chat_with_tools(
                        &self.http,
                        ep,
                        route,
                        session,
                        &messages,
                        offered,
                        |p| {
                            for sentence in splitter.push(p) {
                                if let Some(s) = mouth.unrepeated(self, sentence) {
                                    speak(s, &mut said);
                                }
                            }
                        },
                    )
                    .await;
                    let mut done = match streamed {
                        Ok(done) => done,
                        Err(err) if said.is_empty() => return Err(err),
                        Err(err) => return Ok(thought(said, Some(err), used, tokens)),
                    };
                    if let Some(u) = done.usage {
                        tokens = Some(tokens.unwrap_or_default() + u);
                    }
                    // Said now, so it plays while the tools run.
                    if let Some(rest) = splitter.finish()
                        && let Some(s) = mouth.unrepeated(self, rest)
                    {
                        speak(s, &mut said);
                    }
                    if done.cut {
                        lock(used).push(format!("{} cut by max_tokens", label(route)));
                    }
                    if let Some(held) = held {
                        if !done.tool_calls.is_empty() {
                            for sentence in &held {
                                mouth.say(&mut said, sentence);
                            }
                        } else if !corrected {
                            corrected = true;
                            lock(used).push(format!("claimed without a tool: {}", held.join(" ")));
                            let mut t = lock(transcript);
                            t.push(ChatMessage::new(Role::Assistant, held.join(" ")));
                            t.push(ChatMessage::new(Role::User, CLAIM_CORRECTION));
                            continue;
                        } else {
                            lock(used).push(format!("claimed again: {}", held.join(" ")));
                            mouth.say(&mut said, NOT_DONE);
                            break;
                        }
                    }
                    if done.tool_calls.is_empty() || round == MAX_TOOL_ROUNDS {
                        break;
                    }
                    round += 1;
                    called = true;
                    let slow = done.tool_calls.iter().find_map(|c| self.skills.filler(c));
                    // The model sees it said the filler, and does not say it again.
                    if let Some(filler) = slow.and_then(|c| mouth.fill(self, c))
                        && done.text.trim().is_empty()
                    {
                        done.text = filler;
                    }
                    if self.use_tools(done, transcript, used).await {
                        mouth.say(&mut said, DONE);
                        lock(transcript).push(ChatMessage::new(Role::Assistant, DONE));
                        break;
                    }
                }
                if said.is_empty() {
                    return Err(ProviderError::BadResponse("no answer after tools".into()));
                }
                Ok(thought(said, None, used, tokens))
            }
        })
        .await?;
        steps.extend(lock(&transcript).iter().skip(turn_start).cloned());
        Ok((answer, steps))
    }

    /// Picks the route for `text`; `None` while the router is off.
    pub async fn route(&self, text: &str) -> Option<Decision> {
        self.router()?;
        let started = Instant::now();
        let matched = |rules: &Rules, by: &str| {
            let mut matching = rules.matching(text);
            let (n, first) = matching.next()?;
            // Same words, other tools: for when the first one fails.
            let rest = matching
                .map(|(_, r)| r.clone())
                .filter(|r| r.tool.is_some());
            Some((format!("{by} {n}"), first.clone(), rest.collect()))
        };
        let found = crate::legacy::router::volume::rule(text)
            .map(|rule| ("volume".to_owned(), rule, Vec::new()))
            .or_else(|| {
                crate::legacy::router::sleep::rule(text)
                    .map(|rule| ("sleep".to_owned(), rule, Vec::new()))
            })
            .or_else(|| matched(&self.player_rules, "player"))
            .or_else(|| matched(&self.rules, "rule"));
        if let Some((by, first, rest)) = found {
            let rules = match first.tool {
                Some(_) => std::iter::once(first.clone()).chain(rest).collect(),
                None => Vec::new(),
            };
            return Some(Decision {
                route: first.route,
                by,
                confidence: None,
                took: started.elapsed(),
                rules,
                tokens: None,
                fallback: false,
                blend: Vec::new(),
            });
        }
        // Alice picks her own scenario; the router runs only if she hands over.
        if self.alice_first() {
            return Some(Decision {
                route: ALICE_ROUTE.into(),
                by: "alice first".into(),
                fallback: false,
                ..Decision::chat("", started.elapsed())
            });
        }
        self.decide(text).await
    }

    /// The decision models' route for `text`; `None` while the router is off.
    async fn decide(&self, text: &str) -> Option<Decision> {
        let router = self.router()?;
        let started = Instant::now();
        let backends = router.ordered(|p| self.free_low(p));
        if backends.is_empty() {
            return Some(Decision::chat("no rule matched", started.elapsed()));
        }
        // A route whose skills offer nothing now, such as Alice's while she is
        // off, would only get every tool.
        let question = router.question(|r| {
            r.skills
                .as_deref()
                .is_none_or(|s| s.is_empty() || self.skills.offers_any(s))
        });
        let deadline = started + router.timeout();
        let label = |b: &Backend| format!("router {}/{}", b.provider, b.model);
        let chain = fallback::run(&backends, label, &self.cooldowns, |b| {
            let question = &question;
            async move {
                let left = deadline.saturating_duration_since(Instant::now());
                // Not an error that rests the backend: it was never asked.
                if left < MIN_DECISION_TIME {
                    return Err(ProviderError::BadResponse("no time left".into()));
                }
                let missing = || ProviderError::Transport("no decisions endpoint".into());
                let url = self
                    .config
                    .providers
                    .get(&b.provider)
                    .and_then(Provider::openai)
                    .and_then(decisions_url)
                    .ok_or_else(missing)?;
                let key = self.keys.get(&b.provider).ok_or_else(missing)?;
                providers::decide(&self.http, &url, key, &b.model, text, question, left).await
            }
        });
        // A little past the deadline, so a backend that ran out of time is
        // recorded as timed out and rests.
        let decided = tokio::time::timeout(router.timeout() + MIN_DECISION_TIME, chain).await;
        let took = started.elapsed();
        Some(match decided {
            Err(_) => Decision::chat("timeout", took),
            Ok(Err(err)) => Decision::chat(format!("failed: {err}"), took),
            Ok(Ok(s)) => {
                let (answer, tokens) = s.value;
                let decision = match answer {
                    Answer::Refusal => Decision::chat(format!("{} refused", s.route), took),
                    Answer::Choice {
                        route,
                        confidence,
                        probabilities,
                    } if confidence < router.min_confidence
                        || !router.routes.contains_key(&route) =>
                    {
                        match router.blend(confidence, &probabilities) {
                            Some(blend) => Decision {
                                route: blend.join("+"),
                                by: s.route,
                                confidence: Some(confidence),
                                took,
                                rules: Vec::new(),
                                tokens: None,
                                fallback: false,
                                blend,
                            },
                            None => Decision {
                                confidence: Some(confidence),
                                ..Decision::chat(format!("{}: {route} not taken", s.route), took)
                            },
                        }
                    }
                    Answer::Choice {
                        route, confidence, ..
                    } => Decision {
                        route,
                        by: s.route,
                        confidence: Some(confidence),
                        took,
                        rules: Vec::new(),
                        tokens: None,
                        fallback: false,
                        blend: Vec::new(),
                    },
                };
                Decision { tokens, ..decision }
            }
        })
    }

    fn router(&self) -> Option<&Router> {
        self.config.router.as_ref().filter(|r| r.enabled)
    }

    /// Whether `provider` has used up nearly all of today's free requests.
    fn free_low(&self, provider: &str) -> bool {
        let limits = lock(&self.limits);
        let free = limits
            .get(provider)
            .map(|l| &l["free_model_daily_requests"]);
        match free.map(|f| (f["remaining"].as_f64(), f["limit"].as_f64())) {
            Some((Some(left), Some(limit))) if limit > 0.0 => left / limit < FREE_LOW,
            _ => false,
        }
    }

    /// Runs `rule`'s tool and says its answer, without the model. `None`
    /// when the tool is not on offer or fails: the model takes over.
    async fn direct(
        &self,
        user: &str,
        rule: &Rule,
        sentences: &mpsc::UnboundedSender<String>,
        used: &Mutex<Vec<String>>,
    ) -> Option<Success<Thought>> {
        let (tool, text) = (rule.tool.as_deref()?, rule.say.as_deref()?);
        if !self.skills.offers(tool) {
            return None;
        }
        let args = serde_json::Value::Object(rule.args.clone()).to_string();
        let (result, steps) = self.run_logged(tool, args, used).await;
        if is_error(&result) {
            return None;
        }
        let mut said = Vec::new();
        say(sentences, &mut said, text);
        let answer = thought(said, None, used, None);
        self.dialog()
            .remember(user, &steps, &answer.text, Instant::now());
        Some(Success {
            value: answer,
            route: RULE_ROUTE.into(),
            failures: Vec::new(),
        })
    }

    /// Runs `tool` on the user's words; its result, for the system prompt,
    /// unless it failed or is not on offer, and the call for the history.
    async fn prefetch(
        &self,
        tool: &str,
        user: &str,
        used: &Mutex<Vec<String>>,
    ) -> (Option<String>, Vec<ChatMessage>) {
        if !self.skills.offers(tool) {
            return (None, Vec::new());
        }
        let args = serde_json::json!({ "query": user }).to_string();
        let (result, steps) = self.run_logged(tool, args, used).await;
        let found = (!is_error(&result)).then(|| {
            format!(
                "Результат {tool} по запросу пользователя уже получен, ответь по нему \
                 коротко: {result}"
            )
        });
        (found, steps)
    }

    /// The result, and the call with it as history steps.
    async fn run_logged(
        &self,
        tool: &str,
        arguments: String,
        used: &Mutex<Vec<String>>,
    ) -> (String, Vec<ChatMessage>) {
        let call = ToolCall {
            id: "call_0".into(),
            kind: "function".into(),
            function: FunctionCall {
                name: tool.to_owned(),
                arguments,
            },
        };
        let started = Instant::now();
        let result = self.skills.run(&call).await;
        let ms = started.elapsed().as_millis();
        let shown: String = result.chars().take(TOOL_LOG_CHARS).collect();
        lock(used).push(format!(
            "{tool}{} {ms} ms (router): {shown}",
            call.function.arguments
        ));
        let steps = vec![ChatMessage::tool_result(call.id.clone(), result.clone())];
        let steps = [vec![ChatMessage::calling("", vec![call])], steps].concat();
        (result, steps)
    }

    /// Runs the tools the model asked for, all at once, and adds the calls
    /// and their results to the conversation.
    async fn use_tools(
        &self,
        done: Completion,
        transcript: &Mutex<Vec<ChatMessage>>,
        used: &Mutex<Vec<String>>,
    ) -> bool {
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
        let settled = settled(&calls, &results);
        let mut transcript = lock(transcript);
        let replies: Vec<ChatMessage> = calls
            .iter()
            .zip(results)
            .map(|(c, r)| ChatMessage::tool_result(c.id.clone(), r))
            .collect();
        transcript.push(ChatMessage::calling(done.text, calls));
        transcript.extend(replies);
        settled
    }

    /// Synthesizes `text` into a complete Ogg/Opus stream, in the voice the
    /// policy prefers right now.
    pub async fn voice(&self, text: &str) -> Result<Success<Vec<u8>>, ChainError> {
        let policy = self.config.voice_policy.as_ref();
        let routes = voices::ordered(&self.config.tts, policy, self.moment());
        let gain = self.tts_gain();
        let encode = |mut speech: Speech| async move {
            tokio::task::spawn_blocking(move || {
                quieter(&mut speech.pcm, gain);
                encode_ogg_opus(&speech.pcm, speech.rate, rand_serial())
            })
            .await
            .map_err(|e| ProviderError::BadResponse(format!("encoder task: {e}")))?
            .map_err(|e| ProviderError::BadResponse(format!("encode: {e}")))
        };
        if let Some((route, speech)) = self.filler_speech(text)
            && let Ok(ogg) = encode((*speech).clone()).await
        {
            return Ok(Success {
                value: ogg,
                route: format!("filler {}", route.name),
                failures: Vec::new(),
            });
        }
        let label = |r: &&TtsRoute| format!("tts {}", r.name);
        fallback::run(&routes, label, &self.cooldowns, |route| async move {
            encode(self.speak(&self.config, route, text, true).await?).await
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
        hint: Option<&str>,
    ) -> Result<providers::Transcript, ProviderError> {
        match config.providers.get(&route.provider) {
            Some(Provider::Openai(_)) | None => {
                let ep = self.paid_endpoint(&route.provider, &route.model)?;
                providers::transcribe(&self.http, ep, route, ogg.to_vec(), hint).await
            }
            Some(engine) => crate::legacy::speech::transcribe(
                self.engines(config),
                &self.native,
                engine,
                route,
                ogg,
            )
            .await
            .map(Into::into),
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
        let prefixed;
        let text = match &route.prefix {
            Some(prefix) => {
                prefixed = format!("{prefix} {text}");
                prefixed.as_str()
            }
            None => text,
        };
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
                crate::legacy::speech::speak_stream(
                    self.engines(config),
                    &self.native,
                    engine,
                    route,
                    text,
                    on_pcm,
                )
                .await
            }
        }
    }

    /// The enabled Alice provider `route` names.
    fn alice_of(&self, route: &LlmRoute) -> Option<Alice> {
        self.config
            .providers
            .get(&route.provider)
            .and_then(Provider::alice)
            .map(|a| self.alice(a))
    }

    /// Alice and her route when she is the first model of the chain.
    fn alice_first_model(&self) -> Option<(Alice, &LlmRoute)> {
        let route = self.config.llm.first()?;
        Some((self.alice_of(route)?, route))
    }

    /// Alice for a route that asks her first, whether or not she is in the
    /// chain, with her route there or a plain one.
    fn alice_model(&self) -> Option<(Alice, LlmRoute)> {
        let chained = self.config.llm.iter();
        let mut chained = chained.filter_map(|r| Some((self.alice_of(r)?, r.clone())));
        chained.next().or_else(|| {
            let mut providers = self.config.providers.iter();
            providers.find_map(|(name, p)| Some((self.alice(p.alice()?), LlmRoute::alice(name))))
        })
    }

    /// Alice's answer as the turn's, remembered for follow-up questions.
    async fn alice_answer(
        &self,
        p: &Alice,
        route: &LlmRoute,
        user: &str,
        mouth: &Mouth<'_>,
        used: &Mutex<Vec<String>>,
    ) -> Result<Success<Thought>, ProviderError> {
        let (thought, steps) = self
            .alice_turn(p, user, route.timeout_ms, mouth, used)
            .await?;
        self.dialog()
            .remember(user, &steps, &thought.text, Instant::now());
        Ok(Success {
            value: thought,
            route: label(route),
            failures: Vec::new(),
        })
    }

    fn alice_first(&self) -> bool {
        self.alice_first_model().is_some()
    }

    /// Asks Alice and acts on her answer: takes the steps her directives
    /// call for, then says her text. An answer that is not hers to give is an
    /// error that rests no one, so the chain goes on to the next model; once
    /// something is done, a failure is said instead.
    async fn alice_turn(
        &self,
        p: &Alice,
        user: &str,
        timeout_ms: u64,
        mouth: &Mouth<'_>,
        used: &Mutex<Vec<String>>,
    ) -> Result<(Thought, Vec<ChatMessage>), ProviderError> {
        let handed = |why: &str| ProviderError::BadResponse(format!("alice handed over: {why}"));
        let answer =
            alice::ask(p, user, Instant::now() + Duration::from_millis(timeout_ms)).await?;
        let todo = match alice::judge(p, &answer) {
            Verdict::Say { steps } => steps,
            Verdict::HandOver(why) => return Err(handed(&why)),
        };
        let missing = todo.iter().find_map(|s| match s {
            Step::Tool(tool, _) if !self.skills.offers(tool) => Some(tool),
            _ => None,
        });
        if let Some(tool) = missing {
            return Err(handed(&format!("{tool} is not on offer")));
        }
        let mut steps = Vec::new();
        let mut said = Vec::new();
        for (n, step) in todo.iter().enumerate() {
            let (name, done) = match step {
                Step::Tool(tool, args) => {
                    let (result, s) = self.run_logged(tool, args.to_string(), used).await;
                    steps.extend(s);
                    (tool, !is_error(&result))
                }
                Step::Native(d) => (&d.name, carry_out(p, d, used).await),
            };
            if done {
                continue;
            }
            if n == 0 {
                return Err(handed(&format!("{name} failed")));
            }
            mouth.say(&mut said, NOT_DONE);
            return Ok((thought(said, None, used, None), steps));
        }
        let mut splitter = Splitter::default();
        for sentence in splitter.push(&answer.text) {
            mouth.say(&mut said, &sentence);
        }
        if let Some(rest) = splitter.finish() {
            mouth.say(&mut said, &rest);
        }
        if said.is_empty() {
            mouth.say(&mut said, DONE);
        }
        Ok((thought(said, None, used, None), steps))
    }

    /// The native session, for trying an unsaved config with it.
    pub fn native(&self) -> &Native {
        &self.native
    }

    pub fn engines<'a>(&'a self, config: &'a Config) -> speech::Ctx<'a> {
        speech::Ctx {
            http: &self.http,
            connections: config,
        }
    }

    /// The canned reply, from memory, from disk, or synthesized and saved.
    pub async fn phrase(&self, phrase: Phrase) -> Result<Reply, PhraseError> {
        let (cell, text) = match phrase {
            Phrase::Error => (
                &self.error_phrase,
                self.config.assistant.error_phrase.as_str(),
            ),
            Phrase::NoBalance => (
                &self.no_balance_phrase,
                self.config.assistant.no_balance_phrase.as_str(),
            ),
            Phrase::NoWifi => (&self.no_wifi_phrase, NO_WIFI_PHRASE),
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

    /// Keeps a connection open to every provider with `keep_warm`, so a
    /// question does not wait for a TLS handshake. Any answer will do, so
    /// no key is sent.
    pub async fn warm_up(&self) -> Vec<(String, reqwest::Result<()>)> {
        let warm = self
            .config
            .providers
            .iter()
            .filter_map(|(name, p)| Some((name, p.openai().filter(|p| p.keep_warm)?)));
        join_all(warm.map(|(name, p)| async move {
            let head = self.http.head(&p.base_url).timeout(WARM_UP_TIMEOUT);
            (name.clone(), head.send().await.map(drop))
        }))
        .await
    }

    /// Queries every provider that reports its balance and remembers the result.
    pub async fn refresh_balances(&self) -> Vec<(String, Result<f64, ProviderError>)> {
        let mut results = Vec::new();
        for (name, provider) in &self.config.providers {
            if !provider.openai().is_some_and(|p| p.balance_check) {
                continue;
            }
            let (result, limits) = match self.endpoint(name) {
                Ok(ep) if providers::is_commandcode(ep.base_url) => {
                    match providers::commandcode_usage(&self.http, ep).await {
                        Ok((left, limits)) => (Ok(left), Ok(limits)),
                        Err(err) => (Err(err.clone()), Err(err)),
                    }
                }
                Ok(ep) => {
                    tokio::join!(
                        providers::balance(&self.http, ep),
                        providers::key_limits(&self.http, ep)
                    )
                }
                Err(err) => (Err(err.clone()), Err(err)),
            };
            if let Ok(left) = result {
                self.balances().insert(name.clone(), left);
            }
            match limits {
                Ok(limits) => lock(&self.limits).insert(name.clone(), limits),
                Err(_) => lock(&self.limits).remove(name),
            };
            results.push((name.clone(), result));
        }
        results
    }

    /// Key limits by provider, as last polled.
    pub fn limits(&self) -> BTreeMap<String, serde_json::Value> {
        lock(&self.limits).clone()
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

/// `sentence` without the filler's first word when it starts with it, as
/// in «Включаю …» after «Включаю …»; `None` when nothing new is left.
fn unrepeated(filler: Option<String>, sentence: String) -> Option<String> {
    let Some(filler) = filler else {
        return Some(sentence);
    };
    let (said, now) = (words(&filler), words(&sentence));
    if now.is_empty() || now.first() != said.first() {
        return Some(sentence);
    }
    if now == said {
        return None;
    }
    let rest = sentence
        .trim_start_matches(char::is_alphanumeric)
        .trim_start_matches(|c: char| !c.is_alphanumeric() && c != '«' && c != '"');
    let mut chars = rest.chars();
    let first = chars.next()?;
    Some(first.to_uppercase().chain(chars).collect())
}

fn words(s: &str) -> Vec<String> {
    s.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// Whether `sentence` reports something done, as «Готово» or «Поставила
/// будильник» do.
/// Whether every call is a settling tool that reported `ok`.
fn settled(calls: &[ToolCall], results: &[String]) -> bool {
    !calls.is_empty()
        && calls.iter().zip(results).all(|(c, r)| {
            SETTLING_TOOLS.contains(&c.function.name.as_str())
                && serde_json::from_str::<serde_json::Value>(r).is_ok_and(|v| v["ok"] == true)
        })
}

fn claims_action(sentence: &str) -> bool {
    const CLAIMS: [&str; 24] = [
        "готово",
        "поставила",
        "поставлю",
        "ставлю",
        "установила",
        "завела",
        "включаю",
        "включила",
        "выключаю",
        "выключила",
        "остановила",
        "останавливаю",
        "возобновляю",
        "продолжаю",
        "удалила",
        "отменила",
        "добавила",
        "убрала",
        "сделала",
        "запустила",
        "поставлен",
        "установлен",
        "включен",
        "выключен",
    ];
    sentence
        .to_lowercase()
        .replace('ё', "е")
        .split(|c: char| !c.is_alphanumeric())
        .any(|w| CLAIMS.contains(&w))
}

fn is_error(result: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(result).is_ok_and(|v| v.get("error").is_some())
}

/// The web search model for when Tavily fails, while the search skill is on.
fn online_search(
    config: &Config,
    keys: &BTreeMap<String, Secret>,
    skills: &Skills,
) -> Option<search::Online> {
    let settings = skills.plan().enabled_settings("search")?;
    let provider = settings
        .fallback_provider
        .as_deref()
        .unwrap_or(search::DEFAULT_FALLBACK_PROVIDER);
    let model = settings
        .fallback_model
        .as_deref()
        .unwrap_or(search::DEFAULT_FALLBACK_MODEL)
        .trim();
    if model.is_empty() {
        return None;
    }
    let p = config.providers.get(provider)?.openai()?;
    Some(search::Online {
        base_url: p.base_url.clone(),
        key: keys.get(provider)?.clone(),
        provider: provider.to_owned(),
        model: model.to_owned(),
    })
}

pub fn stt_label(r: &SttRoute) -> String {
    format!("stt {}/{}", r.provider, r.model)
}

/// The route of a turn Alice answers first, past the rules.
pub const ALICE_ROUTE: &str = "@alice";
/// The route of an answer a rule gave without the model.
pub const RULE_ROUTE: &str = "rule";

fn label(r: &LlmRoute) -> String {
    format!("llm {}/{}", r.provider, r.model)
}

/// Has the native runtime carry `d` out; whether it did.
async fn carry_out(p: &Alice, d: &Directive, used: &Mutex<Vec<String>>) -> bool {
    let started = Instant::now();
    let done = p.native.carry_out(d).await;
    let result = match &done {
        Ok(()) => serde_json::json!({ "ok": true }),
        Err(err) => serde_json::json!({ "error": format!("{err:#}") }),
    };
    let ms = started.elapsed().as_millis();
    lock(used).push(format!("{} {ms} ms (yandex): {result}", d.name));
    done.is_ok()
}

fn thought(
    said: Vec<String>,
    cut: Option<ProviderError>,
    used: &Mutex<Vec<String>>,
    tokens: Option<providers::Usage>,
) -> Thought {
    Thought {
        text: said.join(" "),
        cut,
        tools: lock(used).clone(),
        tokens,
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
    use crate::legacy::config::{Assistant, OpenAiProvider};
    use serde_json::json;
    use stationd_providers::legacy::fallback::Attempt;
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
                keep_warm: true,
                decisions_path: None,
            })
        };
        Config {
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
                    api: Default::default(),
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
                prefix: None,
            }],
            voice_policy: None,
            local_asr: None,
            capture: None,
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
            router: None,
            fillers: None,
            user_voice: None,
            platform: Default::default(),
            yandex: None,
            ui: None,
            dir: Default::default(),
        }
    }

    pub(super) fn brain_with(config: Config) -> Brain {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let keys = [("free", "k1"), ("paid", "k2")]
            .map(|(p, k)| (p.to_owned(), Secret::new(k)))
            .into();
        Brain::new(
            config,
            keys,
            stationd_helpers::legacy::http::http_client().unwrap(),
        )
    }

    fn brain(server: &MockServer) -> Brain {
        brain_with(config(server))
    }

    pub(super) fn completion(text: &str) -> ResponseTemplate {
        ResponseTemplate::new(200)
            .set_body_json(json!({"choices": [{"message": {"content": text}}]}))
    }

    pub(super) async fn think(
        b: &Brain,
        user: &str,
    ) -> (Vec<String>, Result<Success<Thought>, ChainError>) {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let result = b.think(user, &tx).await;
        drop(tx);
        let mut said = Vec::new();
        while let Some(sentence) = rx.recv().await {
            said.push(sentence);
        }
        (said, result)
    }

    pub(super) fn event_stream(events: &[serde_json::Value]) -> ResponseTemplate {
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

    pub(super) fn delta(text: &str) -> serde_json::Value {
        json!({"choices": [{"delta": {"content": text}}]})
    }

    #[tokio::test]
    async fn warm_up_touches_providers_that_keep_warm_without_the_key() {
        let server = MockServer::start().await;
        Mock::given(method("HEAD"))
            .respond_with(ResponseTemplate::new(404))
            .expect(1)
            .mount(&server)
            .await;
        let mut cfg = config(&server);
        if let Some(Provider::Openai(p)) = cfg.providers.get_mut("paid") {
            p.keep_warm = false;
        }
        let warmed = brain_with(cfg).warm_up().await;
        assert_eq!(warmed.len(), 1);
        assert!(warmed[0].1.is_ok());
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

    pub(super) fn tool_call(name: &str, arguments: &str) -> serde_json::Value {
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

    pub(super) const FEED: &str = "<rss><channel><title>ТАСС</title>                        <item><title>Снег в Москве</title></item></channel></rss>";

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

    pub(super) async fn llm_bodies(server: &MockServer) -> Vec<String> {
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
        let requests = server.received_requests().await.unwrap();
        let sessions: Vec<_> = requests
            .iter()
            .filter_map(|r| r.headers.get("CommandCode-Session-Id"))
            .collect();
        assert_eq!(sessions, [b.dialog().session(); 2]);
        let history = b.dialog().messages("s".into(), "x", Instant::now());
        let roles: Vec<_> = history.iter().map(|m| m.role).collect();
        assert_eq!(
            roles,
            [
                Role::System,
                Role::User,
                Role::Assistant,
                Role::Tool,
                Role::Assistant,
                Role::User
            ],
            "the tool call is remembered with the turn"
        );
    }

    #[test]
    fn only_ok_home_calls_end_the_turn_without_another_round() {
        let call = |name: &str| -> ToolCall {
            serde_json::from_value(json!({"function": {"name": name, "arguments": "{}"}})).unwrap()
        };
        let ok = r#"{"changed":[],"ok":true,"targets":1}"#.to_owned();
        let failed = r#"{"error":"unknown entity"}"#.to_owned();
        assert!(settled(&[call("ha_call")], std::slice::from_ref(&ok)));
        assert!(settled(
            &[call("ha_call"), call("ha_call")],
            &[ok.clone(), ok.clone()]
        ));
        assert!(!settled(
            &[call("ha_call"), call("ha_call")],
            &[ok.clone(), failed.clone()]
        ));
        assert!(!settled(&[call("ha_call")], &[failed]));
        assert!(!settled(
            &[call("ha_call"), call("ha_state")],
            &[ok.clone(), ok.clone()]
        ));
        assert!(!settled(&[call("get_news")], &[ok]));
        assert!(!settled(&[], &[]));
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

    /// A brain whose first model is Alice at a local Uniproxy, then `free`.
    async fn alice_brain(server: &MockServer, says: &'static str) -> Brain {
        use stationd_cloud::legacy::testing::{response, server_event};
        use stationd_cloud::proto::client_event::Event as C;
        let (_, alice) =
            stationd_cloud::legacy::testing::pipeline(move |id, _, event| match event {
                C::TextInput(_) => vec![server_event(id, None, response(Some(says), Vec::new()))],
                _ => Vec::new(),
            })
            .await;
        let mut cfg = config(server);
        cfg.providers
            .insert("alice".into(), Provider::Alice(Box::new(alice.settings)));
        let mut first = cfg.llm[0].clone();
        first.provider = "alice".into();
        first.model = crate::legacy::config::ALICE_MODEL.into();
        cfg.llm.insert(0, first);
        brain_with(cfg).with_native(alice.native)
    }

    #[tokio::test]
    async fn alice_first_answers_without_the_models() {
        let server = MockServer::start().await;
        let b = alice_brain(&server, "Сейчас 13:45.").await;
        let (said, answer) = think(&b, "сколько времени").await;
        assert_eq!(said, ["Сейчас 13:45."]);
        assert_eq!(answer.unwrap().route, "llm alice/alice");
        assert!(llm_bodies(&server).await.is_empty());
    }

    #[tokio::test]
    async fn alice_hands_what_she_cannot_do_to_the_next_model() {
        let server = MockServer::start().await;
        Mock::given(path("/free/chat/completions"))
            .respond_with(completion("Это сделает модель."))
            .mount(&server)
            .await;
        let b = alice_brain(&server, "Я пока не умею управлять этим устройством.").await;
        let (said, answer) = think(&b, "включи свет в коридоре").await;
        assert_eq!(said, ["Это сделает модель."]);
        let answer = answer.unwrap();
        assert!(
            answer
                .value
                .tools
                .iter()
                .any(|t| t.contains("alice handed over")),
            "{:?}",
            answer.value.tools
        );
        assert_eq!(
            llm_bodies(&server).await.len(),
            1,
            "alice is not asked twice"
        );
    }

    #[tokio::test]
    async fn a_failure_after_something_was_done_is_said_and_not_handed_over() {
        use stationd_cloud::legacy::testing::{
            directive, pipeline, response, server_event, sound_set_level_directive,
        };
        use stationd_cloud::proto::client_event::Event as C;
        let _ = rustls::crypto::ring::default_provider().install_default();
        let too_long = || directive("timer_set_directive", json!({"duration": 1e9}));
        for (directives, said) in [
            (
                vec![sound_set_level_directive(8), too_long()],
                Some("Не получилось это сделать."),
            ),
            (vec![too_long()], None),
            (vec![sound_set_level_directive(8)], Some("Поставила.")),
        ] {
            let (_station, p) = pipeline(move |id, _, event| match event {
                C::TextInput(_) => {
                    vec![server_event(
                        id,
                        None,
                        response(Some("Поставила."), directives.clone()),
                    )]
                }
                _ => vec![],
            })
            .await;
            let config = json!({
                "timezone": "UTC",
                "llm": [{"provider": "alice", "model": "alice"}],
            });
            let mut config = Config::from_json(&config.to_string()).unwrap();
            let provider = Provider::Alice(Box::new(p.settings));
            config.providers.insert("alice".into(), provider);
            let brain = Brain::new(config, Default::default(), Client::new()).with_native(p.native);
            let (tx, _rx) = mpsc::unbounded_channel();
            let thought = brain.think("сделай", &tx).await;
            assert_eq!(thought.ok().map(|t| t.value.text).as_deref(), said);
        }
    }

    /// Alice off the chain, asked first on route `chat` alone.
    async fn alice_route_brain(server: &MockServer, says: &'static str) -> Brain {
        let b = alice_brain(server, says).await;
        let mut cfg = b.config;
        cfg.llm.remove(0);
        cfg.router = Some(
            serde_json::from_value(json!({
                "routes": {
                    "chat": {"description": "talk", "skills": [], "alice_first": true},
                    "home": {"description": "home", "skills": []},
                },
                "rules": [
                    {"pattern": "время", "route": "chat"},
                    {"pattern": "свет", "route": "home"},
                ],
            }))
            .unwrap(),
        );
        brain_with(cfg).with_native(b.native)
    }

    async fn routed(b: &Brain, phrase: &str) -> Success<Thought> {
        let decision = b.route(phrase).await;
        let (tx, _rx) = mpsc::unbounded_channel();
        b.think_as(phrase, decision.as_ref(), &Style::default(), &tx)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn a_route_may_ask_alice_first_and_the_others_do_not() {
        let server = MockServer::start().await;
        Mock::given(path("/free/chat/completions"))
            .respond_with(completion("Ответ модели."))
            .mount(&server)
            .await;
        let b = alice_route_brain(&server, "Сейчас 13:45.").await;
        let answer = routed(&b, "сколько время").await;
        assert_eq!(
            (answer.route.as_str(), answer.value.text.as_str()),
            ("llm alice/alice", "Сейчас 13:45.")
        );
        assert!(llm_bodies(&server).await.is_empty());
        assert_eq!(routed(&b, "включи свет").await.route, "llm free/llm");
    }

    #[tokio::test]
    async fn what_alice_declines_goes_on_along_the_route_once() {
        let server = MockServer::start().await;
        Mock::given(path("/free/chat/completions"))
            .respond_with(completion("Ответ модели."))
            .mount(&server)
            .await;
        let Brain { config, native, .. } = alice_route_brain(&server, "Я пока не умею.").await;
        let mut cfg = config;
        // Now also a spare in the chain: not to be asked again.
        cfg.llm.insert(0, LlmRoute::alice("alice"));
        cfg.llm.swap(0, 1);
        let b = brain_with(cfg).with_native(native);
        let answer = routed(&b, "сколько время").await;
        assert_eq!(answer.route, "llm free/llm");
        let asked = |t: &&String| t.contains("alice handed over");
        assert_eq!(answer.value.tools.iter().filter(asked).count(), 1);

        let Brain { config, native, .. } = alice_route_brain(&server, "Сейчас 13:45.").await;
        let mut cfg = config;
        if let Some(Provider::Alice(p)) = cfg.providers.get_mut("alice") {
            p.enabled = false;
        }
        let answer = routed(&brain_with(cfg).with_native(native), "сколько время").await;
        assert_eq!(answer.route, "llm free/llm", "off, she is passed over");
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
    async fn a_voice_hint_reaches_the_model_but_not_the_history() {
        let server = MockServer::start().await;
        Mock::given(path("/free/chat/completions"))
            .respond_with(completion("Ладно."))
            .mount(&server)
            .await;
        let b = brain(&server);
        let style = Style {
            hints: vec![crate::legacy::voice_features::NOISY_HINT],
            ..Style::default()
        };
        let (tx, _rx) = mpsc::unbounded_channel();
        b.think_as("Привет", None, &style, &tx).await.unwrap();
        b.think("Ещё", &tx).await.unwrap();
        let requests = server.received_requests().await.unwrap();
        let body = |i: usize| String::from_utf8_lossy(&requests[i].body).into_owned();
        assert!(body(0).contains("Вокруг шумно"));
        assert!(!body(1).contains("Вокруг шумно"), "{}", body(1));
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

        let heard = b.transcribe(b"ogg", None).await.0.unwrap();
        assert_eq!(heard.value.text, "Привет");
        let (said, answer) = think(&b, &heard.value.text).await;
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

        let err = b.transcribe(b"ogg", None).await.0.unwrap_err();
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
        let (wyoming, _seen) = stationd_providers::legacy::speech::wyoming::fake::serve().await;
        let closed = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let dead = closed.local_addr().unwrap().to_string();
        drop(closed);
        let mut cfg = config(&server);
        for (name, address) in [("dead", dead), ("wy", wyoming)] {
            cfg.providers.insert(
                name.into(),
                Provider::Wyoming(crate::legacy::config::WyomingProvider { address }),
            );
        }
        let local = |provider: &str| SttRoute {
            provider: provider.into(),
            model: String::new(),
            language: Some("ru".into()),
            // A refused connection fails at once; this only bounds a slow CI runner.
            timeout_ms: 5000,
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

        let heard = b
            .transcribe(crate::legacy::speech::TEST_CLIP, None)
            .await
            .0
            .unwrap();
        assert!(
            heard.value.text.ends_with("samples"),
            "{}",
            heard.value.text
        );
        assert_eq!(heard.route, "stt wy/");
        assert_eq!(heard.failures[0].route, "stt dead/");
        let voiced = b.voice("Привет").await.unwrap();
        assert_eq!(voiced.route, "tts piper");
        assert_eq!(&voiced.value[..4], b"OggS");
    }

    #[tokio::test]
    async fn a_live_recognition_stands_for_the_first_route() {
        let server = MockServer::start().await;
        let cloud = |text: &str| ResponseTemplate::new(200).set_body_json(json!({"text": text}));
        Mock::given(path("/paid/audio/transcriptions"))
            .and(body_string_contains("когда были четверг"))
            .respond_with(cloud("когда будет четверг"))
            .with_priority(1)
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(path("/paid/audio/transcriptions"))
            .and(body_string_contains("яркость столи"))
            .respond_with(ResponseTemplate::new(400))
            .with_priority(1)
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(path("/paid/audio/transcriptions"))
            .respond_with(cloud("облако"))
            .expect(1)
            .mount(&server)
            .await;
        let mut cfg = config(&server);
        cfg.providers.insert(
            "golos".into(),
            Provider::Websocket(crate::legacy::config::WebsocketProvider {
                url: "ws://127.0.0.1:1".into(),
                protocol: crate::legacy::config::WsProtocol::Vosk,
                sample_rate: 16_000,
                check_url: None,
            }),
        );
        let golos = SttRoute {
            provider: "golos".into(),
            model: String::new(),
            language: None,
            timeout_ms: 1000,
        };
        cfg.stt.insert(0, golos);
        cfg.validate().unwrap();
        let b = brain_with(cfg);
        let live = |text: &'static str, score: Option<f64>| {
            let heard = providers::Transcript {
                score,
                ..text.to_owned().into()
            };
            Some(speech::Live(tokio::spawn(async move { Ok(heard) })))
        };
        let (heard, local) = b.transcribe(b"ogg", live("стоп", None)).await;
        let heard = heard.unwrap();
        assert_eq!(
            (heard.value.text.as_str(), heard.route.as_str()),
            ("стоп", "stt golos/")
        );
        assert_eq!(local, None);
        let heard = b.transcribe(b"ogg", live("", None)).await.0.unwrap();
        assert_eq!(heard.value.text, "облако");
        assert_eq!(heard.failures[0].route, "stt golos/");

        let (heard, local) = b.transcribe(b"ogg", live("включи свет", Some(-0.5))).await;
        let heard = heard.unwrap();
        assert_eq!(heard.route, "local asr golos, score -0.500");
        assert_eq!(local.unwrap().score, Some(-0.5));

        let (heard, local) = b
            .transcribe(b"ogg", live("когда были четверг", Some(-2.5)))
            .await;
        let heard = heard.unwrap();
        assert_eq!(heard.value.text, "когда будет четверг", "the cloud, hinted");
        assert_eq!(
            heard.failures[0].error,
            ProviderError::BadResponse(
                "local phrase [когда были четверг] score -2.500 not used".into()
            )
        );
        assert_eq!(
            local.unwrap().text,
            "когда были четверг",
            "kept for capture"
        );

        let (heard, _) = b
            .transcribe(b"ogg", live("яркость столи", Some(-2.459)))
            .await;
        let heard = heard.unwrap();
        assert_eq!(
            heard.value.text, "яркость столи",
            "better than nothing offline"
        );
        assert_eq!(heard.route, "unsure local asr golos, score -2.459");
        let (_audio, rx) = mpsc::unbounded_channel();
        assert!(b.listen_live(rx, 16_000).is_some());
        let (_audio, rx) = mpsc::unbounded_channel();
        assert!(b.listen_live(rx, 8_000).is_none());
    }
}
