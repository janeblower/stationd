use std::time::Duration;

use stationd_helpers::audio::AudioError;
use stationd_helpers::http;
use stationd_helpers::legacy::http::TimedOut;

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum ProviderError {
    #[error("rate limited")]
    RateLimited { retry_after: Option<Duration> },
    #[error("no credits left")]
    NoCredits,
    #[error("http {status}: {body}")]
    Status { status: u16, body: String },
    #[error("timed out")]
    Timeout,
    #[error("transport: {0}")]
    Transport(String),
    #[error("bad response: {0}")]
    BadResponse(String),
    #[error("no speech")]
    NoSpeech,
    /// What was heard, not surely enough.
    #[error("unsure of {0:?}")]
    Unsure(String),
    /// Alice will not answer this; nothing was done.
    #[error("declined: {0}")]
    Declined(String),
}

/// What recognition heard.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Transcript {
    pub text: String,
    /// An offline recognizer's confidence: closer to zero is surer.
    pub score: Option<f64>,
}

impl From<http::Error> for ProviderError {
    fn from(err: http::Error) -> Self {
        match err {
            http::Error::Status { code: 402, .. } => Self::NoCredits,
            http::Error::Status {
                code: 429,
                retry_after,
                ..
            } => Self::RateLimited { retry_after },
            http::Error::Status { code, body, .. } => Self::Status { status: code, body },
            http::Error::Timeout => Self::Timeout,
            http::Error::TooLarge => Self::BadResponse(err.to_string()),
            http::Error::Transport(why) => Self::Transport(why),
        }
    }
}

impl From<reqwest::Error> for ProviderError {
    fn from(err: reqwest::Error) -> Self {
        http::Error::from(err).into()
    }
}

impl From<AudioError> for ProviderError {
    fn from(err: AudioError) -> Self {
        Self::BadResponse(err.to_string())
    }
}

impl From<TimedOut> for ProviderError {
    fn from(_: TimedOut) -> Self {
        Self::Timeout
    }
}
