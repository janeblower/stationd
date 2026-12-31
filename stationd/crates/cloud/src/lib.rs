//! Alice without Yandex's programs.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use stationd_core::{Blocks, PcmRx, PcmTx, Profile, ProviderError, Speaker, Stream};
use stationd_helpers::gate::Gate;
use tokio::sync::{mpsc, oneshot, watch};

mod actions;
mod auth;
mod backend;
mod check;
mod glagol;
mod identity;
mod keymaster;
mod live;
mod mdns;
mod memory;
mod proto;
mod quiet;
mod remote;
mod request;
mod session;
mod sync;
#[cfg(any(test, feature = "testing"))]
pub mod testing;
#[cfg(test)]
mod tests;
mod turn;

use identity::{Identity, Net};
use live::{Live, Parts};

/// Alice. Cheap to clone; every clone is the same session.
#[derive(Clone)]
pub struct Cloud(Inner);

#[derive(Clone)]
enum Inner {
    Live(Arc<Live>),
    #[cfg(any(test, feature = "testing"))]
    Scripted(Arc<testing::Scripted>),
}

/// The same call to the session or to the script of a test.
macro_rules! each {
    ($cloud:expr, $inner:ident => $call:expr) => {
        match &$cloud.0 {
            Inner::Live($inner) => $call,
            #[cfg(any(test, feature = "testing"))]
            Inner::Scripted($inner) => $call,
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
    /// The cloud confirmed the wake word (`SpotterValidation { result: 1 }`).
    Validated,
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
        let (identity, broken) = match Identity::of(p) {
            Ok(identity) => (identity, None),
            Err(err) => (Identity::new(p, String::new()), Some(format!("{err:#}"))),
        };
        let live = Live::start(Parts {
            dir: dir.to_owned(),
            identity,
            broken,
            net: Net::new(gate),
            account: auth::STORAGE.into(),
            speaker,
            tz: tz.to_owned(),
        });
        live.enable(enabled);
        Self(Inner::Live(live))
    }

    pub fn status(&self) -> watch::Receiver<Status> {
        each!(self, inner => inner.status.subscribe())
    }

    pub fn enable(&self, on: bool) {
        each!(self, inner => inner.enable(on));
    }

    pub fn set_tz(&self, tz: &str) {
        each!(self, inner => inner.set_tz(tz));
    }

    /// Alice hears the phrase, answers and does what she wants done herself.
    /// When `spotter` is `Some((phrase, pre_roll))`, online `SpotterValidation`
    /// is enabled: `pre_roll` is sent before `SpotterEnd`, followed by `audio`.
    /// `Done` or `Failed` is the last event; dropping the receiver cancels.
    pub fn voice_turn(
        &self,
        audio: Blocks,
        spotter: Option<(String, Vec<i16>)>,
    ) -> mpsc::UnboundedReceiver<TurnEvent> {
        each!(self, inner => inner.voice_turn(audio, spotter))
    }

    /// Alice as ears only: the text so far, and whether it is the last.
    pub fn hear(
        &self,
        audio: Blocks,
    ) -> mpsc::UnboundedReceiver<Result<(String, bool), ProviderError>> {
        each!(self, inner => inner.hear(audio))
    }

    /// Alice as a voice only; the sound goes to `out` as it comes.
    pub async fn speak(
        &self,
        text: &str,
        voice: &str,
        speed: f64,
        out: &PcmTx,
    ) -> Result<(), ProviderError> {
        each!(self, inner => inner.speak(text, voice, speed, out).await)
    }

    /// Alice answers a text. With `act` she also does what it asks for, or
    /// gives `Declined` with nothing done.
    pub async fn ask(
        &self,
        text: &str,
        act: bool,
        within: Duration,
    ) -> Result<Reply, ProviderError> {
        each!(self, inner => inner.ask(text, act, within).await)
    }

    /// The music chosen for alarms in the app.
    pub async fn alarm_melody(&self) -> Option<Stream> {
        each!(self, inner => inner.alarm_melody().await)
    }

    /// Looks and changes nothing: no token is refreshed.
    pub async fn check(p: &Profile, gate: &Gate) -> Report {
        check::run(p, gate).await
    }
}
