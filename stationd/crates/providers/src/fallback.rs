//! Ordered fallback over provider routes.
//!
//! Routes are tried in configured order. A route that hits a rate limit or
//! fails in a way likely to repeat is put on cooldown and moved behind the
//! healthy ones until the cooldown expires, so a limited free model does not
//! cost a round trip on every request.

use std::collections::HashMap;
use std::fmt;
use std::sync::Mutex;
use std::time::Duration;

use tokio::time::Instant;

use stationd_core::ProviderError;
use stationd_helpers::lock;

/// Names a route in the log, in a turn's steps and for its rest:
/// `openrouter/deepseek/…`, `alice`.
pub type Key = String;

const DEFAULT_RATE_LIMIT_COOLDOWN: Duration = Duration::from_secs(60);
const MAX_COOLDOWN: Duration = Duration::from_secs(600);
const TRANSIENT_COOLDOWN: Duration = Duration::from_secs(20);
const MISCONFIGURED_COOLDOWN: Duration = Duration::from_secs(300);

/// How long a route should rest after `err`, if at all.
pub fn cooldown_for(err: &ProviderError) -> Option<Duration> {
    match err {
        ProviderError::RateLimited { retry_after } => Some(
            retry_after
                .unwrap_or(DEFAULT_RATE_LIMIT_COOLDOWN)
                .min(MAX_COOLDOWN),
        ),
        ProviderError::Status { status, .. } => match status {
            401..=404 => Some(MISCONFIGURED_COOLDOWN),
            500.. => Some(TRANSIENT_COOLDOWN),
            _ => None,
        },
        ProviderError::NoCredits => Some(MISCONFIGURED_COOLDOWN),
        ProviderError::Timeout | ProviderError::Transport(_) => Some(TRANSIENT_COOLDOWN),
        ProviderError::BadResponse(_)
        | ProviderError::NoSpeech
        | ProviderError::Unsure(_)
        | ProviderError::Declined(_) => None,
    }
}

/// How each route answered last and how long it rests, shared between requests.
#[derive(Debug, Default)]
pub struct Cooldowns {
    last: Mutex<HashMap<Key, Last>>,
}

#[derive(Debug, Clone)]
pub(crate) struct Last {
    pub(crate) error: Option<ProviderError>,
    until: Instant,
}

impl Last {
    pub(crate) fn rests(&self, now: Instant) -> Option<Duration> {
        self.until
            .checked_duration_since(now)
            .filter(|rest| !rest.is_zero())
    }
}

impl Cooldowns {
    pub fn is_cooling(&self, route: &str, now: Instant) -> bool {
        self.last(route).is_some_and(|l| l.rests(now).is_some())
    }

    pub(crate) fn last(&self, route: &str) -> Option<Last> {
        lock(&self.last).get(route).cloned()
    }

    /// Remaining cooldown per route, for status reporting.
    pub fn snapshot(&self, now: Instant) -> Vec<(Key, Duration)> {
        let mut out: Vec<_> = lock(&self.last)
            .iter()
            .filter_map(|(route, last)| Some((route.clone(), last.rests(now)?)))
            .collect();
        out.sort();
        out
    }

    pub fn record(&self, route: &str, outcome: Result<(), &ProviderError>, now: Instant) {
        let error = outcome.err().cloned();
        let rest = error.as_ref().and_then(cooldown_for).unwrap_or_default();
        let until = now + rest;
        lock(&self.last).insert(route.to_owned(), Last { error, until });
    }

    /// The routes of `provider` start anew: it has another key or address.
    pub(crate) fn forget(&self, provider: &str) {
        lock(&self.last).retain(|route, _| {
            let rest = route.strip_prefix(provider);
            !rest.is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        });
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Attempt {
    pub route: Key,
    pub error: ProviderError,
}

/// Every route failed.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub struct ChainError(pub Vec<Attempt>);

impl fmt::Display for ChainError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("all routes failed")?;
        for a in &self.0 {
            write!(f, "; {}: {}", a.route, a.error)?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Success<T> {
    pub value: T,
    pub route: Key,
    /// Routes that failed before `route` succeeded.
    pub failures: Vec<Attempt>,
}

/// Walks the routes of a stage until one answers: the healthy ones first, then
/// the resting ones as a last resort. A loop and not a callback: a borrowing
/// async closure cannot be sent to another thread.
///
/// ```ignore
/// let mut chain = Chain::new(order, engines.cooldowns());
/// while let Some(route) = chain.next() {
///     match ask(&route).await {
///         Ok(value) => return Ok(chain.done(value)),
///         Err(error) => chain.failed(error),
///     }
/// }
/// Err(chain.give_up())
/// ```
pub struct Chain<'a, R> {
    cool: &'a Cooldowns,
    left: std::vec::IntoIter<(Key, R)>,
    asked: Key,
    failures: Vec<Attempt>,
}

impl<'a, R> Chain<'a, R> {
    pub fn new(mut order: Vec<(Key, R)>, cool: &'a Cooldowns) -> Self {
        let now = Instant::now();
        order.sort_by_cached_key(|(key, _)| cool.is_cooling(key, now));
        Self {
            cool,
            left: order.into_iter(),
            asked: Key::new(),
            failures: Vec::new(),
        }
    }

    /// The next route to ask.
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> Option<R> {
        let (key, route) = self.left.next()?;
        self.asked = key;
        Some(route)
    }

    /// The route asked last failed.
    pub fn failed(&mut self, error: ProviderError) {
        self.cool.record(&self.asked, Err(&error), Instant::now());
        self.failures.push(Attempt {
            route: self.asked.clone(),
            error,
        });
    }

    /// The route asked last answered with `value`.
    pub fn done<T>(self, value: T) -> Success<T> {
        self.cool.record(&self.asked, Ok(()), Instant::now());
        Success {
            value,
            route: self.asked,
            failures: self.failures,
        }
    }

    /// Nobody answered.
    pub fn give_up(self) -> ChainError {
        ChainError(self.failures)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn limited() -> ProviderError {
        ProviderError::RateLimited {
            retry_after: Some(Duration::from_secs(30)),
        }
    }

    fn status(code: u16) -> ProviderError {
        ProviderError::Status {
            status: code,
            body: String::new(),
        }
    }

    #[test]
    fn cooldown_policy() {
        assert_eq!(cooldown_for(&limited()), Some(Duration::from_secs(30)));
        let unbounded = ProviderError::RateLimited {
            retry_after: Some(Duration::from_secs(86_400)),
        };
        assert_eq!(cooldown_for(&unbounded), Some(MAX_COOLDOWN));
        let unknown = ProviderError::RateLimited { retry_after: None };
        assert_eq!(cooldown_for(&unknown), Some(DEFAULT_RATE_LIMIT_COOLDOWN));
        assert_eq!(cooldown_for(&status(401)), Some(MISCONFIGURED_COOLDOWN));
        assert_eq!(
            cooldown_for(&ProviderError::NoCredits),
            Some(MISCONFIGURED_COOLDOWN)
        );
        assert_eq!(cooldown_for(&status(503)), Some(TRANSIENT_COOLDOWN));
        assert_eq!(
            cooldown_for(&ProviderError::Timeout),
            Some(TRANSIENT_COOLDOWN)
        );
        assert_eq!(cooldown_for(&status(400)), None);
        assert_eq!(cooldown_for(&ProviderError::BadResponse("x".into())), None);
    }

    fn order(keys: &[&str]) -> Vec<(Key, usize)> {
        let numbered = keys.iter().enumerate();
        numbered.map(|(i, k)| ((*k).to_owned(), i)).collect()
    }

    #[tokio::test(start_paused = true)]
    async fn a_failed_route_rests_and_goes_last() {
        let cool = Cooldowns::default();
        let mut chain = Chain::new(order(&["a", "b"]), &cool);
        assert_eq!(chain.next(), Some(0));
        chain.failed(ProviderError::Timeout);
        assert_eq!(chain.next(), Some(1));
        let done = chain.done("said");
        assert_eq!((done.value, done.route.as_str()), ("said", "b"));
        assert_eq!(done.failures[0].route, "a");

        let mut chain = Chain::new(order(&["a", "b"]), &cool);
        assert_eq!(chain.next(), Some(1), "the resting one is last");
        tokio::time::advance(TRANSIENT_COOLDOWN).await;
        let mut chain = Chain::new(order(&["a", "b"]), &cool);
        assert_eq!(chain.next(), Some(0));
        chain.failed(ProviderError::NoCredits);
        assert_eq!(chain.next(), Some(1));
        chain.failed(ProviderError::Timeout);
        assert_eq!(chain.next(), None);
        assert_eq!(chain.give_up().0.len(), 2);
    }

    #[tokio::test]
    async fn a_chain_runs_in_a_spawned_task_with_borrowed_state() {
        let task = tokio::spawn(async {
            let cool = Cooldowns::default();
            let mut said = String::new();
            let mut on_text = |piece: &str| said.push_str(piece);
            let mut chain = Chain::new(order(&["a"]), &cool);
            while chain.next().is_some() {
                tokio::task::yield_now().await;
                on_text("да");
            }
            said
        });
        assert_eq!(task.await.unwrap(), "да");
    }

    #[test]
    fn a_provider_that_changed_starts_anew() {
        let cool = Cooldowns::default();
        let now = Instant::now();
        for route in ["home/a", "home", "home2/a"] {
            cool.record(route, Err(&status(401)), now);
        }
        cool.forget("home");
        assert_eq!(cool.snapshot(now).len(), 1);
        assert!(cool.is_cooling("home2/a", now));
        cool.record("home2/a", Ok(()), now);
        assert!(cool.last("home2/a").unwrap().error.is_none());
    }
}
