//! Tools the model may call while answering: weather, news, Home Assistant,
//! timers and reminders, radio, volume.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use reqwest::Client;
use serde::Serialize;
use serde_json::{Value, json};

use crate::config::{self, Connection, Plan, Plugin};
use crate::journal::log;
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

/// A dead host must not hold the other checks up for long.
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);
/// A single failure is often a DNS hiccup; withdrawing tools for a whole
/// check interval over it costs more than a second look.
const PROBE_RETRY: Duration = Duration::from_secs(2);

/// A connection's state as last checked; `Unknown` counts as up, so tools
/// are offered from the start.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Health {
    Unknown,
    Up,
    Down { error: String },
}

pub struct Skills {
    timeout: Duration,
    plan: Plan,
    http: Client,
    weather: Option<Weather>,
    home: Option<Home>,
    news: Option<News>,
    radio: Option<config::RadioConnection>,
    health: Mutex<BTreeMap<String, Health>>,
    pub(crate) schedule: Option<Arc<Schedule>>,
}

impl Skills {
    pub fn new(plugins: &BTreeMap<String, Plugin>, timeout: Duration, http: &Client) -> Self {
        let plan = Plan::new(plugins);
        let connection = |plugin: &str, id: &str| plugins.get(plugin)?.connections.get(id);
        let weather = match connection("weather", "open_meteo") {
            Some(Connection::OpenMeteo(w)) => Some(Weather::new(http.clone(), w.clone())),
            _ => None,
        };
        let home = match connection("home_assistant", "home_assistant") {
            Some(Connection::HomeAssistant(h)) => {
                Some(Home::new(http.clone(), h.clone(), plan.ha_domains()))
            }
            _ => None,
        };
        let news = match connection("news", "rss") {
            Some(Connection::Rss(n)) => Some(News::new(http.clone(), n.clone(), timeout)),
            _ => None,
        };
        let radio = match connection("radio", "radio") {
            Some(Connection::Radio(r)) => Some(r.clone()),
            _ => None,
        };
        Self {
            timeout,
            plan,
            http: http.clone(),
            weather,
            home,
            news,
            radio,
            health: Mutex::new(BTreeMap::new()),
            schedule: None,
        }
    }

    /// Every configured connection's state.
    pub fn health(&self) -> BTreeMap<String, Health> {
        self.plan
            .connections
            .iter()
            .map(|id| (id.clone(), self.state(id)))
            .collect()
    }

    /// The speaker and the Home Assistant token are checked on every use:
    /// both are local and free to look at.
    fn state(&self, id: &str) -> Health {
        let down = |error: &str| Health::Down {
            error: error.into(),
        };
        match id {
            config::DEVICE if self.schedule.is_none() => down("no link to the speaker"),
            config::DEVICE => Health::Up,
            "home_assistant" if !self.home.as_ref().is_some_and(Home::available) => {
                down("token file is missing or empty")
            }
            _ => self
                .health
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get(id)
                .cloned()
                .unwrap_or(Health::Unknown),
        }
    }

    /// Tools to offer now: those of enabled skills whose connections are up.
    fn offered(&self) -> BTreeSet<String> {
        self.plan
            .offered(|id| !matches!(self.state(id), Health::Down { .. }))
    }

    /// Prompt hints of the skills that have a tool on offer.
    pub fn prompts(&self) -> Vec<String> {
        let offered = self.offered();
        self.plan
            .prompts(&offered)
            .into_iter()
            .map(str::to_owned)
            .collect()
    }

    /// Checks every connection that has a cheap check and remembers the
    /// results, logging each change.
    pub async fn check_connections(&self) {
        let probes = self.plan.connections.iter().map(|id| async move {
            let mut result = tokio::time::timeout(PROBE_TIMEOUT, self.probe(id)).await;
            if !matches!(result, Ok(None | Some(Ok(())))) {
                tokio::time::sleep(PROBE_RETRY).await;
                result = tokio::time::timeout(PROBE_TIMEOUT, self.probe(id)).await;
            }
            let health = match result {
                Ok(None) => return None,
                Ok(Some(Ok(()))) => Health::Up,
                Ok(Some(Err(err))) => Health::Down {
                    error: format!("{err:#}"),
                },
                Err(_) => Health::Down {
                    error: "timed out".into(),
                },
            };
            Some((id.clone(), health))
        });
        let results = futures_util::future::join_all(probes).await;
        let mut health = self.health.lock().unwrap_or_else(PoisonError::into_inner);
        for (id, now) in results.into_iter().flatten() {
            if health.get(&id) != Some(&now) {
                match &now {
                    Health::Down { error } => log(format_args!("connection {id}: down: {error}")),
                    _ => log(format_args!("connection {id}: up")),
                }
            }
            health.insert(id, now);
        }
    }

    async fn probe(&self, id: &str) -> Option<anyhow::Result<()>> {
        Some(match id {
            "home_assistant" => self.home.as_ref()?.probe().await,
            "open_meteo" => self.weather.as_ref()?.probe().await,
            "rss" => self.news.as_ref()?.probe().await,
            "radio" => {
                let radio = self.radio.as_ref()?;
                let station = radio.default_station()?;
                reachable(&self.http, radio.stations.get(station)?).await
            }
            _ => return None,
        })
    }

    /// The tools to offer the model now.
    pub async fn definitions(&self) -> Vec<Value> {
        let offered = self.offered();
        let mut tools: Vec<Value> = self.weather.iter().map(Weather::definition).collect();
        if self.news.is_some() {
            tools.push(News::definition());
        }
        if self.schedule.is_some() {
            tools.extend(timers::definitions());
            tools.extend(volume::definitions());
            tools.extend(self.radio.iter().flat_map(radio::definitions));
        }
        if let Some(home) = &self.home
            && offered.iter().any(|t| t.starts_with("ha_"))
        {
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
                .is_some_and(|n| offered.contains(n))
        });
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
        if !self.offered().contains(name) {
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

/// Whether `url` answers with a success status; the body is not read.
async fn reachable(http: &Client, url: &str) -> anyhow::Result<()> {
    http.get(url).send().await?.error_for_status()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::FunctionCall;
    use wiremock::matchers::{header, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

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

    fn skills(plugins: Value, timeout_ms: u64) -> Skills {
        let plugins: BTreeMap<String, Plugin> = serde_json::from_value(plugins).unwrap();
        Skills::new(&plugins, Duration::from_millis(timeout_ms), &client())
    }

    fn with_schedule(mut skills: Skills) -> Skills {
        let schedule = Arc::new(Schedule::load(None, jiff::tz::TimeZone::UTC).unwrap());
        skills.schedule = Some(schedule);
        skills
    }

    async fn names(skills: &Skills) -> Vec<Value> {
        skills
            .definitions()
            .await
            .iter()
            .map(|d| d["function"]["name"].clone())
            .collect()
    }

    #[tokio::test]
    async fn without_plugins_or_speaker_there_are_no_tools() {
        let skills = skills(json!({}), 3_000);
        assert!(skills.definitions().await.is_empty());
        let out: Value =
            serde_json::from_str(&skills.run(&call("get_weather", "{}")).await).unwrap();
        assert!(out["error"].as_str().unwrap().contains("no such tool"));
        assert!(matches!(skills.health()["device"], Health::Down { .. }));
    }

    #[tokio::test]
    async fn news_tool_appears_when_configured() {
        let skills = skills(
            json!({"news": {"connections": {"rss":
                {"type": "rss", "feeds": ["http://127.0.0.1:9/rss"]}}}}),
            300,
        );
        assert_eq!(names(&skills).await, ["get_news"]);
        let out = skills.run(&call("get_news", "")).await;
        assert!(out.contains("no feed answered"), "{out}");
    }

    #[tokio::test]
    async fn a_connection_found_down_withdraws_its_tools() {
        let skills = skills(
            json!({"news": {"connections": {"rss":
                {"type": "rss", "feeds": ["http://127.0.0.1:9/rss"]}}}}),
            300,
        );
        assert_eq!(skills.health()["rss"], Health::Unknown);
        skills.check_connections().await;
        assert!(matches!(skills.health()["rss"], Health::Down { .. }));
        assert!(skills.definitions().await.is_empty());
        let out = skills.run(&call("get_news", "")).await;
        assert!(out.contains("no such tool"), "{out}");
    }

    #[tokio::test]
    async fn timer_tools_appear_with_a_schedule() {
        let skills = with_schedule(skills(json!({}), 3_000));
        let _rx = skills.schedule.as_ref().unwrap().subscribe();
        assert_eq!(
            names(&skills).await,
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
        let skills = with_schedule(skills(
            json!({"device": {"skills": {"timers": {"enabled": false},
                                         "volume": {"enabled": false}}}}),
            300,
        ));
        let _rx = skills.schedule.as_ref().unwrap().subscribe();
        assert_eq!(
            names(&skills).await,
            ["set_reminder", "list_timers", "cancel_timer"]
        );
        for name in ["set_timer", "set_volume"] {
            let out = skills
                .run(&call(name, r#"{"seconds": 60, "level": 3}"#))
                .await;
            assert!(out.contains("no such tool"), "{out}");
        }
    }

    #[tokio::test]
    async fn radio_tools_need_a_schedule_and_push_to_the_speaker() {
        let plugins = json!({"radio": {"connections": {"radio":
            {"type": "radio", "stations": {"Рекорд": "https://r/p.m3u8"}}}},
            "device": {"skills": {"timers": {"enabled": false}, "reminders": {"enabled": false},
                                  "volume": {"enabled": false}}}});
        assert!(skills(plugins.clone(), 300).definitions().await.is_empty());
        let skills = with_schedule(skills(plugins, 300));
        let mut rx = skills.schedule.as_ref().unwrap().subscribe();
        assert_eq!(names(&skills).await, ["play_radio", "stop_radio"]);
        let out = skills
            .run(&call("play_radio", r#"{"station": "рекорд"}"#))
            .await;
        assert!(!out.contains("error"), "{out}");
        assert_eq!(rx.try_recv().unwrap()[0].name, "audio_play");
        skills.run(&call("stop_radio", "")).await;
        assert_eq!(rx.try_recv().unwrap()[0].name, "audio_stop");
    }

    #[tokio::test]
    async fn home_tools_follow_the_token_and_the_probe() {
        let server = MockServer::start().await;
        Mock::given(path("/api/"))
            .and(header("authorization", "Bearer t"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"message": "API running."})),
            )
            .mount(&server)
            .await;
        let token = std::env::temp_dir().join(format!("stationd-ha-{}", uuid::Uuid::new_v4()));
        let skills = skills(
            json!({"home_assistant": {"connections": {"home_assistant": {
                "type": "home_assistant", "base_url": server.uri(),
                "token_file": token.display().to_string()}}}}),
            1_000,
        );
        assert!(skills.definitions().await.is_empty());
        assert!(matches!(
            skills.health()["home_assistant"],
            Health::Down { .. }
        ));
        std::fs::write(&token, "t").unwrap();
        skills.check_connections().await;
        assert_eq!(skills.health()["home_assistant"], Health::Up);
        assert_eq!(names(&skills).await, ["ha_find", "ha_state", "ha_call"]);
        let out = skills.run(&call("ha_find", "{not json")).await;
        assert!(out.contains("error"), "{out}");
        std::fs::remove_file(token).unwrap();
    }

    #[tokio::test]
    async fn prompt_hints_come_from_skills_on_offer() {
        let skills = with_schedule(skills(
            json!({"radio": {"connections": {"radio": {"type": "radio"}}},
                   "music": {"title": "Музыка", "skills": {"music": {"title": "Музыка",
                       "tools": ["play_radio"], "prompt": "Предлагай радио."}}}}),
            300,
        ));
        assert_eq!(skills.prompts(), ["Предлагай радио."]);
        let bare = with_schedule(Skills::new(&BTreeMap::new(), Duration::ZERO, &client()));
        assert!(bare.prompts().is_empty());
    }
}
