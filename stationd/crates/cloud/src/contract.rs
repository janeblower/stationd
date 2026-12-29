#![allow(dead_code, unused_variables)]

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use stationd_core::{Blocks, PcmRx, PcmTx, Profile, ProviderError, Speaker, Stream};
use stationd_helpers::gate::Gate;
use tokio::sync::{mpsc, oneshot, watch};

/// Alice. Cheap to clone; every clone is the same session.
#[derive(Clone)]
pub struct Cloud(Arc<Inner>);

struct Inner {
    status: watch::Sender<Status>,
    #[cfg(any(test, feature = "testing"))]
    script: Option<crate::testing::Scripted>,
}

/// Answers from the script when the cloud is a test's.
macro_rules! scripted {
    ($cloud:expr, $script:ident => $answer:expr) => {
        #[cfg(any(test, feature = "testing"))]
        if let Some($script) = &$cloud.0.script {
            return $answer;
        }
    };
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Status {
    /// Switched off in the config.
    #[default]
    Off,
    Connecting,
    Online,
    /// The speaker is linked to nobody.
    NoAccount,
    /// The cloud does not take the account's token.
    Refused,
    /// Why, for people.
    Offline(String),
}

impl Status {
    /// `alice.state` of the panel's API.
    pub fn key(&self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Connecting => "connecting",
            Self::Online => "ok",
            Self::NoAccount => "no_account",
            Self::Refused => "refused",
            Self::Offline(_) => "offline",
        }
    }

    /// `alice.text` of the panel's API.
    pub fn text(&self) -> &str {
        match self {
            Self::Off => "Выключена в настройках",
            Self::Connecting => "Подключается",
            Self::Online => "На связи",
            Self::NoAccount => "Колонка не привязана к аккаунту Яндекса",
            Self::Refused => "Яндекс не принял аккаунт колонки",
            Self::Offline(why) => why,
        }
    }
}

/// What happens while Alice takes a phrase with its sound.
#[derive(Debug)]
pub enum TurnEvent {
    Heard {
        text: String,
        last: bool,
    },
    /// The wake word was not said, by the cloud's judgement.
    Rejected,
    /// The words of the answer.
    Text(String),
    Speech {
        audio: PcmRx,
        /// 0–10, when the answer sets its own.
        level: Option<u8>,
        /// To be sent when the speech is over: Alice then does the rest.
        played: oneshot::Sender<()>,
    },
    Done {
        listen_again: bool,
    },
    Failed(ProviderError),
}

/// An answer to a text.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Reply {
    pub text: String,
    /// What could not be done after something was; to be said.
    pub failed: Option<String>,
    /// Something plays now.
    pub played: bool,
}

/// Alice's account and connection as `--probe` finds them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Report {
    /// What was tried, and what came of it; never a token.
    pub checks: Vec<(String, Result<String, String>)>,
}

impl Report {
    pub fn ok(&self) -> bool {
        self.checks.iter().all(|(_, result)| result.is_ok())
    }
}

impl Cloud {
    /// Never fails: what is wrong is in [`Cloud::status`]. Must run inside a
    /// tokio runtime.
    pub fn start(
        dir: &Path,
        p: &'static Profile,
        gate: Gate,
        speaker: Arc<dyn Speaker>,
        tz: &str,
        enabled: bool,
    ) -> Self {
        todo!()
    }

    pub fn status(&self) -> watch::Receiver<Status> {
        self.0.status.subscribe()
    }

    pub fn enable(&self, on: bool) {
        #[cfg(any(test, feature = "testing"))]
        if let Some(script) = &self.0.script {
            let status = if on { &script.status } else { &Status::Off };
            self.0.status.send_replace(status.clone());
            return;
        }
        todo!()
    }

    pub fn set_tz(&self, tz: &str) {
        #[cfg(any(test, feature = "testing"))]
        if self.0.script.is_some() {
            return;
        }
        todo!()
    }

    /// Alice hears the phrase, answers and does what she wants done herself.
    /// `Done` or `Failed` is the last event; dropping the receiver cancels.
    pub fn voice_turn(&self, audio: Blocks) -> mpsc::UnboundedReceiver<TurnEvent> {
        scripted!(self, script => script.voice_turn(audio));
        todo!()
    }

    /// Alice as ears only: the text so far, and whether it is the last.
    pub fn hear(
        &self,
        audio: Blocks,
    ) -> mpsc::UnboundedReceiver<Result<(String, bool), ProviderError>> {
        scripted!(self, script => script.hear(audio));
        todo!()
    }

    /// Alice as a voice only; the sound goes to `out` as it comes.
    pub async fn speak(
        &self,
        text: &str,
        voice: &str,
        speed: f64,
        out: &PcmTx,
    ) -> Result<(), ProviderError> {
        scripted!(self, script => script.speak(text, voice, out));
        todo!()
    }

    /// Alice answers a text. With `act` she also does what it asks for, or
    /// gives `Declined` with nothing done.
    pub async fn ask(
        &self,
        text: &str,
        act: bool,
        within: Duration,
    ) -> Result<Reply, ProviderError> {
        scripted!(self, script => script.ask(text, act));
        todo!()
    }

    /// The music chosen for alarms in the app.
    pub async fn alarm_melody(&self) -> Option<Stream> {
        scripted!(self, script => script.alarm_melody());
        todo!()
    }

    /// Looks and changes nothing: no token is refreshed.
    pub async fn check(p: &Profile, gate: &Gate) -> Report {
        todo!()
    }

    #[cfg(any(test, feature = "testing"))]
    pub(crate) fn scripted(script: crate::testing::Scripted) -> Self {
        Self(Arc::new(Inner {
            status: watch::channel(script.status.clone()).0,
            script: Some(script),
        }))
    }
}
