//! The HTTP client and the time its answers may take.

use std::time::Duration;

use reqwest::Client;
use tokio::time::Instant;

/// Cloudflare in front of some providers rejects clients without a user agent.
pub const USER_AGENT: &str = concat!("stationd/", env!("CARGO_PKG_VERSION"));
/// Hard cap on a whole synthesis; pauses are bounded by the route timeout.
const SPEECH_LIMIT: Duration = Duration::from_secs(60);

pub fn http_client() -> reqwest::Result<Client> {
    Client::builder().user_agent(USER_AGENT).build()
}

/// When the next piece of audio must arrive: the first by the route
/// timeout, each later one within a pause of the same length.
pub struct Deadlines {
    pause: Duration,
    first_by: Instant,
    limit: Instant,
    heard: bool,
}

impl Deadlines {
    pub fn new(timeout_ms: u64) -> Self {
        let now = Instant::now();
        let pause = Duration::from_millis(timeout_ms);
        Self {
            pause,
            first_by: now + pause,
            limit: now + SPEECH_LIMIT,
            heard: false,
        }
    }

    pub fn next(&self) -> Instant {
        let by = if self.heard {
            Instant::now() + self.pause
        } else {
            self.first_by
        };
        by.min(self.limit)
    }

    pub fn heard(&mut self) {
        self.heard = true;
    }

    pub fn has_heard(&self) -> bool {
        self.heard
    }
}

#[derive(Debug, PartialEq, thiserror::Error)]
#[error("timed out")]
pub struct TimedOut;

pub async fn timeout_at<T>(
    deadline: Instant,
    work: impl Future<Output = T>,
) -> Result<T, TimedOut> {
    tokio::time::timeout_at(deadline, work)
        .await
        .map_err(|_| TimedOut)
}
