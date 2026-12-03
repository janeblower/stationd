//! Tools the model may call while answering: weather, news, Home Assistant,
//! timers and reminders, radio, volume.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use reqwest::Client;
use serde_json::{Value, json};

use crate::config;
use crate::providers::ToolCall;
use crate::schedule::Schedule;

mod home;
mod news;
mod radio;
mod timers;
mod volume;
mod weather;

use home::Home;
use news::News;
use weather::Weather;

pub struct Skills {
    timeout: Duration,
    weather: Option<Weather>,
    home: Option<Home>,
    news: Option<News>,
    radio: Option<config::RadioSkill>,
    disabled: BTreeSet<String>,
    pub(crate) schedule: Option<Arc<Schedule>>,
}

impl Skills {
    pub fn new(config: Option<&config::Skills>, http: &Client) -> Self {
        let timeout = Duration::from_millis(
            config.map_or_else(config::default_skill_timeout, |c| c.timeout_ms),
        );
        Self {
            timeout,
            weather: config
                .and_then(|c| c.weather.clone())
                .map(|w| Weather::new(http.clone(), w)),
            home: config
                .and_then(|c| c.home_assistant.clone())
                .map(|h| Home::new(http.clone(), h)),
            news: config
                .and_then(|c| c.news.clone())
                .map(|n| News::new(http.clone(), n, timeout)),
            radio: config.and_then(|c| c.radio.clone()),
            disabled: config.map(|c| c.disabled.clone()).unwrap_or_default(),
            schedule: None,
        }
    }

    /// The tools to offer the model now; Home Assistant only once its token
    /// is there, so a missing token costs no prompt tokens or round trips.
    pub async fn definitions(&self) -> Vec<Value> {
        let mut tools: Vec<Value> = self.weather.iter().map(Weather::definition).collect();
        if self.news.is_some() {
            tools.push(News::definition());
        }
        if self.schedule.is_some() {
            tools.extend(timers::definitions());
            tools.extend(volume::definitions());
            tools.extend(self.radio.iter().flat_map(radio::definitions));
        }
        if let Some(home) = self.home.as_ref().filter(|h| h.available()) {
            // Without the list the model still has ha_find.
            let catalog = tokio::time::timeout(self.timeout, home.catalog())
                .await
                .ok()
                .and_then(Result::ok);
            tools.extend(home.definitions(catalog.as_deref()));
        }
        tools.retain(|t| {
            t["function"]["name"]
                .as_str()
                .is_some_and(|n| self.enabled(n))
        });
        tools
    }

    /// Whether the skill behind `tool` is on; the timer list serves both
    /// timers and reminders.
    fn enabled(&self, tool: &str) -> bool {
        let on = |skill: &str| !self.disabled.contains(skill);
        match tool {
            "get_weather" => on("weather"),
            "get_news" => on("news"),
            "play_radio" | "stop_radio" => on("radio"),
            "set_timer" => on("timers"),
            "set_reminder" => on("reminders"),
            "list_timers" | "cancel_timer" => on("timers") || on("reminders"),
            _ if volume::is_tool(tool) => on("volume"),
            _ => true,
        }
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
        if !self.enabled(name) {
            anyhow::bail!("no such tool: {name}");
        }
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
        if let Some(schedule) = &self.schedule
            && volume::is_tool(name)
        {
            return volume::call(
                schedule,
                std::path::Path::new(volume::QUASAR_DATA),
                name,
                &args,
            );
        }
        if let (Some(schedule), Some(radio)) = (&self.schedule, &self.radio)
            && radio::is_tool(name)
        {
            return radio::call(schedule, radio, name, &args);
        }
        if let ("get_news", Some(news)) = (name, &self.news) {
            return news.get().await;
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

    fn client() -> Client {
        let _ = rustls::crypto::ring::default_provider().install_default();
        Client::new()
    }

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

    #[test]
    fn no_config_still_gives_tools_time_to_run() {
        let skills = Skills::new(None, &client());
        assert_eq!(skills.timeout, Duration::from_secs(3));
    }

    #[tokio::test]
    async fn no_config_means_no_tools() {
        let skills = Skills::new(None, &client());
        assert!(skills.definitions().await.is_empty());
        let out: Value =
            serde_json::from_str(&skills.run(&call("get_weather", "{}")).await).unwrap();
        assert!(out["error"].as_str().unwrap().contains("no such tool"));
    }

    #[tokio::test]
    async fn news_tool_appears_when_configured() {
        let config = config::Skills {
            timeout_ms: 300,
            disabled: Default::default(),
            weather: None,
            home_assistant: None,
            news: Some(config::NewsSkill {
                feeds: vec!["http://127.0.0.1:9/rss".into()],
            }),
            radio: None,
        };
        let skills = Skills::new(Some(&config), &client());
        let tools = skills.definitions().await;
        assert_eq!(tools[0]["function"]["name"], "get_news");
        let out = skills.run(&call("get_news", "")).await;
        assert!(out.contains("no feed answered"), "{out}");
    }

    #[tokio::test]
    async fn timer_tools_appear_with_a_schedule() {
        let mut skills = Skills::new(None, &client());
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
            [
                "set_timer",
                "set_reminder",
                "list_timers",
                "cancel_timer",
                "set_volume",
                "mute_sound",
                "get_volume"
            ]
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
    async fn disabled_skills_offer_no_tools_and_refuse_calls() {
        let config = config::Skills {
            timeout_ms: 300,
            disabled: ["timers", "volume"].map(String::from).into(),
            weather: None,
            home_assistant: None,
            news: None,
            radio: None,
        };
        let mut skills = Skills::new(Some(&config), &client());
        let schedule = Arc::new(Schedule::load(None, jiff::tz::TimeZone::UTC).unwrap());
        let _rx = schedule.subscribe();
        skills.schedule = Some(schedule);
        let names: Vec<Value> = skills
            .definitions()
            .await
            .iter()
            .map(|d| d["function"]["name"].clone())
            .collect();
        assert_eq!(names, ["set_reminder", "list_timers", "cancel_timer"]);
        for name in ["set_timer", "set_volume"] {
            let out = skills
                .run(&call(name, r#"{"seconds": 60, "level": 3}"#))
                .await;
            assert!(out.contains("no such tool"), "{out}");
        }
    }

    #[tokio::test]
    async fn radio_tools_need_a_schedule_and_push_to_the_speaker() {
        let config = config::Skills {
            timeout_ms: 300,
            disabled: Default::default(),
            weather: None,
            home_assistant: None,
            news: None,
            radio: Some(config::RadioSkill {
                stations: [("Рекорд".to_owned(), "https://r/p.m3u8".to_owned())].into(),
                default: None,
            }),
        };
        let mut skills = Skills::new(Some(&config), &client());
        assert!(skills.definitions().await.is_empty());
        let schedule = Arc::new(Schedule::load(None, jiff::tz::TimeZone::UTC).unwrap());
        let mut rx = schedule.subscribe();
        skills.schedule = Some(schedule);
        let names: Vec<Value> = skills
            .definitions()
            .await
            .iter()
            .map(|d| d["function"]["name"].clone())
            .collect();
        assert!(names.contains(&json!("play_radio")) && names.contains(&json!("stop_radio")));
        let out = skills
            .run(&call("play_radio", r#"{"station": "рекорд"}"#))
            .await;
        assert!(!out.contains("error"), "{out}");
        assert_eq!(rx.try_recv().unwrap()[0].name, "audio_play");
        skills.run(&call("stop_radio", "")).await;
        assert_eq!(rx.try_recv().unwrap()[0].name, "audio_stop");
    }

    #[tokio::test]
    async fn home_tools_appear_with_the_token_and_bad_arguments_are_errors() {
        let token = std::env::temp_dir().join(format!("stationd-ha-{}", uuid::Uuid::new_v4()));
        let config = config::Skills {
            timeout_ms: 1_000,
            disabled: Default::default(),
            weather: None,
            home_assistant: Some(config::HomeAssistantSkill {
                base_url: "http://127.0.0.1:9".into(),
                token_file: token.display().to_string(),
                domains: vec!["light".into()],
                cache_s: 30,
            }),
            news: None,
            radio: None,
        };
        let skills = Skills::new(Some(&config), &client());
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
