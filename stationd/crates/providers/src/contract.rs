#![allow(dead_code, unused_variables)]

use std::path::Path;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use stationd_core::{Blocks, PcmTx, ProviderError, Transcript};

use crate::fallback::Cooldowns;
use crate::{
    Answer, ChatMessage, Completion, DecisionRoute, HaAccess, HearingRoute, ModelRoute, Secret,
    Settings, Stage, VoiceRoute, Wire,
};

/// Every engine of the config with its key. Cheap to clone; a turn keeps the
/// one it began with.
#[derive(Clone)]
pub struct Engines(Arc<Inner>);

struct Inner {
    settings: Settings,
    cooldowns: Cooldowns,
    local: Local,
    #[cfg(any(test, feature = "testing"))]
    script: Option<crate::testing::Scripted>,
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
        Self(Arc::new(Inner {
            settings: s,
            cooldowns: Cooldowns::default(),
            local: Local(()),
            #[cfg(any(test, feature = "testing"))]
            script: None,
        }))
    }

    /// The engines of a changed config, with today's rests, balances and lists
    /// of models.
    #[must_use]
    pub fn renew(&self, s: Settings, homes: Option<HaAccess>) -> Self {
        scripted!(self, script => self.clone());
        todo!()
    }

    /// For [`crate::fallback::Chain`].
    pub fn cooldowns(&self) -> &Cooldowns {
        &self.0.cooldowns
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
        todo!()
    }

    /// `pcm` is 16 kHz mono; `hint` is what was probably said.
    pub async fn hear(
        &self,
        r: &HearingRoute,
        pcm: &[i16],
        hint: Option<&str>,
    ) -> Result<Transcript, ProviderError> {
        scripted!(self, script => script.hear(r, hint));
        todo!()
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
        todo!()
    }

    /// Asks a decision model `question` about `state`, the user's words.
    pub async fn decide(
        &self,
        r: &DecisionRoute,
        state: &str,
        question: &Value,
    ) -> Result<Answer, ProviderError> {
        scripted!(self, script => script.decide(r, state, question));
        todo!()
    }

    pub fn local(&self) -> &Local {
        &self.0.local
    }

    /// What the provider offers, saved or only being typed in.
    pub async fn models(&self, a: &ListAsk) -> Result<ModelList, AskError> {
        scripted!(self, script => script.models(a));
        todo!()
    }

    /// Asks the model for a short answer with a tool offered; gives it.
    pub async fn try_model(&self, a: &ListAsk, model: &Model) -> Result<String, AskError> {
        scripted!(self, script => script.try_model(a, model));
        todo!()
    }

    pub fn status(&self) -> Vec<ProviderStatus> {
        scripted!(self, script => script.status.clone());
        todo!()
    }

    /// What is wrong beside the providers' own state, for people.
    pub fn problems(&self) -> Vec<String> {
        scripted!(self, script => Vec::new());
        todo!()
    }

    /// `models`, `providers`, `presets` and `local` of `GET /api/models`.
    pub fn view(&self) -> Value {
        scripted!(self, script => script.view(&self.0.settings));
        todo!()
    }

    /// Keeps balances and connections fresh, for ever; the owner aborts it when
    /// [`Engines::renew`] gives the next one.
    pub async fn maintain(self) {
        #[cfg(any(test, feature = "testing"))]
        if self.0.script.is_some() {
            return;
        }
        todo!()
    }

    #[cfg(any(test, feature = "testing"))]
    pub(crate) fn scripted(script: crate::testing::Scripted) -> Self {
        Self(Arc::new(Inner {
            settings: Settings::default(),
            cooldowns: Cooldowns::default(),
            local: Local(()),
            script: Some(script),
        }))
    }
}

/// The recognizers on the speaker itself: asr-golos on ports 2700 and 2701,
/// asr-tiny on 2702.
pub struct Local(());

impl Local {
    /// Whether any of them runs.
    pub fn up(&self) -> bool {
        false
    }

    /// Hears the phrase while it is said. Below the thresholds the error is
    /// `Unsure` with the text.
    pub async fn live(&self, audio: Blocks) -> Result<Transcript, ProviderError> {
        Err(ProviderError::Transport("no local recognizer".into()))
    }

    /// The words in the audio around a wake word.
    pub async fn confirm(&self, audio: Blocks) -> Result<String, String> {
        Err("no local recognizer".into())
    }
}

/// A provider of the config, a preset, or either with what is being typed: a
/// key that is saved goes only to the address it was saved for.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ListAsk {
    pub provider: Option<String>,
    pub preset: Option<String>,
    pub url: Option<String>,
    pub key: Option<Secret>,
    pub stage: Stage,
    pub refresh: bool,
}

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum AskError {
    /// The user typed it wrong: `key` or `url`.
    #[error("{error}")]
    Field { field: &'static str, error: String },
    #[error("{0}")]
    Remote(String),
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct ModelList {
    pub models: Vec<Model>,
    /// An older list, because the provider does not answer now.
    pub stale: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Model {
    pub id: String,
    pub name: String,
    pub context: Option<u64>,
    /// Dollars for a million tokens.
    pub price_in: Option<f64>,
    pub price_out: Option<f64>,
    /// Copied into the route with `extra` when the model is chosen.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wire: Option<Wire>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extra: Option<Map<String, Value>>,
    pub voices: Vec<String>,
    pub hint: String,
    pub recommended: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RouteState {
    Ok,
    /// Failed a moment ago and is asked last.
    Resting,
    BadKey,
    NoMoney,
    #[default]
    Unknown,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct ProviderStatus {
    pub id: String,
    pub preset: String,
    pub title: String,
    pub url: Option<String>,
    /// Whether a key is saved.
    pub key: bool,
    /// Dollars.
    pub balance: Option<f64>,
    pub limits: Option<Value>,
    pub checked_s: Option<u64>,
    pub state: RouteState,
    pub text: String,
}
