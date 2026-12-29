//! The chain as the engines not rewritten yet walk it.

use tokio::time::Instant;

use stationd_core::ProviderError;

pub use crate::fallback::{Attempt, ChainError, Cooldowns, Success, cooldown_for};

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
    use std::time::Duration;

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
