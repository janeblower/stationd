//! Ordered fallback over provider routes.
//!
//! Routes are tried in configured order. A route that hits a rate limit or
//! fails in a way likely to repeat is put on cooldown and moved behind the
//! healthy ones until the cooldown expires, so a limited free model does not
//! cost a round trip on every request.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use tokio::time::Instant;

use crate::providers::ProviderError;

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
        ProviderError::BadResponse(_) => None,
    }
}

/// Cooldown deadlines per route label, shared between requests.
#[derive(Default)]
pub struct Cooldowns {
    until: Mutex<HashMap<String, Instant>>,
}

impl Cooldowns {
    pub fn is_cooling(&self, route: &str, now: Instant) -> bool {
        self.lock().get(route).is_some_and(|until| *until > now)
    }

    /// Remaining cooldown per route, for status reporting.
    pub fn snapshot(&self, now: Instant) -> Vec<(String, Duration)> {
        let mut out: Vec<_> = self
            .lock()
            .iter()
            .filter(|(_, until)| **until > now)
            .map(|(route, until)| (route.clone(), *until - now))
            .collect();
        out.sort();
        out
    }

    pub(crate) fn record(&self, route: &str, outcome: Result<(), &ProviderError>, now: Instant) {
        let mut until = self.lock();
        match outcome.err().and_then(cooldown_for) {
            Some(rest) => {
                until.insert(route.to_owned(), now + rest);
            }
            None => {
                until.remove(route);
            }
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Instant>> {
        self.until.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Attempt {
    pub route: String,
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
    pub route: String,
    /// Routes that failed before `route` succeeded.
    pub failures: Vec<Attempt>,
}

/// Healthy routes first in configured order, then cooling ones as a last resort.
fn attempt_order(cooling: &[bool]) -> Vec<usize> {
    let healthy = cooling.iter().enumerate().filter(|(_, c)| !**c);
    let resting = cooling.iter().enumerate().filter(|(_, c)| **c);
    healthy.chain(resting).map(|(i, _)| i).collect()
}

pub async fn run<'a, R, T, F, Fut>(
    routes: &'a [R],
    label: impl Fn(&R) -> String,
    cooldowns: &Cooldowns,
    mut call: F,
) -> Result<Success<T>, ChainError>
where
    F: FnMut(&'a R) -> Fut,
    Fut: Future<Output = Result<T, ProviderError>>,
{
    let labels: Vec<String> = routes.iter().map(&label).collect();
    let now = Instant::now();
    let cooling: Vec<bool> = labels
        .iter()
        .map(|l| cooldowns.is_cooling(l, now))
        .collect();
    let mut failures = Vec::new();
    for i in attempt_order(&cooling) {
        let route = &labels[i];
        let result = call(&routes[i]).await;
        cooldowns.record(route, result.as_ref().map(|_| ()), Instant::now());
        match result {
            Ok(value) => {
                return Ok(Success {
                    value,
                    route: route.clone(),
                    failures,
                });
            }
            Err(error) => failures.push(Attempt {
                route: route.clone(),
                error,
            }),
        }
    }
    Err(ChainError(failures))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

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

    #[test]
    fn cooling_routes_go_last() {
        assert_eq!(attempt_order(&[true, false, true, false]), vec![1, 3, 0, 2]);
        assert_eq!(attempt_order(&[false, false]), vec![0, 1]);
    }

    async fn run_scripted(
        routes: &[&'static str],
        cooldowns: &Cooldowns,
        script: impl Fn(&str) -> Result<u32, ProviderError>,
    ) -> (Result<Success<u32>, ChainError>, Vec<String>) {
        let calls = RefCell::new(Vec::new());
        let result = run(
            routes,
            |r| r.to_string(),
            cooldowns,
            |r| {
                calls.borrow_mut().push(r.to_string());
                let out = script(r);
                async move { out }
            },
        )
        .await;
        (result, calls.into_inner())
    }

    #[tokio::test(start_paused = true)]
    async fn falls_back_and_remembers_rate_limits() {
        let cd = Cooldowns::default();
        let script = |r: &str| if r == "free" { Err(limited()) } else { Ok(7) };
        let (res, calls) = run_scripted(&["free", "paid"], &cd, script).await;
        let ok = res.unwrap();
        assert_eq!((ok.value, ok.route.as_str()), (7, "paid"));
        assert_eq!(ok.failures[0].route, "free");
        assert_eq!(calls, ["free", "paid"]);

        let (_, calls) = run_scripted(&["free", "paid"], &cd, script).await;
        assert_eq!(calls, ["paid"], "cooling route is not tried first");

        tokio::time::advance(Duration::from_secs(31)).await;
        let (_, calls) = run_scripted(&["free", "paid"], &cd, |_| Ok(1)).await;
        assert_eq!(calls, ["free"], "route is back after its cooldown");
        assert!(cd.snapshot(Instant::now()).is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn cooling_routes_are_still_a_last_resort() {
        let cd = Cooldowns::default();
        run_scripted(&["a"], &cd, |_| Err(limited()))
            .await
            .0
            .unwrap_err();
        let (res, calls) = run_scripted(&["a", "b"], &cd, |r| {
            if r == "b" { Err(status(503)) } else { Ok(2) }
        })
        .await;
        assert_eq!(res.unwrap().route, "a");
        assert_eq!(calls, ["b", "a"]);
    }

    #[tokio::test(start_paused = true)]
    async fn reports_every_failure() {
        let cd = Cooldowns::default();
        let (res, _) = run_scripted(&["a", "b"], &cd, |r| {
            if r == "a" {
                Err(ProviderError::Timeout)
            } else {
                Err(status(400))
            }
        })
        .await;
        let err = res.unwrap_err();
        assert_eq!(err.0.len(), 2);
        assert_eq!(
            err.to_string(),
            "all routes failed; a: timed out; b: http 400: "
        );
        let cooling: Vec<_> = cd
            .snapshot(Instant::now())
            .into_iter()
            .map(|c| c.0)
            .collect();
        assert_eq!(cooling, ["a"], "a client error does not bench the route");
    }
}
