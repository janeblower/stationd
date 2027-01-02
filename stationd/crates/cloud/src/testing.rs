//! An Alice that answers from a script, for the tests of the other crates.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use stationd_core::{Blocks, Pcm, PcmTx, ProviderError, Stream};
use stationd_helpers::lock;
use tokio::sync::{mpsc, oneshot, watch};

use crate::{Cloud, Inner, Reply, Status, TurnEvent};

/// The answers to each kind of request, in turn. With none left a request fails
/// with `Transport`; a voice is then a short sound.
pub struct Script {
    pub status: Status,
    pub turns: VecDeque<Vec<Said>>,
    /// The last text of each [`Cloud::hear`].
    pub hear: VecDeque<Result<String, ProviderError>>,
    pub speak: VecDeque<Result<Pcm, ProviderError>>,
    pub ask: VecDeque<Result<Reply, ProviderError>>,
    pub melody: Option<Stream>,
}

impl Default for Script {
    /// Alice on line with nothing to say.
    fn default() -> Self {
        Self {
            status: Status::Online,
            turns: VecDeque::new(),
            hear: VecDeque::new(),
            speak: VecDeque::new(),
            ask: VecDeque::new(),
            melody: None,
        }
    }
}

/// A [`TurnEvent`] to come. They come once the phrase is over; after a speech
/// the rest waits for its `played`.
#[derive(Debug, Clone, PartialEq)]
pub enum Said {
    Validated,
    Heard(String),
    Rejected,
    Text(String),
    Speech { pcm: Pcm, level: Option<u8> },
    Done { listen_again: bool },
    Failed(ProviderError),
}

/// What Alice was sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Asked {
    /// Told once the phrase is over.
    Turn {
        samples: usize,
    },
    Hear {
        samples: usize,
    },
    Speak {
        text: String,
        voice: String,
    },
    Ask {
        text: String,
        act: bool,
    },
    Melody,
}

pub type Sent = Arc<Mutex<Vec<Asked>>>;

pub async fn server(script: Script) -> (Cloud, Sent) {
    let sent = Sent::default();
    let scripted = Scripted {
        status: watch::channel(script.status.clone()).0,
        script: Mutex::new(script),
        sent: sent.clone(),
    };
    (Cloud(Inner::Scripted(Arc::new(scripted))), sent)
}

pub(crate) struct Scripted {
    pub(crate) status: watch::Sender<Status>,
    script: Mutex<Script>,
    sent: Sent,
}

fn exhausted() -> ProviderError {
    ProviderError::Transport("the script has no answer left".into())
}

async fn samples(mut audio: Blocks) -> usize {
    let mut samples = 0;
    while let Some(block) = audio.recv().await {
        samples += block.len();
    }
    samples
}

impl Scripted {
    pub(crate) fn enable(&self, on: bool) {
        let status = if on {
            lock(&self.script).status.clone()
        } else {
            Status::Off
        };
        self.status.send_replace(status);
    }

    pub(crate) fn set_tz(&self, _: &str) {}

    pub(crate) fn voice_turn(
        &self,
        audio: Blocks,
        _spotter: Option<(&'static str, Vec<i16>)>,
    ) -> mpsc::UnboundedReceiver<TurnEvent> {
        let turn = lock(&self.script).turns.pop_front();
        let turn = turn.unwrap_or_else(|| vec![Said::Failed(exhausted())]);
        let sent = self.sent.clone();
        let (events, rx) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            let samples = samples(audio).await;
            lock(&sent).push(Asked::Turn { samples });
            for said in turn {
                let (event, played) = event(said);
                if events.send(event).is_err() {
                    return;
                }
                if let Some(played) = played {
                    let _ = played.await;
                }
            }
        });
        rx
    }

    pub(crate) fn hear(
        &self,
        audio: Blocks,
    ) -> mpsc::UnboundedReceiver<Result<(String, bool), ProviderError>> {
        let heard = lock(&self.script).hear.pop_front();
        let heard = heard.unwrap_or_else(|| Err(exhausted()));
        let sent = self.sent.clone();
        let (texts, rx) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            let samples = samples(audio).await;
            lock(&sent).push(Asked::Hear { samples });
            let _ = texts.send(heard.map(|text| (text, true)));
        });
        rx
    }

    pub(crate) async fn speak(
        &self,
        text: &str,
        voice: &str,
        _speed: f64,
        out: &PcmTx,
    ) -> Result<(), ProviderError> {
        lock(&self.sent).push(Asked::Speak {
            text: text.into(),
            voice: voice.into(),
        });
        let beep = || Pcm {
            rate: 48_000,
            samples: vec![2; 480],
        };
        let next = lock(&self.script).speak.pop_front();
        let _ = out.send(next.unwrap_or_else(|| Ok(beep()))?);
        Ok(())
    }

    pub(crate) async fn ask(
        &self,
        text: &str,
        act: bool,
        _within: Duration,
    ) -> Result<Reply, ProviderError> {
        lock(&self.sent).push(Asked::Ask {
            text: text.into(),
            act,
        });
        let next = lock(&self.script).ask.pop_front();
        next.unwrap_or_else(|| Err(exhausted()))
    }

    pub(crate) async fn alarm_melody(&self) -> Option<Stream> {
        lock(&self.sent).push(Asked::Melody);
        lock(&self.script).melody.clone()
    }
}

fn event(said: Said) -> (TurnEvent, Option<oneshot::Receiver<()>>) {
    match said {
        Said::Validated => (TurnEvent::Validated, None),
        Said::Heard(text) => (TurnEvent::Heard { text, last: true }, None),
        Said::Rejected => (TurnEvent::Rejected, None),
        Said::Text(text) => (TurnEvent::Text(text), None),
        Said::Speech { pcm, level } => {
            let (tx, audio) = mpsc::unbounded_channel();
            let _ = tx.send(pcm);
            let (played, over) = oneshot::channel();
            let speech = TurnEvent::Speech {
                audio,
                level,
                played,
            };
            (speech, Some(over))
        }
        Said::Done { listen_again } => (TurnEvent::Done { listen_again }, None),
        Said::Failed(err) => (TurnEvent::Failed(err), None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_scripted_turn_waits_for_the_phrase_and_for_the_speech() {
        let pcm = Pcm {
            rate: 48_000,
            samples: vec![3],
        };
        let turn = vec![
            Said::Heard("привет".into()),
            Said::Speech {
                pcm: pcm.clone(),
                level: None,
            },
            Said::Done { listen_again: true },
        ];
        let (alice, sent) = server(Script {
            turns: [turn].into(),
            ..Script::default()
        })
        .await;
        let (tx, audio) = mpsc::unbounded_channel();
        let mut events = alice.voice_turn(audio, None);
        tx.send(vec![0; 512].into()).unwrap();
        assert!(events.try_recv().is_err());
        drop(tx);
        assert!(matches!(
            events.recv().await,
            Some(TurnEvent::Heard { last: true, .. })
        ));
        let Some(TurnEvent::Speech {
            mut audio, played, ..
        }) = events.recv().await
        else {
            panic!("no speech");
        };
        assert_eq!(audio.recv().await, Some(pcm));
        tokio::task::yield_now().await;
        assert!(events.try_recv().is_err());
        played.send(()).unwrap();
        assert!(matches!(
            events.recv().await,
            Some(TurnEvent::Done { listen_again: true })
        ));
        assert_eq!(*lock(&sent), [Asked::Turn { samples: 512 }]);

        alice.enable(false);
        assert_eq!(*alice.status().borrow(), Status::Off);
    }
}
