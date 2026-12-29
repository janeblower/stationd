use std::sync::Arc;
use std::time::Duration;

use futures_util::future::BoxFuture;
use tokio::sync::mpsc;

/// The phrase after a wake word, still being said.
pub struct Spot {
    pub phrase: BoxFuture<'static, Result<Phrase, String>>,
    /// The audio of [`Phrase::pcm`] as it comes.
    pub audio: mpsc::UnboundedReceiver<Arc<[i16]>>,
    /// Whether the word was found around the hit, told while the phrase is heard: a
    /// false one is dropped before anything is answered.
    pub verdict: Option<BoxFuture<'static, bool>>,
    /// Started by the action button: while busy, it stops instead.
    pub button: bool,
}

/// What was said after the wake word.
pub struct Phrase {
    /// 16 kHz mono, from a little before the wake event.
    pub pcm: Vec<i16>,
    pub end: End,
    /// Audio taken after the wake event.
    pub listened: Duration,
    pub speech: Duration,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    /// Speech, then silence.
    Spoken,
    /// No speech in time.
    Silent,
    /// Still loud at the longest a phrase may be: talk around, or the radio.
    Cut,
}
