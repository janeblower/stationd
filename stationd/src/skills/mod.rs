//! Tools the model may call while answering: weather, Home Assistant,
//! timers and reminders.

use std::sync::Arc;
use std::time::Duration;

use reqwest::Client;
use serde_json::{Value, json};

use crate::config;
use crate::providers::ToolCall;
use crate::schedule::Schedule;

mod home;
mod timers;
mod weather;

use home::Home;
use weather::Weather;

pub struct Skills {
    timeout: Duration,
    weather: Option<Weather>,
    home: Option<Home>,
    pub(crate) schedule: Option<Arc<Schedule>>,
}

impl Skills {
    pub fn new(config: Option<&config::Skills>, http: &Client) -> Self {
        Self {
            timeout: Duration::from_millis(config.map_or(0, |c| c.timeout_ms)),
            weather: config
                .and_then(|c| c.weather.clone())
                .map(|w| Weather::new(http.clone(), w)),
            home: config
                .and_then(|c| c.home_assistant.clone())
                .map(|h| Home::new(http.clone(), h)),
            schedule: None,
        }
    }

    /// The tools to offer the model now; Home Assistant only once its token
    /// is there, so a missing token costs no prompt tokens or round trips.
    pub async fn definitions(&self) -> Vec<Value> {
        let mut tools: Vec<Value> = self.weather.iter().map(Weather::definition).collect();
        if self.schedule.is_some() {
            tools.extend(timers::definitions());
        }
        if let Some(home) = self.home.as_ref().filter(|h| h.available()) {
            // Without the list the model still has ha_find.
            let catalog = tokio::time::timeout(self.timeout, home.catalog())
                .await
                .ok()
                .and_then(Result::ok);
            tools.extend(home.definitions(catalog.as_deref()));
        }
        tools
    }

    /// Runs `call` and returns its result for the model. Failures come back
    /// as `{"error": ...}`, so the model can still answer.
    pub async fn run(&self, call: &ToolCall) -> String {
        let work = self.dispatch(call);
        let result = match tokio::time::timeout(self.timeout, work).await {
            Ok(Ok(value)) => return value.to_string(),
            Ok(Err(err)) => format!("{err:#}"),
            Err(_) => "timed out".to_owned(),
        };
        json!({ "error": result }).to_string()
    }

    async fn dispatch(&self, call: &ToolCall) -> anyhow::Result<Value> {
        let name = call.function.name.as_str();
        let args: Value = match call.function.arguments.trim() {
            "" => json!({}),
            text => serde_json::from_str(text)?,
        };
        if let Some(schedule) = &self.schedule
            && timers::definitions()
                .iter()
                .any(|d| d["function"]["name"] == name)
        {
            return timers::call(schedule, name, &args);
        }
        match (name, &self.weather, &self.home) {
            ("get_weather", Some(weather), _) => weather.get(&args).await,
            (_, _, Some(home)) if name.starts_with("ha_") => home.call(name, &args).await,
            _ => anyhow::bail!("no such tool: {name}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::FunctionCall;

    fn call(name: &str, arguments: &str) -> ToolCall {
        ToolCall {
            id: "c".into(),
            kind: "function".into(),
            function: FunctionCall {
                name: name.into(),
                arguments: arguments.into(),
            },
        }
    }

    #[tokio::test]
    async fn no_config_means_no_tools() {
        let skills = Skills::new(None, &Client::new());
        assert!(skills.definitions().await.is_empty());
        let out: Value =
            serde_json::from_str(&skills.run(&call("get_weather", "{}")).await).unwrap();
        assert!(out["error"].as_str().unwrap().contains("no such tool"));
    }

    #[tokio::test]
    async fn timer_tools_appear_with_a_schedule() {
        let mut skills = Skills::new(None, &Client::new());
        let schedule = Schedule::load(None, jiff::tz::TimeZone::UTC).unwrap();
        let schedule = Arc::new(schedule);
        let _rx = schedule.subscribe();
        skills.schedule = Some(schedule.clone());
        let names: Vec<Value> = skills
            .definitions()
            .await
            .iter()
            .map(|d| d["function"]["name"].clone())
            .collect();
        assert_eq!(
            names,
            ["set_timer", "set_reminder", "list_timers", "cancel_timer"]
        );
        let set: Value =
            serde_json::from_str(&skills.run(&call("set_timer", r#"{"seconds": 300}"#)).await)
                .unwrap();
        assert_eq!(
            (set["id"].as_u64(), set["seconds_left"].as_i64()),
            (Some(1), Some(300))
        );
        let list: Value =
            serde_json::from_str(&skills.run(&call("list_timers", "")).await).unwrap();
        assert_eq!(list["items"][0]["kind"], "timer");
        let gone = skills.run(&call("cancel_timer", r#"{"id": 1}"#)).await;
        assert!(!gone.contains("error"), "{gone}");
        let missing = skills.run(&call("cancel_timer", r#"{"id": 1}"#)).await;
        assert!(missing.contains("error"), "{missing}");
    }

    #[tokio::test]
    async fn home_tools_appear_with_the_token_and_bad_arguments_are_errors() {
        let token = std::env::temp_dir().join(format!("stationd-ha-{}", uuid::Uuid::new_v4()));
        let config = config::Skills {
            timeout_ms: 1_000,
            weather: None,
            home_assistant: Some(config::HomeAssistantSkill {
                base_url: "http://127.0.0.1:9".into(),
                token_file: token.display().to_string(),
                domains: vec!["light".into()],
                cache_s: 30,
            }),
        };
        let skills = Skills::new(Some(&config), &Client::new());
        assert!(skills.definitions().await.is_empty());
        std::fs::write(&token, "t").unwrap();
        let names: Vec<Value> = skills
            .definitions()
            .await
            .iter()
            .map(|d| d["function"]["name"].clone())
            .collect();
        assert_eq!(names, ["ha_find", "ha_state", "ha_call"]);
        let out = skills.run(&call("ha_find", "{not json")).await;
        assert!(out.contains("error"), "{out}");
        std::fs::remove_file(token).unwrap();
    }
}
