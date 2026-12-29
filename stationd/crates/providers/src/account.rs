//! What is left on the account of a key.

use reqwest::Method;
use serde_json::{Map, Value};
use stationd_core::ProviderError;

use crate::Account;
use crate::api::{Api, bad, json};

/// Dollars left, if the key may know, and the limits of the key.
pub(crate) type Left = (Option<f64>, Value);

pub(crate) async fn check(api: &Api, account: Account) -> Result<Left, ProviderError> {
    match account {
        Account::OpenRouter => openrouter(api).await,
        Account::CommandCode => commandcode(api).await,
    }
}

async fn openrouter(api: &Api) -> Result<Left, ProviderError> {
    let (key, credits) = tokio::join!(
        json(api.request(Method::GET, "key")),
        json(api.request(Method::GET, "credits"))
    );
    let key = key?;
    let data = key.get("data").ok_or_else(|| bad("no data in the key"))?;
    // Ids and the label stay out.
    let mut limits = pick(
        data,
        &[
            "limit",
            "limit_remaining",
            "limit_reset",
            "usage_daily",
            "usage_weekly",
            "usage_monthly",
            "free_model_daily_requests",
        ],
    );
    if let Some(at) = data.pointer("/effective_budget/resets_at") {
        limits.insert("resets_at".into(), at.clone());
    }
    // Only some keys of an organization may see its credits.
    let balance = credits.ok().and_then(|c| {
        let field = |name: &str| c["data"][name].as_f64();
        let granted = field("grant_credits").unwrap_or(0.0) - field("grant_usage").unwrap_or(0.0);
        Some(field("total_credits")? - field("total_usage")? + granted.max(0.0))
    });
    Ok((balance, Value::Object(limits)))
}

/// From the undocumented endpoints behind `/usage` of CommandCode's CLI.
async fn commandcode(api: &Api) -> Result<Left, ProviderError> {
    let (credits, subscription) = tokio::join!(
        json(api.request(Method::GET, "/alpha/billing/credits")),
        json(api.request(Method::GET, "/alpha/billing/subscriptions"))
    );
    let credits = credits?;
    let left = ["monthlyCredits", "purchasedCredits", "freeCredits"];
    let left = left.iter().map(|k| credits["credits"][k].as_f64()).sum();
    let mut limits = Map::new();
    for (name, window) in [("five_hour", "fiveHour"), ("weekly", "weekly")] {
        if let Some(window) = credits["windowLimits"].get(window) {
            let kept = pick(window, &["used", "cap", "exceeded", "resetAt"]);
            limits.insert(name.into(), Value::Object(kept));
        }
    }
    // An account with bought credits only has no subscription.
    let subscription = subscription.unwrap_or_default();
    for (name, field) in [
        ("plan", "planId"),
        ("status", "status"),
        ("period_end", "currentPeriodEnd"),
    ] {
        if let Some(v) = subscription["data"].get(field) {
            limits.insert(name.into(), v.clone());
        }
    }
    Ok((left, Value::Object(limits)))
}

fn pick(from: &Value, names: &[&str]) -> Map<String, Value> {
    let names = names.iter();
    names
        .filter_map(|name| Some(((*name).to_owned(), from.get(name)?.clone())))
        .collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use wiremock::matchers::{header, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;
    use crate::api::tests::api;

    async fn mount(server: &MockServer, at: &str, body: Value) {
        Mock::given(path(at))
            .and(header("authorization", "Bearer k3y"))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(server)
            .await;
    }

    #[tokio::test]
    async fn openrouter_tells_the_balance_and_limits_without_ids() {
        let server = MockServer::start().await;
        let key = json!({"data": {
            "label": "sk-or-v1-abc...", "creator_user_id": "user_1", "limit": 10,
            "limit_remaining": 9.5, "usage_daily": 0.02,
            "effective_budget": {"resets_at": "2027-01-01T00:00:00.000Z"},
            "free_model_daily_requests": {"used": 545, "limit": 1000, "remaining": 455}}});
        mount(&server, "/key", key).await;
        let api = api("openrouter", &server);
        let limits = json!({
            "limit": 10, "limit_remaining": 9.5, "usage_daily": 0.02,
            "resets_at": "2027-01-01T00:00:00.000Z",
            "free_model_daily_requests": {"used": 545, "limit": 1000, "remaining": 455}});
        let left = check(&api, Account::OpenRouter).await.unwrap();
        assert_eq!(left, (None, limits.clone()), "a key that sees no credits");
        let credits = json!({"data": {"total_credits": 10.0, "total_usage": 2.5}});
        mount(&server, "/credits", credits).await;
        let left = check(&api, Account::OpenRouter).await.unwrap();
        assert_eq!(left, (Some(7.5), limits));
    }

    #[tokio::test]
    async fn commandcode_sums_credits_and_keeps_windows_and_the_period() {
        let server = MockServer::start().await;
        let window = json!({"used": 3, "cap": 35, "exceeded": false, "resetAt": 0});
        let credits = json!({
            "credits": {"monthlyCredits": 70, "purchasedCredits": 5, "freeCredits": 0.5},
            "windowLimits": {"limited": true, "weekly": window}});
        mount(&server, "/alpha/billing/credits", credits).await;
        let subscription = json!({"data": {"id": "sub_1", "userId": "u1", "status": "active",
            "planId": "goat", "currentPeriodEnd": "2027-01-04T01:55:54.000Z"}});
        mount(&server, "/alpha/billing/subscriptions", subscription).await;
        let api = Api {
            base: format!("{}/provider/v1", server.uri()),
            ..api("commandcode", &server)
        };
        let (balance, limits) = check(&api, Account::CommandCode).await.unwrap();
        assert_eq!(balance, Some(75.5));
        let expected = json!({"weekly": window, "plan": "goat", "status": "active",
                              "period_end": "2027-01-04T01:55:54.000Z"});
        assert_eq!(limits, expected);
    }
}
