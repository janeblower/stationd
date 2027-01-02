//! The tools of one moment: what is on offer and how it runs.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use jiff::tz::TimeZone;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use stationd_cloud::{Cloud, Status};
use stationd_core::{Category, Speaker};
use stationd_helpers::journal::log;
use stationd_helpers::lock;
use stationd_providers::{Engines, RouteState, Secret};

use crate::Rule;
use crate::args::fit;
use crate::catalog::Catalog;
use crate::connection::{Connection, Link};
use crate::dry::Dry;
use crate::folder::{CAPABILITIES, Folder};
use crate::manifest::{FieldKind, ToolSpec};
use crate::script::{self, Call, DEFINITION, Job, Outcome, defined, shown};
use crate::values::Values;

mod build;

/// What scripts keep between runs, by folder, in memory only.
pub type Store = Arc<Mutex<BTreeMap<String, Value>>>;

/// Of the runs nobody waits for: definitions, options and timers.
const OWN_LIMIT: Duration = Duration::from_secs(10);

#[derive(Clone)]
pub struct Deps {
    /// Where `keys/` is.
    pub dir: PathBuf,
    /// The user's folders.
    pub skills_dir: PathBuf,
    pub engines: Engines,
    pub cloud: Cloud,
    pub speaker: Arc<dyn Speaker>,
    /// An IANA name.
    pub tz: String,
}

/// A group of skills a phrase may be about.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Route {
    /// What a decision model is told of it.
    pub about: String,
    /// The skills whose tools the model is then offered.
    pub skills: Vec<String>,
    /// A tool run with the user's words as `query` before the model.
    pub call: Option<String>,
}

/// The tools of one moment.
#[derive(Default)]
pub struct ToolSet {
    pub(crate) catalog: Arc<Catalog>,
    pub(crate) values: Values,
    /// None in a set of fakes.
    pub(crate) deps: Option<Deps>,
    /// The enabled ones, in the order of the folders.
    skills: Vec<Skill>,
    tools: BTreeMap<String, Tool>,
    connections: BTreeMap<String, Arc<Connection>>,
    /// The values of the fields, by folder.
    settings: BTreeMap<String, Map<String, Value>>,
    /// Required fields without a value, by folder.
    missing: BTreeMap<String, String>,
    routes: BTreeMap<String, Route>,
    rules: Vec<Rule>,
    /// What `definition()` gave, or why it held the tool back.
    definitions: Mutex<BTreeMap<String, Result<Value, String>>>,
    stores: BTreeMap<String, Store>,
}

struct Skill {
    id: String,
    tools: Vec<String>,
    ha_domains: Vec<String>,
    prompt: Option<String>,
}

impl Skill {
    fn lists(&self, tool: &str) -> bool {
        let fits = |name: &String| match name.strip_suffix("__*") {
            Some(server) => tool.split_once("__").is_some_and(|(id, _)| id == server),
            None => name == tool,
        };
        self.tools.iter().any(fits)
    }
}

struct Tool {
    /// The manifest's.
    definition: Value,
    uses: Vec<String>,
    may: Vec<String>,
    filler: Category,
    settles: bool,
    limit: Duration,
    body: Body,
}

enum Body {
    Script(Arc<Folder>),
    #[cfg(any(test, feature = "testing"))]
    Fake(crate::testing::Fake),
}

/// Whether something a tool uses is there.
enum State {
    Up,
    Down(String),
    /// Not configured: a tool that needs it is not offered.
    Unset(String),
}

#[derive(Deserialize)]
pub struct ModelChoice {
    pub provider: String,
    pub model: String,
}

/// Values and secrets of one folder that are only being typed in.
pub struct Typed<'a> {
    pub folder: &'a str,
    pub secrets: &'a BTreeMap<String, Secret>,
}

impl ToolSet {
    /// OpenAI function definitions of the tools on offer, of all skills or of
    /// `skills`. Ready at once: no script runs.
    pub fn definitions(&self, skills: Option<&[String]>) -> Vec<Value> {
        let ready = lock(&self.definitions);
        let own = self
            .tools
            .iter()
            .filter(|(name, tool)| self.listed(name, skills) && self.unset(tool).is_none())
            .filter_map(|(name, tool)| match ready.get(name) {
                Some(made) => made.clone().ok(),
                None => Some(tool.definition.clone()),
            });
        let servers = self.servers().flat_map(|(id, client)| {
            let tools = client.tools().into_iter();
            tools
                .filter(|t| self.listed(&t.name, skills))
                .map(|t| t.definition(id))
                .collect::<Vec<_>>()
        });
        own.chain(servers).collect()
    }

    /// The hints of the skills that have a tool on offer or need none.
    pub fn prompts(&self, skills: Option<&[String]>) -> Vec<String> {
        let wanted = |s: &&Skill| {
            s.tools.is_empty() || skills.is_none_or(|ids| ids.contains(&s.id)) && self.has_offer(s)
        };
        let skills = self.skills.iter().filter(wanted);
        skills.filter_map(|s| s.prompt.clone()).collect()
    }

    pub fn routes(&self) -> &BTreeMap<String, Route> {
        &self.routes
    }

    /// In the order they are tried.
    pub fn rules(&self) -> &[Rule] {
        &self.rules
    }

    pub fn offers(&self, tool: &str) -> bool {
        self.listed(tool, None) && self.withheld(tool).is_none()
    }

    /// What to say while the tool runs. One that is known to fail at once needs
    /// nothing.
    pub fn filler(&self, tool: &str) -> Category {
        if self.trouble_of(tool).is_some() {
            return Category::None;
        }
        match self.tools.get(tool) {
            Some(own) => own.filler,
            None if self.server(tool).is_some() => Category::Action,
            None => Category::None,
        }
    }

    /// Whether a good result ends the turn.
    pub fn settles(&self, tool: &str) -> bool {
        self.tools.get(tool).is_some_and(|t| t.settles)
    }

    /// Runs a tool within its own time limit; the error is for the model.
    pub async fn run(self: &Arc<Self>, tool: &str, args: Value) -> Result<String, String> {
        if !self.offers(tool) {
            return Err(format!("no tool {tool}"));
        }
        if let Some(why) = self.trouble_of(tool) {
            return Err(why);
        }
        let done = match self.tools.get(tool).map(|t| &t.body) {
            #[cfg(any(test, feature = "testing"))]
            Some(Body::Fake(fake)) => return fake.run(args),
            Some(Body::Script(_)) => {
                let out = self.run_script(tool, args, false).await;
                for line in &out.logs {
                    log(format_args!("tool {tool}: {line}"));
                }
                out.result.map_err(|failure| failure.error)
            }
            None => self.call_server(tool, &args).await.map(Value::String),
        };
        done.map(|value| shown(&value))
            .map_err(|error| shown(&Value::String(error)))
    }

    /// Runs a tool of a folder whether or not it is on offer; `dry`, it does
    /// nothing on the speaker.
    pub(crate) async fn run_script(
        self: &Arc<Self>,
        tool: &str,
        args: Value,
        dry: bool,
    ) -> Outcome {
        let own = self.tools.get(tool);
        let own = own.and_then(|t| Some((t.folder()?.tool(tool)?, t)));
        let Some((spec, own)) = own else {
            return format!("no tool {tool}").into();
        };
        let fitted = fit(&spec.parameters, args);
        match fitted.and_then(|args| Ok((args, self.job(tool, own, dry)?))) {
            Ok((args, job)) => script::run(job, Call::Tool(args)).await,
            Err(error) => error.into(),
        }
    }

    async fn call_server(&self, tool: &str, args: &Value) -> Result<String, String> {
        let (connection, client) = self.server(tool).ok_or_else(|| format!("no tool {tool}"))?;
        match tokio::time::timeout(connection.timeout(), client.call(tool, args)).await {
            Ok(done) => done.map_err(|e| format!("{e:#}")),
            Err(_) => Err("timed out".into()),
        }
    }

    /// Asks the connections whether they work and the tools for their
    /// definitions, of every folder or of one.
    pub(crate) async fn refresh(self: &Arc<Self>, id: Option<&str>) {
        let immediate = id.is_some();
        let folders = self.catalog.folders.iter();
        let folders = folders.filter(|f| id.is_none_or(|id| f.id == id));
        futures_util::future::join_all(folders.map(|f| self.refresh_folder(f, immediate))).await;
    }

    async fn refresh_folder(self: &Arc<Self>, folder: &Folder, immediate: bool) {
        let connections = folder.manifest.connections.iter();
        let connections = connections.filter_map(|(id, _)| self.connections.get(id));
        futures_util::future::join_all(connections.map(|c| c.check(immediate))).await;
        // One after another: a slow Home Assistant must not take every place a
        // script can run in.
        for (name, _) in &folder.manifest.tools {
            self.define(name).await;
        }
    }

    async fn define(self: &Arc<Self>, name: &str) {
        let tool = &self.tools[name];
        let Some(folder) = tool.folder() else { return };
        let has_one = folder
            .scripts
            .get(name)
            .is_some_and(|s| s.has(DEFINITION, 0));
        if !has_one || !self.listed(name, None) || self.unset(tool).is_some() {
            return;
        }
        let Ok(mut job) = self.job(name, tool, true) else {
            return;
        };
        job.limit = OWN_LIMIT;
        let call = Call::Function(DEFINITION.into(), Vec::new());
        let out = script::run(job, call).await;
        let own = out.result.map_err(|f| f.error);
        let made = own.and_then(|own| defined(tool.definition.clone(), &own));
        // Something it may reach did not answer, so the script had no say: the
        // tool stays as it was.
        let down = |id: &String| matches!(self.state(folder, id), State::Down(_));
        if made.is_err() && (out.cut_off || tool.may.iter().any(down)) {
            return;
        }
        let mut definitions = lock(&self.definitions);
        if let Err(why) = &made
            && definitions.get(name) != Some(&made)
        {
            log(format_args!("tool {name}: held back: {why}"));
        }
        definitions.insert(name.to_owned(), made);
    }

    /// Finds the options of a field by the folder's `lib.rhai`.
    pub(crate) async fn options(
        self: &Arc<Self>,
        folder: &Arc<Folder>,
        function: &str,
        query: &str,
    ) -> Result<Value, String> {
        let job = self.folder_job(folder, crate::folder::LIB, true)?;
        let call = Call::Function(function.to_owned(), vec![query.to_owned()]);
        script::run(job, call).await.result.map_err(|f| f.error)
    }

    /// A run of the enabled skill's timer.
    pub(crate) async fn run_timer(
        self: &Arc<Self>,
        folder: &Arc<Folder>,
        skill: &str,
        stem: &str,
    ) -> Result<(), String> {
        let mut job = self.folder_job(folder, stem, false)?;
        let skills = self.skills.iter().filter(|s| s.id == skill);
        job.domains = skills.flat_map(|s| s.ha_domains.clone()).collect();
        let out = script::run(job, Call::Tool(Map::new())).await;
        for line in &out.logs {
            log(format_args!("{stem}: {line}"));
        }
        out.result.map(drop).map_err(|f| f.error)
    }

    /// The timers of the enabled skills whose folders are filled in: the folder,
    /// the skill, the script and the pause.
    pub(crate) fn timers(&self) -> Vec<(Arc<Folder>, String, String, Duration)> {
        let mut timers = Vec::new();
        for folder in &self.catalog.folders {
            for (id, s) in &folder.manifest.skills {
                let on = self.skills.iter().any(|on| on.id == *id);
                if let Some(timer) = s.timer.as_ref().filter(|_| on) {
                    let stem = timer.script.trim_end_matches(".rhai").to_owned();
                    let pause = Duration::from_secs(timer.every_s);
                    timers.push((folder.clone(), id.clone(), stem, pause));
                }
            }
        }
        timers
    }

    fn job(self: &Arc<Self>, name: &str, tool: &Tool, dry: bool) -> Result<Job, String> {
        let folder = tool.folder().ok_or("not a script")?;
        let mut job = self.folder_job(folder, name, dry)?;
        job.may.clone_from(&tool.may);
        let skills = self.skills.iter().filter(|s| s.lists(name));
        let domains: BTreeSet<&String> = skills.flat_map(|s| &s.ha_domains).collect();
        job.domains = domains.into_iter().cloned().collect();
        job.limit = tool.limit;
        Ok(job)
    }

    /// A run that may reach all of its folder's connections and the speaker.
    fn folder_job(
        self: &Arc<Self>,
        folder: &Arc<Folder>,
        script: &str,
        dry: bool,
    ) -> Result<Job, String> {
        let speaker = self.deps()?.speaker.clone();
        let store = self.store(&folder.id);
        let connections = folder.manifest.connections.iter().map(|(id, _)| id.clone());
        Ok(Job {
            set: self.clone(),
            folder: folder.clone(),
            script: script.to_owned(),
            may: connections.chain(["device".to_owned()]).collect(),
            domains: Vec::new(),
            speaker: if dry {
                Arc::new(Dry::new(speaker, self.time_zone()))
            } else {
                speaker
            },
            store: if dry {
                Arc::new(Mutex::new(lock(&store).clone()))
            } else {
                store
            },
            limit: OWN_LIMIT,
        })
    }

    /// Whether an enabled skill, one of `skills` if given, lists the tool. One of
    /// an MCP server must also be on the server.
    fn listed(&self, tool: &str, skills: Option<&[String]>) -> bool {
        let here = self.tools.contains_key(tool) || self.server(tool).is_some();
        let of = |s: &&Skill| skills.is_none_or(|ids| ids.contains(&s.id));
        here && self.skills.iter().filter(of).any(|s| s.lists(tool))
    }

    fn has_offer(&self, skill: &Skill) -> bool {
        let own = skill.tools.iter().any(|t| self.offers(t));
        own || self.servers().any(|(_, client)| {
            let tools = client.tools();
            tools.iter().any(|t| skill.lists(&t.name))
        })
    }

    /// Why the tool is not offered even with its skill on.
    pub(crate) fn withheld(&self, name: &str) -> Option<String> {
        let unset = self.tools.get(name).and_then(|tool| self.unset(tool));
        unset.or_else(|| lock(&self.definitions).get(name)?.clone().err())
    }

    fn unset(&self, tool: &Tool) -> Option<String> {
        let folder = tool.folder()?;
        if let Some(field) = self.missing.get(&folder.id) {
            return Some(format!("не заполнено: {field}"));
        }
        let states = tool.uses.iter().map(|id| self.state(folder, id));
        states
            .filter_map(|state| match state {
                State::Unset(why) => Some(why),
                _ => None,
            })
            .next()
    }

    /// Why the tool would fail at once.
    fn trouble_of(&self, name: &str) -> Option<String> {
        match self.tools.get(name) {
            Some(tool) => {
                let folder = tool.folder()?;
                tool.uses.iter().find_map(|id| self.trouble(folder, id))
            }
            None => self.server(name)?.0.down(),
        }
    }

    /// What is wrong with a connection or a capability a script may reach.
    pub(crate) fn trouble(&self, folder: &Folder, id: &str) -> Option<String> {
        match self.state(folder, id) {
            State::Up => None,
            State::Down(why) | State::Unset(why) => Some(why),
        }
    }

    fn state(&self, folder: &Folder, id: &str) -> State {
        match id {
            "device" => State::Up,
            "alice" => match self.cloud().map(|c| c.status().borrow().clone()) {
                Ok(Status::Online | Status::Connecting) => State::Up,
                Ok(status @ (Status::Off | Status::NoAccount)) => {
                    State::Unset(status.text().into())
                }
                Ok(status) => State::Down(status.text().into()),
                Err(why) => State::Unset(why),
            },
            "model" => self.model_state(folder),
            _ => match self.connections.get(id) {
                None => State::Unset(format!("нет подключения {id}")),
                Some(c) => match (c.link(), c.down()) {
                    (Err(why), _) => State::Unset(why),
                    (_, Some(why)) => State::Down(why),
                    _ => State::Up,
                },
            },
        }
    }

    /// Of the model chosen in the folder's settings; a script that names one by
    /// itself finds out by asking.
    fn model_state(&self, folder: &Folder) -> State {
        let fields = folder.manifest.fields.iter();
        let mut chosen = fields
            .filter(|f| f.kind == FieldKind::Model)
            .map(|f| ModelChoice::deserialize(&self.settings[&folder.id][&f.key]).ok())
            .peekable();
        if chosen.peek().is_none() {
            return State::Up;
        }
        let Some(model) = chosen.flatten().next() else {
            return State::Unset("модель не выбрана".into());
        };
        let known = self.engines().map(Engines::status).unwrap_or_default();
        match known.into_iter().find(|p| p.id == model.provider) {
            None => State::Unset(format!("нет провайдера {}", model.provider)),
            Some(p) => match p.state {
                RouteState::BadKey | RouteState::NoMoney => State::Down(p.text),
                _ => State::Up,
            },
        }
    }

    pub(crate) fn link(&self, id: &str) -> Result<&Link, String> {
        let connection = self.connections.get(id);
        connection
            .ok_or_else(|| format!("нет подключения {id}"))?
            .link()
    }

    pub(crate) fn connection(&self, id: &str) -> Option<&Arc<Connection>> {
        self.connections.get(id)
    }

    fn servers(&self) -> impl Iterator<Item = (&str, &crate::mcp::Client)> {
        self.connections
            .iter()
            .filter_map(|(id, c)| match c.link() {
                Ok(Link::Mcp(client)) => Some((id.as_str(), client)),
                _ => None,
            })
    }

    /// The MCP server that lists the tool now.
    fn server(&self, tool: &str) -> Option<(&Connection, &crate::mcp::Client)> {
        let connection = self.connections.get(tool.split_once("__")?.0)?;
        match connection.link() {
            Ok(Link::Mcp(client)) if client.lists(tool) => Some((connection, client)),
            _ => None,
        }
    }

    pub(crate) fn settings(&self, folder: &str) -> Value {
        json!(self.settings.get(folder))
    }

    pub(crate) fn missing(&self, folder: &str) -> Option<&String> {
        self.missing.get(folder)
    }

    fn store(&self, folder: &str) -> Store {
        self.stores.get(folder).cloned().unwrap_or_default()
    }

    pub(crate) fn time_zone(&self) -> TimeZone {
        let tz = self.deps.as_ref().map(|d| TimeZone::get(&d.tz));
        tz.and_then(Result::ok).unwrap_or(TimeZone::UTC)
    }

    pub(crate) fn deps(&self) -> Result<&Deps, String> {
        self.deps.as_ref().ok_or_else(|| "не на колонке".into())
    }

    pub(crate) fn engines(&self) -> Result<&Engines, String> {
        self.deps().map(|d| &d.engines)
    }

    pub(crate) fn cloud(&self) -> Result<&Cloud, String> {
        self.deps().map(|d| &d.cloud)
    }

    #[cfg(any(test, feature = "testing"))]
    pub(crate) fn of(
        fakes: Vec<crate::testing::Fake>,
        routes: BTreeMap<String, Route>,
        rules: Vec<Rule>,
    ) -> Self {
        let skills = fakes.iter().map(|f| Skill {
            id: f.skill.clone(),
            tools: vec![f.name.clone()],
            ha_domains: Vec::new(),
            prompt: None,
        });
        Self {
            skills: skills.collect(),
            tools: fakes.into_iter().map(Tool::fake).collect(),
            routes,
            rules,
            ..Self::default()
        }
    }
}

impl Tool {
    fn new(name: &str, t: &ToolSpec, folder: &Arc<Folder>) -> Self {
        let slow = t.uses.iter().any(|id| id != "device");
        let usual = if slow {
            Category::Action
        } else {
            Category::None
        };
        Self {
            definition: json!({"type": "function", "function": {
                "name": name, "description": t.description, "parameters": t.parameters}}),
            uses: t.uses.clone(),
            may: t.uses.iter().chain(&t.may_use).cloned().collect(),
            filler: t.filler.unwrap_or(usual),
            settles: t.settles,
            limit: Duration::from_secs(t.timeout_s),
            body: Body::Script(folder.clone()),
        }
    }

    fn folder(&self) -> Option<&Arc<Folder>> {
        match &self.body {
            Body::Script(folder) => Some(folder),
            #[cfg(any(test, feature = "testing"))]
            Body::Fake(_) => None,
        }
    }

    #[cfg(any(test, feature = "testing"))]
    fn fake(fake: crate::testing::Fake) -> (String, Self) {
        let tool = Self {
            definition: fake.definition(),
            uses: Vec::new(),
            may: Vec::new(),
            filler: fake.filler,
            settles: fake.settles,
            limit: Duration::ZERO,
            body: Body::Fake(fake.clone()),
        };
        (fake.name, tool)
    }
}

/// What a folder reaches beyond its own connections, for people to know.
pub(crate) fn reaches(folder: &Folder) -> BTreeSet<&str> {
    let m = &folder.manifest;
    let uses = m
        .tools
        .iter()
        .flat_map(|(_, t)| t.uses.iter().chain(&t.may_use));
    let timers = m.skills.iter().any(|(_, s)| s.timer.is_some());
    let own = |id: &&str| !m.connections.iter().any(|(own, _)| own == id);
    uses.map(String::as_str)
        .chain(timers.then_some(CAPABILITIES[0]))
        .filter(own)
        .collect()
}
