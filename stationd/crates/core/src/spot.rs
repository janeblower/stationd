use std::time::Duration;

use tokio::sync::oneshot;

use crate::Blocks;

/// The phrase after a wake word, still being said.
#[derive(Debug)]
pub struct Spot {
    /// The wake word; `None` after the button or a follow-up question.
    pub word: Option<String>,
    /// 16 kHz mono wake-word pre-roll sent before `SpotterEnd` for online
    /// `SpotterValidation`; empty when triggered without a wake word.
    pub spotter_audio: Vec<i16>,
    /// The phrase as it comes, the pre-roll before it first; it closes with the
    /// phrase.
    pub audio: Blocks,
    pub phrase: oneshot::Receiver<Result<Phrase, String>>,
    /// Whether the word was really said, told while the phrase is heard. A
    /// sender gone without a word is a yes.
    pub verdict: oneshot::Receiver<bool>,
}

/// What was said after the wake word.
#[derive(Debug, Clone, PartialEq)]
pub struct Phrase {
    /// 16 kHz mono, what [`Spot::audio`] gave.
    pub pcm: Vec<i16>,
    pub end: End,
    /// Audio taken after the wake event.
    pub listened: Duration,
    pub speech: Duration,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    /// Speech, then silence.
    Silence,
    /// No speech in time.
    NoSpeech,
    /// Still loud at the longest a phrase may be: talk around, or the radio.
    TooLong,
}

/// A command word heard without the wake word.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Word {
    Stop,
    Pause,
    Quieter,
    Louder,
    Next,
}
