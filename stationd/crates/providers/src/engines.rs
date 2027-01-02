//! Every engine of the config with its key.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::future::join_all;
use reqwest::Method;
use serde_json::{Value, json};
use stationd_core::{PcmTx, ProviderError, Transcript};
use stationd_helpers::http::Deadlines;
use stationd_helpers::lock;
use tokio::time::{Instant, interval, timeout};

use crate::api::{ANSWER_LIMIT, Api, address, bad, transport};
use crate::fallback::Cooldowns;
use crate::models::{AskError, ListAsk, Lists, Model, ModelList};
use crate::status::{Checked, ProviderStatus, describe};
use crate::{
    Answer, ChatMessage, Completion, DecisionRoute, HaAccess, HearingRoute, Local, ModelRoute,
    Need, Preset, Proto, Provider, Role, Secret, Settings, Stage, VoiceRoute, account, chat,
    decide, home_assistant, models, preset, speech, vosk, wyoming,
};

/// How long a cloud may be silent when the route does not say: a model, and
/// ears or a voice.
const PATIENCE: Duration = Duration::from_secs(6);
const SPEECH_PATIENCE: Duration = Duration::from_secs(4);
/// The same for a server of one's own.
const OWN_PATIENCE: Duration = Duration::from_secs(15);
const DECISION_WITHIN: Duration = Duration::from_secs(3);
const LIST_WITHIN: Duration = Duration::from_secs(10);
const ACCOUNT_WITHIN: Duration = Duration::from_secs(10);
const ACCOUNTS_EVERY: Duration = Duration::from_secs(600);
/// The same when the last word was bad: an owner who has just paid is waiting.
const BAD_ACCOUNTS_EVERY: Duration = Duration::from_secs(60);
/// Servers close a connection that is idle for a minute or more, and a new one
/// costs a question three round trips.
const WARM_EVERY: Duration = Duration::from_secs(45);
const WARM_WITHIN: Duration = Duration::from_secs(5);

/// Every engine of the config with its key. Cheap to clone; a turn keeps the
/// one it began with.
#[derive(Clone)]
pub struct Engines(Arc<Inner>);

pub(crate) struct Inner {
    pub(crate) settings: Settings,
    dir: PathBuf,
    pub(crate) sources: BTreeMap<String, Source>,
    home: Option<HaAccess>,
    pub(crate) shared: Arc<Shared>,
    #[cfg(any(test, feature = "testing"))]
    script: Option<crate::testing::Scripted>,
}

/// What outlives a change of the settings.
pub(crate) struct Shared {
    pub(crate) cooldowns: Cooldowns,
    pub(crate) local: Local,
    accounts: Mutex<BTreeMap<String, Checked>>,
    lists: Lists,
}

/// A provider of the settings.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Source {
    pub(crate) preset: Option<&'static Preset>,
    pub(crate) key: Option<Secret>,
    /// The error is for people.
    pub(crate) target: Result<Target, String>,
}

/// Whom to ask, and how.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Target {
    Http(Api),
    Wyoming(String),
    Vosk(String),
    HomeAssistant(HaAccess),
}

impl Target {
    fn new(
        preset: &'static Preset,
        url: Option<&str>,
        key: Option<Secret>,
        home: Option<&HaAccess>,
    ) -> Result<Self, String> {
        if preset.proto == Proto::HomeAssistant {
            let home = home.ok_or("Сначала подключите Home Assistant в навыках")?;
            return Ok(Self::HomeAssistant(home.clone()));
        }
        let base = address(preset, url)?;
        Ok(match preset.proto {
            Proto::Wyoming => Self::Wyoming(base),
            Proto::Vosk => Self::Vosk(base),
            _ => Self::Http(Api { base, key, preset }),
        })
    }

    fn address(&self) -> &str {
        match self {
            Self::Http(api) => &api.base,
            Self::Wyoming(at) | Self::Vosk(at) => at,
            Self::HomeAssistant(home) => &home.url,
        }
    }

    /// Asked by hand of a server that is there; anything else is a cloud.
    fn own(&self) -> bool {
        !matches!(self, Self::Http(api) if api.preset.url.is_some())
    }

    fn patience(&self, stage: Stage, route: Option<u64>) -> Duration {
        let usual = match stage {
            _ if self.own() => OWN_PATIENCE,
            Stage::Models => PATIENCE,
            _ => SPEECH_PATIENCE,
        };
        route.map_or(usual, Duration::from_millis)
    }
}

impl Source {
    fn new(id: &str, p: &Provider, dir: &Path, home: Option<&HaAccess>) -> Self {
        let key = read_key(dir, id);
        let name = p.preset.as_deref().unwrap_or(id);
        let preset = preset(name);
        let target = match preset {
            Some(preset) => Target::new(preset, p.url.as_deref(), key.clone(), home),
            None => Err(format!("неизвестный вид сервиса «{name}»")),
        };
        Self {
            preset,
            key,
            target,
        }
    }

    pub(crate) fn locked(&self) -> bool {
        matches!(&self.target, Ok(Target::Http(api)) if api.locked())
    }
}

fn read_key(dir: &Path, id: &str) -> Option<Secret> {
    let safe = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_');
    if !id.chars().all(safe) {
        return None;
    }
    let key = std::fs::read_to_string(dir.join("keys/providers").join(id)).ok()?;
    let key = key.trim();
    (!key.is_empty()).then(|| Secret::new(key))
}

/// Answers from the script when the engines are a test's.
macro_rules! scripted {
    ($engines:expr, $script:ident => $answer:expr) => {
        #[cfg(any(test, feature = "testing"))]
        if let Some($script) = &$engines.0.script {
            return $answer;
        }
    };
}

impl Engines {
    /// Reads the keys under `dir`; a provider without its key fails only its
    /// own routes. `homes` is the Home Assistant of the skills.
    pub fn new(s: Settings, dir: &Path, homes: Option<HaAccess>) -> Self {
        let shared = Shared {
            cooldowns: Cooldowns::default(),
            local: Local::start(dir),
            accounts: Mutex::default(),
            lists: Lists::default(),
        };
        Self::with(s, dir, homes, Arc::new(shared))
    }

    fn with(settings: Settings, dir: &Path, home: Option<HaAccess>, shared: Arc<Shared>) -> Self {
        let sources = settings.providers.iter();
        let sources = sources.map(|(id, p)| (id.clone(), Source::new(id, p, dir, home.as_ref())));
        Self(Arc::new(Inner {
            sources: sources.collect(),
            settings,
            dir: dir.to_owned(),
            home,
            shared,
            #[cfg(any(test, feature = "testing"))]
            script: None,
        }))
    }

    /// The engines of a changed config, with today's rests, balances and lists
    /// of models. A provider with another key or address starts anew.
    #[must_use]
    pub fn renew(&self, s: Settings, homes: Option<HaAccess>) -> Self {
        scripted!(self, _script => self.clone());
        let old = &self.0;
        let new = Self::with(s, &old.dir, homes, old.shared.clone());
        for (id, source) in &old.sources {
            if new.0.sources.get(id) != Some(source) {
                old.shared.cooldowns.forget(id);
                lock(&old.shared.accounts).remove(id);
            }
        }
        new
    }

    /// For [`crate::fallback::Chain`].
    pub fn cooldowns(&self) -> &Cooldowns {
        &self.0.shared.cooldowns
    }

    /// Hands each piece of text to `on_text` as it arrives. `tools` are OpenAI
    /// function definitions.
    pub async fn chat(
        &self,
        r: &ModelRoute,
        m: &[ChatMessage],
        tools: &[Value],
        on_text: &mut (dyn FnMut(&str) + Send),
    ) -> Result<Completion, ProviderError> {
        scripted!(self, script => script.chat(r, m, tools, on_text));
        let target = self.0.target(&r.provider, Stage::Models, Some(&r.model))?;
        let patience = target.patience(Stage::Models, r.timeout_ms);
        match target {
            Target::Http(api) => chat::ask(api, r, m, tools, patience, on_text).await,
            _ => Err(unable(&r.provider)),
        }
    }

    /// `pcm` is 16 kHz mono; `hint` is what was probably said.
    pub async fn hear(
        &self,
        r: &HearingRoute,
        pcm: &[i16],
        hint: Option<&str>,
    ) -> Result<Transcript, ProviderError> {
        scripted!(self, script => script.hear(r, hint));
        let target = self
            .0
            .target(&r.provider, Stage::Hearing, r.model.as_deref())?;
        let heard = async {
            match target {
                Target::Http(api) => speech::transcribe(api, r, pcm, hint).await,
                Target::Wyoming(at) => wyoming::transcribe(at, r, pcm).await,
                Target::Vosk(url) => vosk::transcribe(url, pcm).await,
                Target::HomeAssistant(home) => home_assistant::transcribe(home, r, pcm).await,
            }
        };
        let heard = timeout(target.patience(Stage::Hearing, r.timeout_ms), heard).await;
        let heard = heard.unwrap_or(Err(ProviderError::Timeout))?;
        let text = heard.text.trim();
        if text.is_empty() {
            return Err(ProviderError::NoSpeech);
        }
        Ok(Transcript {
            text: text.to_owned(),
            score: heard.score,
        })
    }

    /// Sends the voice to `out` as it comes.
    pub async fn speak(
        &self,
        r: &VoiceRoute,
        text: &str,
        whisper: bool,
        out: &PcmTx,
    ) -> Result<(), ProviderError> {
        scripted!(self, script => script.speak(r, text, whisper, out));
        let target = self
            .0
            .target(&r.provider, Stage::Voices, r.model.as_deref())?;
        let patience = target.patience(Stage::Voices, r.timeout_ms);
        let limits = Deadlines::new(patience, ANSWER_LIMIT);
        let text = match &r.prefix {
            Some(prefix) => format!("{prefix} {text}"),
            None => text.to_owned(),
        };
        match target {
            Target::Http(api) => speech::speak(api, r, &text, whisper, limits, out).await,
            Target::Wyoming(at) => wyoming::speak(at, r, &text, limits, out).await,
            Target::HomeAssistant(home) => {
                let said = limits.wait(home_assistant::speak(home, r, &text));
                let _ = out.send(said.await??);
                Ok(())
            }
            Target::Vosk(_) => Err(unable(&r.provider)),
        }
    }

    /// Asks a decision model `question` about `state`, the user's words.
    pub async fn decide(
        &self,
        r: &DecisionRoute,
        state: &str,
        question: &Value,
    ) -> Result<Answer, ProviderError> {
        scripted!(self, script => script.decide(r, state, question));
        let target = self
            .0
            .target(&r.provider, Stage::Decisions, Some(&r.model))?;
        let Target::Http(api) = target else {
            return Err(unable(&r.provider));
        };
        let asked = decide::decide(api, &r.model, state, question);
        let answer = timeout(DECISION_WITHIN, asked).await;
        answer.unwrap_or(Err(ProviderError::Timeout))
    }

    pub fn local(&self) -> &Local {
        &self.0.shared.local
    }

    /// Resolves the WebSocket endpoint and credentials for a Gemini Live
    /// session backed by `provider` (and optional custom `url` override).
    pub fn live_endpoint(
        &self,
        provider: &str,
        custom_url: Option<&str>,
    ) -> Result<crate::LiveEndpoint, ProviderError> {
        let source = self.0.sources.get(provider);
        let key = source
            .and_then(|s| s.key.clone())
            .or_else(|| read_key(&self.0.dir, provider));
        let preset_id = source
            .and_then(|s| s.preset.map(|p| p.id))
            .or_else(|| preset(provider).map(|p| p.id));
        let provider_url = self
            .0
            .settings
            .providers
            .get(provider)
            .and_then(|p| p.url.as_deref());
        let url = crate::gemini_live::resolve_url(custom_url, provider_url)?;
        let is_google_default = url == crate::gemini_live::DEFAULT_URL
            || reqwest::Url::parse(&url)
                .ok()
                .and_then(|u| u.host_str().map(str::to_owned))
                .as_deref()
                == Some("generativelanguage.googleapis.com");
        let auth = match (&key, preset_id, is_google_default) {
            (None, _, _) => crate::LiveAuth::None,
            (Some(_), _, true) | (Some(_), Some("gemini"), _) => crate::LiveAuth::GoogleKey,
            (Some(_), _, false) => crate::LiveAuth::Bearer,
        };
        if key.is_none()
            && (is_google_default
                || source
                    .and_then(|s| s.preset)
                    .is_some_and(|p| p.needs.contains(&Need::Key)))
        {
            return Err(ProviderError::Status {
                status: 401,
                body: format!("нужен ключ для «{provider}»"),
            });
        }
        Ok(crate::LiveEndpoint { url, key, auth })
    }

    /// What the provider offers, saved or only being typed in.
    pub async fn models(&self, a: &ListAsk) -> Result<ModelList, AskError> {
        scripted!(self, script => script.models(a));
        let target = self.0.asked(a)?;
        let lists = &self.0.shared.lists;
        let key = match &target {
            Target::Http(api) => api.key.as_ref(),
            _ => None,
        };
        let key = Lists::key(target.address(), key, a.stage);
        let kept = lists.get(&key);
        if let Some((models, true)) = &kept
            && !a.refresh
        {
            return Ok(ModelList {
                models: models.clone(),
                stale: false,
            });
        }
        let fetched = timeout(LIST_WITHIN, fetch(&target, a)).await;
        let err = match fetched.unwrap_or(Err(ProviderError::Timeout)) {
            Ok(models) => {
                lists.put(key, models.clone());
                return Ok(ModelList {
                    models,
                    stale: false,
                });
            }
            Err(err) => ask_error(&target, &err),
        };
        let refused = matches!(err, AskError::Field { field: "key", .. });
        match kept {
            Some((models, _)) if !refused => Ok(ModelList {
                models,
                stale: true,
            }),
            _ => Err(err),
        }
    }

    /// Asks the model for a short answer with a tool offered; gives it.
    pub async fn try_model(&self, a: &ListAsk, model: &Model) -> Result<String, AskError> {
        scripted!(self, script => script.try_model(a, model));
        let target = self.0.asked(a)?;
        let Target::Http(api) = &target else {
            return Err(AskError::Remote(
                "Этот сервис не отвечает на вопросы".into(),
            ));
        };
        let route = ModelRoute {
            provider: String::new(),
            model: model.id.clone(),
            wire: model.wire,
            extra: model.extra.clone().unwrap_or_default(),
            timeout_ms: None,
        };
        let ask = "Поздоровайся одним коротким предложением, без инструментов.";
        let ask = [ChatMessage::new(Role::User, ask)];
        let tool = json!({"type": "function", "function": {
            "name": "get_time",
            "description": "Который сейчас час",
            "parameters": {"type": "object", "properties": {}},
        }});
        let patience = target.patience(Stage::Models, None);
        let said = chat::ask(api, &route, &ask, &[tool], patience, &mut |_| {}).await;
        let said = said.map_err(|err| ask_error(&target, &err))?;
        // A call instead of words proves the model no less.
        Ok(match said.text.is_empty() {
            true => "Готово".into(),
            false => said.text,
        })
    }

    pub fn status(&self) -> Vec<ProviderStatus> {
        scripted!(self, script => script.status.clone());
        self.0.status()
    }

    /// What is wrong beside the providers' own state, for people.
    pub fn problems(&self) -> Vec<String> {
        scripted!(self, _script => Vec::new());
        self.0.problems()
    }

    /// `models`, `providers`, `presets` and `local` of `GET /api/models`.
    pub fn view(&self) -> Value {
        scripted!(self, script => script.view(&self.0.settings));
        self.0.view()
    }

    /// Keeps balances and connections fresh, for ever; the owner aborts it when
    /// [`Engines::renew`] gives the next one.
    pub async fn maintain(self) {
        #[cfg(any(test, feature = "testing"))]
        if self.0.script.is_some() {
            return;
        }
        let accounts = async {
            let mut tick = interval(BAD_ACCOUNTS_EVERY);
            loop {
                tick.tick().await;
                self.0.check_accounts().await;
            }
        };
        let connections = async {
            let mut tick = interval(WARM_EVERY);
            loop {
                tick.tick().await;
                self.0.warm_up().await;
            }
        };
        tokio::join!(accounts, connections);
    }

    #[cfg(any(test, feature = "testing"))]
    pub(crate) fn scripted(script: crate::testing::Scripted) -> Self {
        let mut engines = Self::new(Settings::default(), Path::new(""), None);
        let inner = Arc::get_mut(&mut engines.0).expect("nobody else has it yet");
        inner.script = Some(script);
        engines
    }
}

fn unable(provider: &str) -> ProviderError {
    bad(format!("{provider} cannot do this"))
}

async fn fetch(target: &Target, a: &ListAsk) -> Result<Vec<Model>, ProviderError> {
    match target {
        Target::Http(api) => {
            // Some give their list to anybody: it proves no key.
            let account = api.preset.account.filter(|_| a.key.is_some());
            let proof = async {
                match account {
                    Some(account) => account::check(api, account).await.map(drop),
                    None => Ok(()),
                }
            };
            let (proof, models) = tokio::join!(proof, models::list(api, a.stage));
            proof?;
            models
        }
        Target::Wyoming(at) => wyoming::list(at, a.stage).await,
        Target::HomeAssistant(home) => home_assistant::list(home, a.stage).await,
        Target::Vosk(url) => vosk::probe(url).await.map(|()| Vec::new()),
    }
}

fn field(field: &'static str, error: impl Into<String>) -> AskError {
    let error = error.into();
    AskError::Field { field, error }
}

fn ask_error(target: &Target, err: &ProviderError) -> AskError {
    match err {
        ProviderError::Status { status: 401, .. } => field("key", describe(err)),
        ProviderError::Timeout | ProviderError::Transport(_)
            if target.own() && !matches!(target, Target::HomeAssistant(_)) =>
        {
            let nobody = "По этому адресу никто не отвечает";
            field("url", format!("{nobody}. {}", describe(err)))
        }
        _ => AskError::Remote(describe(err)),
    }
}

impl Inner {
    /// Whom to ask for `stage`; an error costs no round trip.
    fn target(
        &self,
        provider: &str,
        stage: Stage,
        model: Option<&str>,
    ) -> Result<&Target, ProviderError> {
        let source = self.sources.get(provider);
        let source = source.ok_or_else(|| transport(format!("no provider {provider}")))?;
        let target = source.target.as_ref().map_err(transport)?;
        if !source.preset.is_some_and(|p| p.stages.contains(&stage)) {
            return Err(unable(provider));
        }
        if source.locked() {
            return Err(ProviderError::Status {
                status: 401,
                body: "no key".into(),
            });
        }
        if self.broke(provider) && !model.is_some_and(|m| m.ends_with(":free")) {
            return Err(ProviderError::NoCredits);
        }
        Ok(target)
    }

    /// The target of what is typed in the panel. A saved key goes only to the
    /// address it was saved for.
    fn asked(&self, a: &ListAsk) -> Result<Target, AskError> {
        let saved = a.provider.as_deref();
        let saved = saved.and_then(|id| Some((self.settings.providers.get(id)?, id)));
        let of_saved = saved.map(|(p, id)| p.preset.as_deref().unwrap_or(id));
        let name = a.preset.as_deref().or(of_saved).or(a.provider.as_deref());
        let preset = name.and_then(preset);
        let preset = preset.ok_or_else(|| AskError::Remote("Неизвестный сервис".into()))?;
        let typed = a.key.as_ref().map(|k| k.expose().trim());
        let typed = typed.filter(|k| !k.is_empty());
        if typed.is_some_and(|k| !k.chars().all(|c| c.is_ascii_graphic())) {
            return Err(field("key", "В ключе лишние символы"));
        }
        let url = a.url.as_deref();
        let url = url.or_else(|| saved.and_then(|(p, _)| p.url.as_deref()));
        let target = Target::new(preset, url, typed.map(Secret::new), self.home.as_ref());
        let mut target = target.map_err(|why| match preset.needs.contains(&Need::Url) {
            true => field("url", why),
            false => AskError::Remote(why),
        })?;
        let source = saved.and_then(|(_, id)| self.sources.get(id));
        if let Target::Http(api) = &mut target {
            if api.key.is_none()
                && let Some(source) = source
                && let Some(key) = &source.key
            {
                let same = matches!(&source.target, Ok(t) if t.address() == api.base);
                if !same {
                    return Err(field("key", "Адрес изменился, введите ключ ещё раз"));
                }
                api.key = Some(key.clone());
            }
            if api.locked() {
                return Err(field("key", "Нужен ключ"));
            }
        }
        Ok(target)
    }

    pub(crate) fn checked(&self, provider: &str) -> Option<Checked> {
        lock(&self.shared.accounts).get(provider).cloned()
    }

    /// Whether the money of `provider` is known to be gone.
    pub(crate) fn broke(&self, provider: &str) -> bool {
        let left = self.checked(provider).and_then(|c| c.left.ok());
        left.and_then(|(balance, _)| balance)
            .is_some_and(|balance| balance <= 0.0)
    }

    /// Whether it is time to ask about the account of `provider` again.
    fn due(&self, provider: &str) -> bool {
        self.checked(provider).is_none_or(|last| {
            let bad = last.left.is_err() || self.broke(provider);
            bad || last.at.elapsed() >= ACCOUNTS_EVERY
        })
    }

    async fn check_accounts(&self) {
        let due = self.sources.iter().filter(|(id, _)| self.due(id));
        let checks = due.filter_map(|(id, source)| {
            let Ok(Target::Http(api)) = &source.target else {
                return None;
            };
            let account = api.preset.account.filter(|_| api.key.is_some())?;
            Some(async move {
                let left = timeout(ACCOUNT_WITHIN, account::check(api, account)).await;
                let left = left.unwrap_or(Err(ProviderError::Timeout));
                let at = Instant::now();
                lock(&self.shared.accounts).insert(id.clone(), Checked { at, left });
            })
        });
        join_all(checks).await;
    }

    /// Any answer will do, so no key is sent.
    async fn warm_up(&self) {
        let s = &self.settings;
        let models = s.models.iter().map(|r| &r.provider);
        let hearing = s.hearing.iter().map(|r| &r.provider);
        let voices = s.voices.iter().map(|r| &r.provider);
        let mut used: Vec<&String> = models.chain(hearing).chain(voices).collect();
        used.sort();
        used.dedup();
        let heads = used.into_iter().filter_map(|id| {
            let Ok(Target::Http(api)) = &self.sources.get(id)?.target else {
                return None;
            };
            let head = stationd_helpers::http::client().request(Method::HEAD, &api.base);
            Some(head.timeout(WARM_WITHIN).send())
        });
        join_all(heads).await;
    }
}

#[cfg(test)]
mod tests;
