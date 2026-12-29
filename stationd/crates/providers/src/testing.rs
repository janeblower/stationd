//! Engines that answer from a script, for the tests of the other crates.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use stationd_core::{Pcm, PcmTx, ProviderError, Transcript};
use stationd_helpers::lock;

use crate::{
    Answer, AskError, ChatMessage, Completion, DecisionRoute, Engines, HearingRoute, ListAsk,
    Model, ModelList, ModelRoute, ProviderStatus, Settings, VoiceRoute,
};

/// The answers to each kind of request, in turn, whatever the route. With none
/// left a request fails with `Transport`; a voice is then a short sound.
#[derive(Default)]
pub struct Script {
    pub chat: VecDeque<Result<Completion, ProviderError>>,
    pub hear: VecDeque<Result<Transcript, ProviderError>>,
    pub speak: VecDeque<Result<Pcm, ProviderError>>,
    pub decide: VecDeque<Result<Answer, ProviderError>>,
    /// The lists for the panel and the answers of its trials.
    pub models: VecDeque<Result<ModelList, AskError>>,
    pub tries: VecDeque<Result<String, AskError>>,
    pub status: Vec<ProviderStatus>,
}

/// What the engines were asked.
#[derive(Debug, Clone, PartialEq)]
pub enum Asked {
    Chat {
        route: ModelRoute,
        messages: Vec<ChatMessage>,
        tools: Vec<Value>,
    },
    Hear {
        route: HearingRoute,
        hint: Option<String>,
    },
    Speak {
        route: VoiceRoute,
        text: String,
        whisper: bool,
    },
    Decide {
        route: DecisionRoute,
        state: String,
        question: Value,
    },
    Models(ListAsk),
    TryModel(ListAsk, Model),
}

pub type Sent = Arc<Mutex<Vec<Asked>>>;

/// Engines that ask nobody. [`Engines::renew`] keeps the script.
pub fn engines(script: Script) -> (Engines, Sent) {
    let sent = Sent::default();
    let scripted = Scripted {
        status: script.status.clone(),
        script: Mutex::new(script),
        sent: sent.clone(),
    };
    (Engines::scripted(scripted), sent)
}

pub(crate) struct Scripted {
    script: Mutex<Script>,
    sent: Sent,
    pub(crate) status: Vec<ProviderStatus>,
}

fn exhausted() -> String {
    "the script has no answer left".into()
}

impl Scripted {
    fn note(&self, asked: Asked) {
        lock(&self.sent).push(asked);
    }

    pub(crate) fn chat(
        &self,
        r: &ModelRoute,
        m: &[ChatMessage],
        tools: &[Value],
        on_text: &mut (dyn FnMut(&str) + Send),
    ) -> Result<Completion, ProviderError> {
        self.note(Asked::Chat {
            route: r.clone(),
            messages: m.to_vec(),
            tools: tools.to_vec(),
        });
        let next = lock(&self.script).chat.pop_front();
        let done = next.unwrap_or_else(|| Err(ProviderError::Transport(exhausted())))?;
        for piece in done.text.split_inclusive(' ') {
            on_text(piece);
        }
        Ok(done)
    }

    pub(crate) fn hear(
        &self,
        r: &HearingRoute,
        hint: Option<&str>,
    ) -> Result<Transcript, ProviderError> {
        self.note(Asked::Hear {
            route: r.clone(),
            hint: hint.map(str::to_owned),
        });
        let next = lock(&self.script).hear.pop_front();
        next.unwrap_or_else(|| Err(ProviderError::Transport(exhausted())))
    }

    pub(crate) fn speak(
        &self,
        r: &VoiceRoute,
        text: &str,
        whisper: bool,
        out: &PcmTx,
    ) -> Result<(), ProviderError> {
        self.note(Asked::Speak {
            route: r.clone(),
            text: text.into(),
            whisper,
        });
        let beep = || Pcm {
            rate: 24_000,
            samples: vec![1; 240],
        };
        let next = lock(&self.script).speak.pop_front();
        let _ = out.send(next.unwrap_or_else(|| Ok(beep()))?);
        Ok(())
    }

    pub(crate) fn decide(
        &self,
        r: &DecisionRoute,
        state: &str,
        question: &Value,
    ) -> Result<Answer, ProviderError> {
        self.note(Asked::Decide {
            route: r.clone(),
            state: state.into(),
            question: question.clone(),
        });
        let next = lock(&self.script).decide.pop_front();
        next.unwrap_or_else(|| Err(ProviderError::Transport(exhausted())))
    }

    pub(crate) fn models(&self, a: &ListAsk) -> Result<ModelList, AskError> {
        self.note(Asked::Models(a.clone()));
        let next = lock(&self.script).models.pop_front();
        next.unwrap_or_else(|| Err(AskError::Remote(exhausted())))
    }

    pub(crate) fn try_model(&self, a: &ListAsk, model: &Model) -> Result<String, AskError> {
        self.note(Asked::TryModel(a.clone(), model.clone()));
        let next = lock(&self.script).tries.pop_front();
        next.unwrap_or_else(|| Err(AskError::Remote(exhausted())))
    }

    pub(crate) fn view(&self, _: &Settings) -> Value {
        json!({
            "models": [],
            "providers": self.status,
            "presets": [],
            "local": {"golos": false, "tiny": false},
        })
    }
}
