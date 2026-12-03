//! Tools the model may call while answering: weather, news, Home Assistant
//! with its lists and phones, timers, alarms and reminders, radio, music,
//! sleep sounds, volume, the `http` and `ha_script` tools of plugins, and the
//! tools of MCP servers.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use anyhow::Context;

use reqwest::Client;
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::config::{
    self, Connection, HaScriptTool, HttpTool, Implementation, Offer, Plan, Plugin, RhaiTool,
};
use crate::fillers::Category;
use crate::journal::log;
use crate::providers::ToolCall;
use crate::schedule::Schedule;

#[cfg(test)]
mod builtin;
mod home;
mod lists;
pub mod mcp;
pub mod music;
mod news;
pub mod night;
mod phone;
mod radio;
pub(crate) mod rhai_tool;
pub mod scripts;
pub mod search;
pub mod sounds;
mod timers;
pub mod volume;
mod weather;
pub mod web;
pub mod whisper;

use home::Home;
use news::News;
use weather::Weather;

/// A dead host must not hold the other checks up for long.
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);
/// A single failure is often a DNS hiccup; withdrawing tools for a whole
/// check interval over it costs more than a second look.
const PROBE_RETRY: Duration = Duration::from_secs(2);
/// A cold resolve takes ~5 s, well past the usual tool time.
const MUSIC_TIMEOUT: Duration = Duration::from_secs(20);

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
    home: Option<Arc<Home>>,
    news: Option<Arc<News>>,
    radio: Option<config::RadioConnection>,
    /// `http` connections by id.
    apis: BTreeMap<String, web::Api>,
    /// MCP servers by connection id.
    mcp: BTreeMap<String, Arc<mcp::Client>>,
    /// `http`, `ha_script` and `rhai` tools by name.
    user_tools: BTreeMap<String, UserTool>,
    /// The filler of each user tool that has one.
    tool_fillers: BTreeMap<String, Category>,
    /// Settings of the built-in connections scripts may read.
    views: BTreeMap<String, Value>,
    pub(crate) local: Arc<Local>,
    pub(crate) schedule: Option<Arc<Schedule>>,
    /// Where the sleep sounds are served on loopback.
    pub(crate) sound_port: Option<u16>,
    /// The web search model behind `web_search` when Tavily fails.
    pub(crate) online: Option<search::Online>,
}

/// State of stationd itself that tools read and change.
#[derive(Default)]
pub struct Local {
    /// Whisper mode as last switched by voice.
    pub whisper: AtomicBool,
    /// Whisper only the reply being made, reset by each request.
    pub whisper_once: AtomicBool,
    /// Home Assistant's `notify.mobile_app_*` services as last listed.
    pub(crate) phones: Mutex<Option<Vec<String>>>,
    pub(crate) health: Mutex<BTreeMap<String, Health>>,
    /// Each package's values kept between calls, in memory only.
    pub(crate) store: Mutex<BTreeMap<String, BTreeMap<String, Value>>>,
    /// The speaker's player as the request being answered reported it.
    pub(crate) player: Mutex<Option<crate::device::Player>>,
}

struct UserTool {
    definition: Value,
    kind: UserKind,
}

enum UserKind {
    Http {
        spec: HttpTool,
        connection: String,
    },
    Script(HaScriptTool),
    Rhai {
        spec: RhaiTool,
        uses: Vec<String>,
        package: String,
    },
}

impl Skills {
    /// `config_dir` holds the `keys/` with connection secrets.
    pub fn new(
        plugins: &BTreeMap<String, Plugin>,
        timeout: Duration,
        http: &Client,
        config_dir: &Path,
    ) -> Self {
        let plan = Plan::new(plugins);
        let connection = |plugin: &str, id: &str| plugins.get(plugin)?.connections.get(id);
        let weather = match connection("weather", "open_meteo") {
            Some(Connection::OpenMeteo(w)) => Some(Weather::new(http.clone(), w.clone())),
            _ => None,
        };
        let home = match connection("home_assistant", "home_assistant") {
            Some(Connection::HomeAssistant(h)) => Some(Arc::new(Home::new(
                http.clone(),
                h.clone(),
                plan.ha_domains(),
            ))),
            _ => None,
        };
        let news = match connection("news", "rss") {
            Some(Connection::Rss(n)) => Some(Arc::new(News::new(http.clone(), n.clone(), timeout))),
            _ => None,
        };
        let radio = match connection("radio", "radio") {
            Some(Connection::Radio(r)) => Some(r.clone()),
            _ => None,
        };
        let mut apis = BTreeMap::new();
        let mut views = BTreeMap::new();
        if let Some(Connection::OpenMeteo(w)) = connection("weather", weather::CONNECTION) {
            apis.insert(weather::CONNECTION.to_owned(), weather::api());
            views.insert(weather::CONNECTION.to_owned(), weather::view(w));
        }
        if let Some(Connection::Radio(r)) = connection("radio", "radio") {
            views.insert("radio".to_owned(), radio::view(r));
        }
        if let Some(Connection::Rss(r)) = connection("news", "rss") {
            views.insert("rss".to_owned(), json!({ "feeds": r.feeds }));
        }
        let mut mcp = BTreeMap::new();
        let mut user_tools = BTreeMap::new();
        let mut tool_fillers = BTreeMap::new();
        for (package, p) in plugins {
            for (id, c) in &p.connections {
                let key_file = config::connection_key_file(config_dir, id);
                match c {
                    Connection::Http(h) => {
                        apis.insert(id.clone(), web::Api::new(h.clone(), key_file));
                    }
                    Connection::Mcp(h) => {
                        let api = web::Api::new(h.clone(), key_file);
                        mcp.insert(id.clone(), Arc::new(mcp::Client::new(id, api)));
                    }
                    _ => {}
                }
            }
            for (name, t) in &p.tools {
                if let Some(category) = t.filler.or_else(|| slow_kind(t)) {
                    tool_fillers.insert(name.clone(), category);
                }
                let kind = match (&t.implementation, t.uses.first()) {
                    (Implementation::Http(spec), Some(connection)) => UserKind::Http {
                        spec: spec.clone(),
                        connection: connection.clone(),
                    },
                    (Implementation::HaScript(spec), _) => UserKind::Script(spec.clone()),
                    (Implementation::Rhai(spec), _) => UserKind::Rhai {
                        spec: spec.clone(),
                        uses: t.uses.clone(),
                        package: package.clone(),
                    },
                    _ => continue,
                };
                let definition = json!({"type": "function", "function": {
                    "name": name, "description": t.description, "parameters": t.parameters}});
                user_tools.insert(name.clone(), UserTool { definition, kind });
            }
        }
        Self {
            timeout,
            plan,
            http: http.clone(),
            weather,
            home,
            news,
            radio,
            apis,
            mcp,
            user_tools,
            tool_fillers,
            views,
            local: Arc::default(),
            schedule: None,
            sound_port: None,
            online: None,
        }
    }

    pub fn plan(&self) -> &Plan {
        &self.plan
    }

    /// Built-in tools that are kept back although their connections are up,
    /// with the reason.
    pub fn unavailable(&self) -> BTreeMap<String, String> {
        let mut out = BTreeMap::new();
        if self.home.is_some() && self.phones().is_empty() {
            let reason = match *lock(&self.local.phones) {
                None => "список телефонов ещё не получен",
                Some(_) => "в Home Assistant нет телефона с приложением (notify.mobile_app_*)",
            };
            out.insert("find_phone".to_owned(), reason.to_owned());
        }
        out
    }

    fn phones(&self) -> Vec<String> {
        lock(&self.local.phones).clone().unwrap_or_default()
    }

    fn todo_default(&self) -> String {
        self.plan
            .enabled_settings("lists")
            .and_then(|s| s.todo_entity.clone())
            .unwrap_or_else(|| lists::DEFAULT_LIST.to_owned())
    }

    fn own_sounds(&self) -> BTreeMap<String, String> {
        self.plan
            .enabled_settings("sounds")
            .map(|s| s.sounds.clone())
            .unwrap_or_default()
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
            "home_assistant" if !self.home.as_ref().is_some_and(|h| h.available()) => {
                down("token file is missing or empty")
            }
            _ if self.apis.get(id).is_some_and(|a| !a.ready())
                || self.mcp.get(id).is_some_and(|c| !c.api.ready()) =>
            {
                down("the secret is not set")
            }
            _ => lock(&self.local.health)
                .get(id)
                .cloned()
                .unwrap_or(Health::Unknown),
        }
    }

    /// Tools to offer now, by the name the model sees: those of enabled
    /// skills whose connections are up.
    /// An MCP tool is offered only while its server lists it.
    fn offered(&self) -> BTreeMap<String, Offer> {
        // Music stays on offer while its resolver is down, so the model gets
        // the error to say instead of improvising without the tools; search
        // has a fallback model.
        let mut offered = self.plan.offered(|id| {
            id == music::CONNECTION
                || (id == search::CONNECTION && self.online.is_some())
                || !matches!(self.state(id), Health::Down { .. })
        });
        let unavailable = self.unavailable();
        offered.retain(|_, o| match self.mcp_client(&o.tool) {
            Some(client) => client.tool(&o.tool).is_some(),
            None => !unavailable.contains_key(&o.tool),
        });
        offered
    }

    /// The MCP server behind tool `name`, if it is an MCP tool.
    fn mcp_client(&self, name: &str) -> Option<&Arc<mcp::Client>> {
        config::split_mcp(name).and_then(|(c, _)| self.mcp.get(c))
    }

    /// An MCP connection's client, to reuse its session from the UI.
    pub fn mcp(&self, id: &str) -> Option<Arc<mcp::Client>> {
        self.mcp.get(id).cloned()
    }

    /// Each MCP connection's tools as last listed; `None` before the first listing.
    pub fn mcp_tools(&self) -> BTreeMap<String, Option<Vec<mcp::Tool>>> {
        self.mcp
            .iter()
            .map(|(id, c)| (id.clone(), c.tools()))
            .collect()
    }

    /// The offered tools that `skills` list; all of them without a list.
    fn offered_in(&self, skills: Option<&[String]>) -> BTreeMap<String, Offer> {
        let mut offered = self.offered();
        if let Some(ids) = skills {
            let listed: Vec<&String> = self
                .plan
                .skills
                .iter()
                .filter(|s| ids.contains(&s.id))
                .flat_map(|s| &s.tools)
                .collect();
            offered.retain(|_, o| listed.contains(&&o.tool));
        }
        offered
    }

    /// Whether `skills` have a tool on offer now.
    pub fn offers_any(&self, skills: &[String]) -> bool {
        !self.offered_in(Some(skills)).is_empty()
    }

    /// Whether tool `name` is on offer now.
    pub fn offers(&self, name: &str) -> bool {
        self.offered().contains_key(name)
    }

    /// Prompt hints of the skills that have a tool on offer.
    pub fn prompts(&self) -> Vec<String> {
        self.prompts_in(None)
    }

    /// Like [`Self::prompts`], for the tools that `skills` list.
    pub fn prompts_in(&self, skills: Option<&[String]>) -> Vec<String> {
        let offered = self.offered_in(skills);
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
        self.list_phones().await;
        let mut health = lock(&self.local.health);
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

    /// Lists the phones while the «Найди телефон» skill could use them.
    async fn list_phones(&self) {
        let Some(home) = &self.home else { return };
        if self.plan.enabled_settings("phone").is_none() || !home.available() {
            return;
        }
        match tokio::time::timeout(PROBE_TIMEOUT, phone::phones(home)).await {
            Ok(Ok(found)) => {
                let mut phones = lock(&self.local.phones);
                if phones.as_ref() != Some(&found) {
                    log(format_args!("phones: {found:?}"));
                }
                *phones = Some(found);
            }
            Ok(Err(err)) => log(format_args!("phones: {err:#}")),
            Err(_) => log(format_args!("phones: timed out")),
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
            music::CONNECTION => music::probe(self.apis.get(id)?).await,
            _ => match self.mcp.get(id) {
                Some(client) => client.refresh().await.map(drop),
                None => web::probe(self.apis.get(id)?).await,
            },
        })
    }

    /// The scripts of the configured Home Assistant, for importing as tools.
    pub async fn ha_scripts(&self) -> anyhow::Result<Vec<scripts::Found>> {
        let home = self.home.as_ref().context("Home Assistant is not set up")?;
        tokio::time::timeout(PROBE_TIMEOUT, home.scripts())
            .await
            .unwrap_or_else(|_| Err(anyhow::anyhow!("timed out")))
    }

    /// What a `rhai` tool of `package` that `uses` these connections may
    /// reach; `apis` may come from a config being edited.
    pub fn rhai_host(
        &self,
        package: &str,
        uses: &[String],
        apis: &BTreeMap<String, web::Api>,
        dry_run: bool,
    ) -> rhai_tool::Host {
        let used = |id: &str| uses.iter().any(|u| u == id);
        let own = self.apis.iter().filter(|(id, _)| !apis.contains_key(*id));
        let settings = self
            .plan
            .skills
            .iter()
            .filter(|s| s.enabled)
            .filter_map(|s| Some((s.id.clone(), serde_json::to_value(&s.settings).ok()?)))
            .collect();
        rhai_tool::Host {
            uses: uses.to_vec(),
            apis: apis
                .iter()
                .chain(own)
                .filter(|(id, _)| used(id))
                .map(|(id, a)| (id.clone(), a.clone()))
                .collect(),
            home: self.home.clone().filter(|_| used(config::HA)),
            schedule: self.schedule.clone().filter(|_| used(config::DEVICE)),
            tz: self
                .schedule
                .as_ref()
                .map_or(jiff::tz::TimeZone::UTC, |s| s.tz().clone()),
            dry_run,
            connections: self
                .views
                .iter()
                .filter(|(id, _)| used(id))
                .map(|(id, v)| (id.clone(), v.clone()))
                .collect(),
            rss: self.news.clone().filter(|_| used("rss")),
            settings,
            local: self.local.clone(),
            sound_port: self.sound_port,
            package: package.to_owned(),
            ..rhai_tool::Host::default()
        }
    }

    /// The tools to offer the model now.
    pub async fn definitions(&self) -> Vec<Value> {
        self.definitions_in(None).await
    }

    /// Like [`Self::definitions`], only the tools that `skills` list.
    pub async fn definitions_in(&self, skills: Option<&[String]>) -> Vec<Value> {
        let offered = self.offered_in(skills);
        let on_offer = |prefix: &str| offered.values().any(|o| o.tool.starts_with(prefix));
        let mut tools: Vec<Value> = self.weather.iter().map(Weather::definition).collect();
        if self.news.is_some() {
            tools.push(News::definition());
        }
        if self.schedule.is_some() {
            tools.extend(timers::definitions());
            tools.extend(volume::definitions());
            tools.extend(self.radio.iter().flat_map(radio::definitions));
            tools.extend(sounds::definitions(&self.own_sounds()));
            tools.extend(music::definitions());
            tools.push(whisper::definition());
        }
        if let Some(home) = &self.home {
            if on_offer("todo_") {
                let lists: Vec<(String, String)> =
                    tokio::time::timeout(self.timeout, home.entities())
                        .await
                        .ok()
                        .and_then(Result::ok)
                        .map(|all| {
                            all.iter()
                                .filter(|e| e.id.starts_with("todo."))
                                .map(|e| (e.id.clone(), e.name.clone()))
                                .collect()
                        })
                        .unwrap_or_default();
                tools.extend(lists::definitions(&self.todo_default(), &lists));
            }
            tools.push(phone::definition(&self.phones()));
        }
        if let Some(home) = &self.home
            && on_offer("ha_")
        {
            // Without the list the model still has ha_find.
            let catalog = tokio::time::timeout(self.timeout, home.catalog())
                .await
                .ok()
                .and_then(Result::ok);
            tools.extend(home.definitions(catalog.as_deref()));
        }
        tools.push(search::definition());
        tools.extend(self.user_tools.values().map(|t| t.definition.clone()));
        for (id, client) in &self.mcp {
            let listed = client.tools().unwrap_or_default();
            tools.extend(listed.iter().map(|t| t.definition(id)));
        }
        tools
            .iter()
            .flat_map(|d| {
                offered
                    .iter()
                    .filter(|(_, o)| d["function"]["name"] == o.tool.as_str())
                    .map(|(name, o)| as_offered(d, name, o))
            })
            .collect()
    }

    /// Runs `call` and returns its result for the model. Failures come back
    /// as `{"error": ...}`, so the model can still answer.
    pub async fn run(&self, call: &ToolCall) -> String {
        match self.dispatch(call).await {
            Ok(value) => value.to_string(),
            Err(err) => {
                let error = format!("{err:#}");
                let mut cut: String = error.chars().take(web::RESULT_MAX_CHARS).collect();
                if cut.len() < error.len() {
                    cut.push('…');
                }
                json!({ "error": cut }).to_string()
            }
        }
    }

    /// Fills in the arguments the skill pins and runs the tool within its time.
    async fn dispatch(&self, call: &ToolCall) -> anyhow::Result<Value> {
        let name = call.function.name.as_str();
        let Some(offer) = self.offered().remove(name) else {
            anyhow::bail!("no such tool: {name}");
        };
        let mut args = match call.function.arguments.trim() {
            "" => Map::new(),
            text => match serde_json::from_str(text)? {
                Value::Object(args) => args,
                Value::Null => Map::new(),
                _ => anyhow::bail!("the arguments must be an object"),
            },
        };
        args.extend(offer.pinned);
        let args = Value::Object(args);
        let limit = match self.user_tools.get(&offer.tool).map(|t| &t.kind) {
            Some(UserKind::Http { spec, .. }) => spec.timeout_ms.map(Duration::from_millis),
            Some(UserKind::Rhai { spec, .. }) => spec.timeout_ms.map(Duration::from_millis),
            None if music::is_tool(&offer.tool) => Some(MUSIC_TIMEOUT),
            None if offer.tool == search::TOOL => Some(search::TIMEOUT),
            _ => None,
        };
        let limit = limit.unwrap_or(self.timeout);
        tokio::time::timeout(limit, self.invoke(&offer.tool, &args, limit))
            .await
            .unwrap_or_else(|_| Err(anyhow::anyhow!("timed out")))
    }

    async fn invoke(&self, name: &str, args: &Value, limit: Duration) -> anyhow::Result<Value> {
        if let Some(client) = self.mcp_client(name) {
            return client.call(name, args).await;
        }
        match self.user_tools.get(name).map(|t| &t.kind) {
            Some(UserKind::Http { spec, connection }) => {
                let api = self
                    .apis
                    .get(connection)
                    .context("the tool has no connection")?;
                return web::call(api, spec, args).await.result;
            }
            Some(UserKind::Script(spec)) => {
                let home = self.home.as_ref().context("Home Assistant is not set up")?;
                return home
                    .run_script(spec, args, self.plan.scripts_allowed())
                    .await;
            }
            Some(UserKind::Rhai {
                spec,
                uses,
                package,
            }) => {
                let host = self.rhai_host(package, uses, &self.apis, false);
                return script(name, host, spec.script.clone(), args, limit).await;
            }
            None => {}
        }
        if let (Some((package, tool)), Some(uses)) =
            (config::builtin_script(name), self.plan.tools.get(name))
        {
            let mut host = self.rhai_host(package, uses, &self.apis, false);
            host.builtin = true;
            return script(name, host, tool.to_owned(), args, limit).await;
        }
        if name == search::TOOL {
            // A Tavily that fails its check would only delay the fallback.
            let tavily = self
                .apis
                .get(search::CONNECTION)
                .filter(|_| !matches!(self.state(search::CONNECTION), Health::Down { .. }));
            return search::call(tavily, self.online.as_ref(), &self.http, args).await;
        }
        anyhow::bail!("no such tool: {name}")
    }
}

impl Skills {
    /// The filler to say while `call` runs, for a tool slow enough to need one.
    pub fn filler(&self, call: &ToolCall) -> Option<Category> {
        let offer = self.offered().remove(&call.function.name)?;
        let name = offer.tool.as_str();
        let category = match self.tool_fillers.get(name) {
            Some(category) => *category,
            None if self.mcp_client(name).is_some() => Category::Action,
            None if name == search::TOOL => Category::Search,
            None if matches!(name, "play_music" | "resume_music") => Category::Music,
            None => return None,
        };
        // A resolver known to be down fails at once: nothing to wait for.
        if music::is_tool(name) && self.music_down().is_some() {
            return None;
        }
        (category != Category::None).then_some(category)
    }

    fn music_down(&self) -> Option<String> {
        match self.state(music::CONNECTION) {
            Health::Down { error } => Some(error),
            _ => None,
        }
    }
}

/// Runs a script tool and journals what it logged.
async fn script(
    name: &str,
    host: rhai_tool::Host,
    script: String,
    args: &Value,
    limit: Duration,
) -> anyhow::Result<Value> {
    let out = rhai_tool::run(host, script, args.clone(), limit).await;
    for line in &out.logs {
        log(format_args!("tool {name}: {line}"));
    }
    out.result
}

pub(crate) fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `definition` offered as `name`, without the parameters the skill pins.
fn as_offered(definition: &Value, name: &str, offer: &Offer) -> Value {
    let mut d = definition.clone();
    let f = &mut d["function"];
    f["name"] = json!(name);
    // IndexMut would insert null for absent keys, and providers reject a null schema field.
    let Some(params) = f.get_mut("parameters") else {
        return d;
    };
    if let Some(props) = params.get_mut("properties").and_then(Value::as_object_mut) {
        props.retain(|p, _| !offer.pinned.contains_key(p));
    }
    if let Some(required) = params.get_mut("required").and_then(Value::as_array_mut) {
        required.retain(|p| p.as_str().is_none_or(|p| !offer.pinned.contains_key(p)));
    }
    d
}

/// Whether `url` answers with a success status; the body is not read.
async fn reachable(http: &Client, url: &str) -> anyhow::Result<()> {
    http.get(url).send().await?.error_for_status()?;
    Ok(())
}

/// Tools that wait on a script's answer or on the network are slow
/// unless their config says otherwise.
fn slow_kind(tool: &config::Tool) -> Option<Category> {
    match &tool.implementation {
        Implementation::HaScript(spec) if spec.response => Some(Category::Action),
        Implementation::Rhai(_) if tool.uses.iter().any(|u| u != config::DEVICE) => {
            Some(Category::Action)
        }
        Implementation::Mcp(_) => Some(Category::Action),
        _ => None,
    }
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

    #[test]
    fn tools_that_wait_on_the_network_are_slow_unless_told_otherwise() {
        let tool = |t: Value| serde_json::from_value::<config::Tool>(t).unwrap();
        let script = |response: bool| {
            tool(
                json!({"description": "d", "uses": ["home_assistant"], "implementation":
                {"kind": "ha_script", "script": "s", "response": response}}),
            )
        };
        assert_eq!(slow_kind(&script(true)), Some(Category::Action));
        assert_eq!(slow_kind(&script(false)), None);
        let rhai = |uses: Value| {
            tool(json!({"description": "d", "uses": uses,
                "implementation": {"kind": "rhai", "script": "1"}}))
        };
        assert_eq!(slow_kind(&rhai(json!(["device"]))), None);
        assert_eq!(slow_kind(&rhai(json!(["api"]))), Some(Category::Action));
        let mut quick = script(true);
        quick.filler = Some(Category::None);
        assert_eq!(
            quick.filler.or_else(|| slow_kind(&quick)),
            Some(Category::None)
        );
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
        Skills::new(
            &plugins,
            Duration::from_millis(timeout_ms),
            &client(),
            Path::new(""),
        )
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

    #[test]
    fn offering_adds_no_null_keys_to_the_schema() {
        let bare = json!({"type": "function", "function": {"name": "get_weather",
            "parameters": {"type": "object", "properties": {"city": {"type": "string"}}}}});
        let offer = Offer {
            tool: "get_weather".into(),
            pinned: Map::new(),
        };
        let d = as_offered(&bare, "get_weather", &offer);
        assert!(d["function"]["parameters"].get("required").is_none());
        let none = json!({"type": "function", "function": {"name": "t"}});
        assert!(
            as_offered(&none, "t", &offer)["function"]
                .get("parameters")
                .is_none()
        );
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
                "set_alarm",
                "list_timers",
                "cancel_timer",
                "pause_timer",
                "resume_timer",
                "set_volume",
                "mute_sound",
                "get_volume",
                "play_sound",
                "stop_sound",
                "whisper_mode"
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
                                         "volume": {"enabled": false},
                                         "alarms": {"enabled": false},
                                         "sounds": {"enabled": false}}}}),
            300,
        ));
        let _rx = skills.schedule.as_ref().unwrap().subscribe();
        assert_eq!(
            names(&skills).await,
            [
                "set_reminder",
                "list_timers",
                "cancel_timer",
                "whisper_mode"
            ]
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
                                  "volume": {"enabled": false}, "alarms": {"enabled": false},
                                  "sounds": {"enabled": false}}}});
        assert!(skills(plugins.clone(), 300).definitions().await.is_empty());
        let skills = with_schedule(skills(plugins, 300));
        let mut rx = skills.schedule.as_ref().unwrap().subscribe();
        assert_eq!(
            names(&skills).await,
            ["play_radio", "stop_radio", "whisper_mode"]
        );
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
        assert_eq!(
            names(&skills).await,
            [
                "todo_list",
                "todo_add",
                "todo_remove",
                "ha_find",
                "ha_state",
                "ha_call"
            ]
        );
        let out = skills.run(&call("ha_find", "{not json")).await;
        assert!(out.contains("error"), "{out}");
        std::fs::remove_file(token).unwrap();
    }

    #[tokio::test]
    async fn pinned_parameters_are_hidden_and_filled_in() {
        let server = MockServer::start().await;
        Mock::given(path("/latest/EUR"))
            .and(wiremock::matchers::query_param("symbols", "USD"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"rates": {"USD": 1.1}})))
            .mount(&server)
            .await;
        let skill = |to: &str| {
            json!({"title": "t", "tools": ["convert"],
            "pinned": {"convert": {"to": to}}})
        };
        let skills = skills(
            json!({"fx": {"title": "fx",
                "connections": {"rates": {"type": "http", "base_url": server.uri(),
                                          "allow_private": true}},
                "tools": {"convert": {"description": "Курс", "uses": ["rates"],
                    "parameters": {"type": "object", "required": ["base", "to"], "properties": {
                        "base": {"type": "string"}, "to": {"type": "string"}}},
                    "implementation": {"kind": "http", "url": "/latest/{base}",
                        "query": {"symbols": "{to}"}, "result": "/rates"}}},
                "skills": {"usd": skill("USD"), "eur": skill("EUR")}}}),
            2_000,
        );
        let defs = skills.definitions().await;
        let usd = defs
            .iter()
            .find(|d| d["function"]["name"] == "convert__usd")
            .unwrap();
        assert_eq!(usd["function"]["parameters"]["required"], json!(["base"]));
        assert!(usd["function"]["parameters"]["properties"]["to"].is_null());
        assert_eq!(names(&skills).await, ["convert__eur", "convert__usd"]);
        let out = skills
            .run(&call("convert__usd", r#"{"base": "EUR", "to": "GBP"}"#))
            .await;
        assert_eq!(out, r#"{"USD":1.1}"#);
        let out = skills.run(&call("convert", r#"{"base": "EUR"}"#)).await;
        assert!(out.contains("no such tool"), "{out}");
        let out = skills.run(&call("convert__usd", r#"["EUR"]"#)).await;
        assert!(out.contains("must be an object"), "{out}");
    }

    fn ha_with_scripts(base: &str, token: &Path, scene: bool, script: &str) -> Value {
        json!({
            "home_assistant": {"connections": {"home_assistant": {
                "type": "home_assistant", "base_url": base,
                "token_file": token.display().to_string()}},
                "skills": {"scene": {"enabled": scene}}},
            "scripts": {"title": "s",
                "tools": {"morning": {"description": "Утро", "uses": ["home_assistant"],
                    "parameters": {"type": "object", "properties": {"level": {"type": "integer"}}},
                    "implementation": {"kind": "ha_script", "script": script}}},
                "skills": {"scripts": {"title": "s", "tools": ["morning"]}}}
        })
    }

    #[tokio::test]
    async fn ha_script_tools_start_only_their_script() {
        let server = MockServer::start().await;
        Mock::given(path("/api/services/script/turn_on"))
            .and(header("authorization", "Bearer t"))
            .and(wiremock::matchers::body_json(
                json!({"entity_id": "script.morning", "variables": {"level": 2}}),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
            .expect(1)
            .mount(&server)
            .await;
        let token = std::env::temp_dir().join(format!("stationd-ha-{}", uuid::Uuid::new_v4()));
        std::fs::write(&token, "t").unwrap();
        let on = skills(
            ha_with_scripts(&server.uri(), &token, true, "morning"),
            2_000,
        );
        let morning = on
            .definitions()
            .await
            .into_iter()
            .find(|d| d["function"]["name"] == "morning")
            .unwrap();
        assert_eq!(morning["function"]["description"], "Утро");
        let out = on.run(&call("morning", r#"{"level": 2}"#)).await;
        assert_eq!(out, r#"{"ok":true,"started":"script.morning"}"#);

        let off = skills(
            ha_with_scripts(&server.uri(), &token, false, "morning"),
            2_000,
        );
        let out = off.run(&call("morning", r#"{"level": 2}"#)).await;
        assert!(out.contains("may not be controlled by voice"), "{out}");

        let setting = skills(
            ha_with_scripts(&server.uri(), &token, true, "permit_join"),
            2_000,
        );
        let out = setting.run(&call("morning", "{}")).await;
        assert!(out.contains("device setting"), "{out}");
        std::fs::remove_file(token).unwrap();
    }

    #[tokio::test]
    async fn mcp_tools_follow_the_server_list_and_vanish_with_it() {
        let server = MockServer::start().await;
        let rpc = |method: &str| {
            Mock::given(wiremock::matchers::body_partial_json(
                json!({ "method": method }),
            ))
        };
        let reply = |result: Value| {
            move |req: &wiremock::Request| {
                let id = serde_json::from_slice::<Value>(&req.body).unwrap()["id"].clone();
                ResponseTemplate::new(200)
                    .set_body_json(json!({"jsonrpc": "2.0", "id": id, "result": result.clone()}))
            }
        };
        let tool = |name: &str| {
            json!({"name": name, "description": name,
                "inputSchema": {"type": "object", "properties": {"room": {"type": "string"}}}})
        };
        rpc("server/discover")
            .respond_with(reply(json!({"capabilities": {"tools": {}}})))
            .mount(&server)
            .await;
        rpc("tools/list")
            .respond_with(reply(json!({"tools": [tool("Turn.On"), tool("off")]})))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        rpc("tools/list")
            .respond_with(reply(json!({"tools": [tool("Turn.On")]})))
            .mount(&server)
            .await;
        rpc("tools/call")
            .and(wiremock::matchers::body_partial_json(
                json!({"params": {"name": "Turn.On",
                "arguments": {"room": "кухня"}}}),
            ))
            .respond_with(reply(
                json!({"content": [{"type": "text", "text": "Нет такой комнаты"}],
                "isError": true}),
            ))
            .mount(&server)
            .await;
        let skills = skills(
            json!({"home": {"title": "Дом",
                "connections": {"ha": {"type": "mcp", "base_url": format!("{}/mcp", server.uri()),
                    "allow_private": true}},
                "skills": {"home": {"title": "Дом", "tools": ["ha__Turn_On", "ha__off"],
                    "pinned": {"ha__Turn_On": {"room": "кухня"}}}}}}),
            2_000,
        );
        assert!(
            names(&skills).await.is_empty(),
            "nothing before the first listing"
        );
        skills.check_connections().await;
        assert_eq!(skills.health()["ha"], Health::Up);
        let defs = skills.definitions().await;
        assert_eq!(names(&skills).await, ["ha__Turn_On", "ha__off"]);
        assert!(defs[0]["function"]["parameters"]["properties"]["room"].is_null());
        let out = skills.run(&call("ha__Turn_On", "{}")).await;
        assert_eq!(out, r#"{"error":"Нет такой комнаты"}"#);

        skills.check_connections().await;
        assert_eq!(names(&skills).await, ["ha__Turn_On"]);
        let out = skills.run(&call("ha__off", "{}")).await;
        assert!(out.contains("no such tool"), "{out}");
        assert_eq!(skills.mcp_tools()["ha"].as_ref().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn music_speaks_first_and_stays_on_offer_when_the_resolver_fails() {
        let server = MockServer::start().await;
        Mock::given(path("/resolve"))
            .respond_with(ResponseTemplate::new(401).set_body_json(json!({"error": "no"})))
            .mount(&server)
            .await;
        let key = std::env::temp_dir().join(format!("stationd-yt-{}", uuid::Uuid::new_v4()));
        std::fs::write(&key, "secret-token").unwrap();
        let mut skills = with_schedule(skills(
            json!({"music": {"connections": {"yt_resolver": {"type": "http",
                "base_url": server.uri(), "allow_private": true,
                "auth": {"scheme": "Bearer"}, "health_path": "/healthz"}}}}),
            300,
        ));
        let api = skills.apis.get_mut(music::CONNECTION).unwrap();
        api.key_file = key.clone();
        let _rx = skills.schedule.as_ref().unwrap().subscribe();
        let defs = names(&skills).await;
        assert!(defs.contains(&json!("play_music")), "{defs:?}");
        let play = call("play_music", r#"{"query": "Кино"}"#);
        assert_eq!(skills.filler(&play), Some(Category::Music));
        assert_eq!(skills.filler(&call("stop_music", "")), None);

        let out = skills.run(&play).await;
        assert!(out.contains("не принял ключ"), "{out}");
        assert!(matches!(
            skills.health()["yt_resolver"],
            Health::Down { .. }
        ));
        assert!(names(&skills).await.contains(&json!("play_music")));
        assert_eq!(skills.filler(&play), None, "no filler before an error");
        let out = skills.run(&play).await;
        assert!(out.contains(music::UNAVAILABLE), "{out}");
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
        std::fs::remove_file(key).unwrap();
    }

    #[tokio::test]
    async fn prompt_hints_come_from_skills_on_offer() {
        let skills = with_schedule(skills(
            json!({"radio": {"connections": {"radio": {"type": "radio"}}},
                   "tunes": {"title": "Музыка", "skills": {"tunes": {"title": "Музыка",
                       "tools": ["play_radio"], "prompt": "Предлагай радио."}}}}),
            300,
        ));
        assert_eq!(skills.prompts(), ["Предлагай радио."]);
        let bare = with_schedule(Skills::new(
            &BTreeMap::new(),
            Duration::ZERO,
            &client(),
            Path::new(""),
        ));
        assert!(bare.prompts().is_empty());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn rhai_tools_run_and_are_offered_only_with_their_connections() {
        let tool = |uses: Value| {
            json!({"description": "d", "uses": uses,
            "parameters": {"type": "object", "properties": {"n": {"type": "integer"}}},
            "implementation": {"kind": "rhai", "script": "args.n * 2"}})
        };
        let skills = with_schedule(skills(
            json!({"calc": {"title": "c",
                "tools": {"double": tool(json!(["device"])), "lights": tool(json!(["home_assistant"]))},
                "skills": {"calc": {"title": "c", "tools": ["double", "lights"],
                    "pinned": {"double": {"n": 21}}}}}}),
            3_000,
        ));
        let offered = names(&skills).await;
        assert!(offered.contains(&json!("double")), "{offered:?}");
        assert!(!offered.contains(&json!("lights")), "{offered:?}");
        assert_eq!(skills.run(&call("double", "{}")).await, "42");
        let out = skills.run(&call("lights", "{}")).await;
        assert!(out.contains("no such tool"), "{out}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_builtin_script_copied_into_a_user_package_runs_there() {
        let (_, script) = config::builtin_script("play_radio").unwrap();
        let plugins = json!({
            "radio": {"connections": {"radio": {"type": "radio", "stations": {"Джаз": "https://j/p.m3u8"}}}},
            "mine": {"title": "Моё",
                "tools": {"my_radio": {"description": "d", "uses": ["radio", "device"],
                    "parameters": {"type": "object", "properties": {"station": {"type": "string"}}},
                    "implementation": {"kind": "rhai", "script": script}}},
                "skills": {"mine": {"title": "Моё", "tools": ["my_radio"]}}}});
        let parsed: BTreeMap<String, Plugin> = serde_json::from_value(plugins.clone()).unwrap();
        config::plugins_valid(&parsed).unwrap();
        let skills = with_schedule(skills(plugins, 3_000));
        let mut rx = skills.schedule.as_ref().unwrap().subscribe();
        let out = skills
            .run(&call("my_radio", r#"{"station": "джаз"}"#))
            .await;
        assert_eq!(out, r#"{"playing":"Джаз"}"#);
        assert_eq!(rx.try_recv().unwrap()[0].name, "audio_play");
    }

    /// Every built-in tool's definition as the model sees it, for a config
    /// that fills in each dynamic part.
    #[tokio::test(flavor = "multi_thread")]
    async fn builtin_definitions_match_the_snapshot() {
        let server = MockServer::start().await;
        Mock::given(path("/api/states"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([
                {"entity_id": "light.kitchen", "state": "on",
                 "attributes": {"friendly_name": "Свет на кухне"}},
                {"entity_id": "switch.kettle", "state": "off",
                 "attributes": {"friendly_name": "Чайник"}},
                {"entity_id": "sensor.t", "state": "21", "attributes": {"friendly_name": "T"}},
                {"entity_id": "todo.shopping_list", "state": "2",
                 "attributes": {"friendly_name": "Покупки"}},
                {"entity_id": "todo.dela", "state": "0", "attributes": {"friendly_name": "Дела"}}
            ])))
            .mount(&server)
            .await;
        Mock::given(path("/api/template"))
            .respond_with(ResponseTemplate::new(200).set_body_string("light.kitchen\tКухня\n"))
            .mount(&server)
            .await;
        let token = std::env::temp_dir().join(format!("stationd-ha-{}", uuid::Uuid::new_v4()));
        std::fs::write(&token, "t").unwrap();
        let skills = with_schedule(skills(
            json!({
                "home_assistant": {"connections": {"home_assistant": {"type": "home_assistant",
                    "base_url": server.uri(), "token_file": token.display().to_string()}},
                    "skills": {"lists": {"settings": {"todo_entity": "todo.dela"}}}},
                "weather": {"connections": {"open_meteo": {"type": "open_meteo",
                    "name": "Москва", "latitude": 55.75, "longitude": 37.62}}},
                "news": {"connections": {"rss": {"type": "rss", "feeds": ["http://127.0.0.1:9/"]}}},
                "radio": {"connections": {"radio": {"type": "radio", "default": "Шансон",
                    "stations": {"DFM": "https://d", "Шансон": "https://s"}}}},
                "music": {"connections": {"yt_resolver": {"type": "http",
                    "base_url": "http://127.0.0.1:9", "allow_private": true}}},
                "device": {"skills": {"sounds": {"settings": {"sounds": {"Камин": "https://f"}}}}}
            }),
            3_000,
        ));
        *lock(&skills.local.phones) = Some(vec!["mobile_app_pixel".into()]);
        let got: BTreeMap<String, Value> = skills
            .definitions()
            .await
            .into_iter()
            .map(|d| (d["function"]["name"].as_str().unwrap().to_owned(), d))
            .collect();
        std::fs::remove_file(token).unwrap();
        let file =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("src/skills/builtin/definitions.json");
        if std::env::var_os("STATIOND_SNAPSHOT").is_some() {
            std::fs::write(&file, serde_json::to_string_pretty(&got).unwrap() + "\n").unwrap();
        }
        let want: BTreeMap<String, Value> =
            serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(
            got.keys().collect::<Vec<_>>(),
            want.keys().collect::<Vec<_>>()
        );
        for (name, d) in &want {
            assert_eq!(&got[name], d, "{name}");
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn long_errors_are_cut_before_the_model() {
        let skills = skills(
            json!({"calc": {"title": "c",
                "tools": {"fail": {"description": "d",
                    "implementation": {"kind": "rhai",
                        "script": "let s = \"\"; for i in 0..9000 { s += \"x\"; } throw s;"}}},
                "skills": {"calc": {"title": "c", "tools": ["fail"]}}}}),
            3_000,
        );
        let out: Value = serde_json::from_str(&skills.run(&call("fail", "{}")).await).unwrap();
        let error = out["error"].as_str().unwrap();
        assert!(
            error.chars().count() <= web::RESULT_MAX_CHARS + 1,
            "{}",
            error.len()
        );
    }
}
