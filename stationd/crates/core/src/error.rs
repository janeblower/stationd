use std::time::Duration;

use stationd_helpers::audio::AudioError;
use stationd_helpers::http::TimedOut;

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
}

impl From<reqwest::Error> for ProviderError {
    fn from(err: reqwest::Error) -> Self {
        if err.is_timeout() {
            Self::Timeout
        } else {
            Self::Transport(err.without_url().to_string())
        }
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
