//! One tool folder: its files read, checked and compiled.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, LazyLock, OnceLock};

use regex::Regex;
use stationd_helpers::fs::revision;
use stationd_helpers::journal::log;

use crate::manifest::{FieldKind, Manifest, SkillSpec, ToolSpec};
use crate::script::Script;
use crate::values::fields_in;
use crate::{FileError, Origin, Route, Rule};

pub type Texts = BTreeMap<String, String>;

pub const MANIFEST: &str = "manifest.json";
pub const LIB: &str = "lib";
/// What a tool may use beside connections.
pub const CAPABILITIES: [&str; 3] = ["device", "model", "alice"];
const MAX_FOLDER_BYTES: usize = 512 << 10;

/// The folders that come with stationd.
static BUILTIN: &[(&str, &[(&str, &str)])] = include!(concat!(env!("OUT_DIR"), "/builtin.rs"));

/// The files of a built-in folder.
pub fn builtin_files(id: &str) -> Option<Texts> {
    let (_, files) = BUILTIN.iter().find(|(name, _)| *name == id)?;
    let owned = |(name, text): &(&str, &str)| ((*name).to_owned(), (*text).to_owned());
    Some(files.iter().map(owned).collect())
}

/// Names a version of a built-in folder.
pub fn builtin_revision(id: &str) -> Option<String> {
    let files = builtin_files(id)?;
    Some(revision(format!("{files:?}").as_bytes()))
}

/// Every built-in folder, compiled once.
pub fn builtin() -> &'static BTreeMap<String, Arc<Folder>> {
    static LOADED: OnceLock<BTreeMap<String, Arc<Folder>>> = OnceLock::new();
    LOADED.get_or_init(|| {
        let ids = BUILTIN.iter().map(|(id, _)| *id);
        ids.filter_map(|id| {
            let files = builtin_files(id)?;
            match Folder::parse(id, Origin::Builtin, files) {
                Ok(folder) => Some((id.to_owned(), Arc::new(folder))),
                Err(errors) => {
                    log(format_args!("skills: built-in {id}: {errors:?}"));
                    None
                }
            }
        })
        .collect()
    })
}

pub struct Folder {
    pub id: String,
    pub origin: Origin,
    pub files: Texts,
    pub manifest: Manifest,
    /// By file name without `.rhai`; [`LIB`] is among them.
    pub scripts: BTreeMap<String, Script>,
    pub routes: Vec<(String, Route)>,
    pub rules: Vec<Rule>,
    /// What does not keep it from working.
    pub warnings: Vec<FileError>,
}

impl Folder {
    pub fn parse(id: &str, origin: Origin, files: Texts) -> Result<Self, Vec<FileError>> {
        let mut errors = check_files(id, &files);
        let manifest = match read_manifest(&files) {
            Ok(manifest) => manifest,
            Err(error) => {
                errors.push(error);
                return Err(errors);
            }
        };
        let lib = files.get("lib.rhai").map(|text| Script::lib(text));
        let lib = lib.transpose().unwrap_or_else(|error| {
            errors.push(error);
            None
        });
        let mut scripts = BTreeMap::new();
        for (file, stem) in files
            .keys()
            .filter_map(|f| Some((f, f.strip_suffix(".rhai")?)))
        {
            if stem == LIB {
                continue;
            }
            match Script::compile(file, &files[file], lib.as_ref()) {
                Ok(script) => _ = scripts.insert(stem.to_owned(), script),
                Err(error) => errors.push(error),
            }
        }
        scripts.extend(lib.map(|lib| (LIB.to_owned(), lib)));
        let mut wrong = Wrong::default();
        check_fields(&manifest, &scripts, &mut wrong);
        check_connections(&manifest, &mut wrong);
        check_tools(&manifest, &files, &mut wrong);
        check_skills(&manifest, &files, &mut wrong);
        let (routes, rules) = read_routes(id, &manifest, &mut wrong);
        errors.extend(wrong.0.into_iter().map(|error| in_manifest(None, error)));
        if !errors.is_empty() {
            return Err(errors);
        }
        let warnings = unclaimed(&manifest, &files);
        Ok(Self {
            id: id.to_owned(),
            origin,
            files,
            manifest,
            scripts,
            routes,
            rules,
            warnings,
        })
    }

    pub fn tool(&self, name: &str) -> Option<&ToolSpec> {
        let (_, spec) = self.manifest.tools.iter().find(|(id, _)| id == name)?;
        Some(spec)
    }

    pub fn prompt(&self, skill: &str) -> Option<&str> {
        self.files.get(&format!("{skill}.md")).map(|p| p.trim())
    }

    /// The names no other folder may have, by what they name.
    pub fn ids(&self) -> impl Iterator<Item = (&'static str, &str)> {
        let m = &self.manifest;
        let connections = m.connections.iter().map(|(id, _)| ("подключение", id));
        let tools = m.tools.iter().map(|(id, _)| ("инструмент", id));
        let skills = m.skills.iter().map(|(id, _)| ("навык", id));
        connections
            .chain(tools)
            .chain(skills)
            .map(|(what, id)| (what, id.as_str()))
    }
}

pub fn in_manifest(line: Option<usize>, error: String) -> FileError {
    FileError {
        file: MANIFEST.into(),
        line,
        error,
    }
}

/// Of a folder, a tool, a skill, a connection or a route.
pub fn is_id(id: &str) -> bool {
    static ID: LazyLock<Regex> =
        LazyLock::new(|| Regex::new("^[a-z][a-z0-9_]{0,31}$").expect("a constant pattern"));
    ID.is_match(id) && !id.contains("__")
}

/// Whether a folder may have a file so named, and how long it may be.
pub fn file_limit(name: &str) -> Option<usize> {
    let (stem, kind) = name.split_once('.')?;
    let plain = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_';
    if stem.is_empty() || !stem.chars().all(plain) {
        return None;
    }
    match kind {
        "json" => Some(64 << 10),
        "rhai" => Some(32 << 10),
        "md" => Some(4 << 10),
        _ => None,
    }
}

fn check_files(id: &str, files: &Texts) -> Vec<FileError> {
    let of = |file: &str, error: String| FileError {
        file: file.to_owned(),
        line: None,
        error,
    };
    let mut errors: Vec<FileError> = files
        .iter()
        .filter_map(|(name, text)| match file_limit(name) {
            None => Some(of(
                name,
                "имя файла: a-z, 0-9, _ и .json, .rhai или .md".into(),
            )),
            Some(limit) if text.len() > limit => {
                Some(of(name, format!("больше {} КиБ", limit >> 10)))
            }
            Some(_) => None,
        })
        .collect();
    if files.values().map(String::len).sum::<usize>() > MAX_FOLDER_BYTES {
        errors.push(of(
            "",
            format!("папка больше {} КиБ", MAX_FOLDER_BYTES >> 10),
        ));
    }
    if !is_id(id) {
        errors.push(of(
            "",
            format!("имя папки {id:?}: a-z, 0-9, _, до 32 знаков"),
        ));
    }
    errors
}

fn read_manifest(files: &Texts) -> Result<Manifest, FileError> {
    let text = files
        .get(MANIFEST)
        .ok_or_else(|| in_manifest(None, "файла нет".into()))?;
    serde_json::from_str(text).map_err(|e| in_manifest(Some(e.line()), e.to_string()))
}

/// What is wrong in the manifest.
#[derive(Default)]
struct Wrong(Vec<String>);

impl Wrong {
    fn unless(&mut self, fine: bool, error: impl FnOnce() -> String) {
        if !fine {
            self.0.push(error());
        }
    }

    fn ids<'a>(&mut self, what: &str, ids: impl Iterator<Item = &'a String>) {
        for id in ids {
            self.unless(is_id(id), || {
                format!("{what} {id:?}: a-z, 0-9, _, до 32 знаков")
            });
        }
    }
}

fn check_fields(m: &Manifest, scripts: &BTreeMap<String, Script>, wrong: &mut Wrong) {
    let mut keys = BTreeSet::new();
    wrong.ids("fields", m.fields.iter().map(|f| &f.key));
    for f in &m.fields {
        let key = &f.key;
        wrong.unless(keys.insert(key), || format!("поле {key} описано дважды"));
        if let Some(why) = f.default.as_ref().and_then(|d| f.refuse(d)) {
            wrong.0.push(format!("поле {key}, default: {why}"));
        }
        let lists = matches!(f.kind, FieldKind::Choice | FieldKind::Multi);
        wrong.unless(
            !lists || f.options_from.is_some() || !f.options.is_empty(),
            || format!("поле {key}: нужны options или options_from"),
        );
        if let Some(name) = &f.options_from {
            let found = scripts.get(LIB).is_some_and(|lib| lib.has(name, 1));
            wrong.unless(found, || {
                format!("поле {key}: в lib.rhai нет fn {name}(query)")
            });
        }
    }
}

fn check_connections(m: &Manifest, wrong: &mut Wrong) {
    wrong.ids("connections", m.connections.iter().map(|(id, _)| id));
    let field = |key: &str| m.fields.iter().find(|f| f.key == key);
    for (id, c) in &m.connections {
        wrong.unless(!CAPABILITIES.contains(&id.as_str()), || {
            format!("подключение {id}: имя занято")
        });
        let templates = c
            .hosts
            .iter()
            .chain(c.headers.values())
            .chain([&c.base_url]);
        for key in templates.flat_map(|t| fields_in(t)) {
            let open = field(key).is_some_and(|f| f.kind != FieldKind::Secret);
            wrong.unless(open, || format!("подключение {id}: нет поля {{{key}}}"));
        }
        if let Some(auth) = &c.auth {
            let secret = field(&auth.secret).is_some_and(|f| f.kind == FieldKind::Secret);
            wrong.unless(secret, || {
                format!("подключение {id}: нет секретного поля {}", auth.secret)
            });
        }
        wrong.unless((1..=30).contains(&c.timeout_s), || {
            format!("подключение {id}: timeout_s от 1 до 30")
        });
    }
}

fn check_tools(m: &Manifest, files: &Texts, wrong: &mut Wrong) {
    wrong.ids("tools", m.tools.iter().map(|(id, _)| id));
    for (name, t) in &m.tools {
        wrong.unless(files.contains_key(&format!("{name}.rhai")), || {
            format!("инструмент {name}: нет файла {name}.rhai")
        });
        wrong.unless(
            t.parameters["type"] == "object" && t.parameters["properties"].is_object(),
            || format!("инструмент {name}: parameters — JSON Schema объекта с properties"),
        );
        wrong.unless(!t.description.trim().is_empty(), || {
            format!("инструмент {name}: пустой description")
        });
        wrong.unless((1..=30).contains(&t.timeout_s), || {
            format!("инструмент {name}: timeout_s от 1 до 30")
        });
    }
}

fn check_skills(m: &Manifest, files: &Texts, wrong: &mut Wrong) {
    wrong.ids("skills", m.skills.iter().map(|(id, _)| id));
    for (id, s) in &m.skills {
        for key in s.ha_domains.iter().flat_map(|d| fields_in(d)) {
            let known = m.fields.iter().any(|f| f.key == key);
            wrong.unless(known, || format!("навык {id}: нет поля {{{key}}}"));
        }
        let Some(timer) = &s.timer else { continue };
        wrong.unless(timer.every_s >= 5, || format!("навык {id}: every_s от 5"));
        let script = &timer.script;
        wrong.unless(
            script.ends_with(".rhai") && files.contains_key(script),
            || format!("навык {id}: нет скрипта {script}"),
        );
    }
}

/// The routes and, in the order of the manifest, their rules. A folder that
/// names none is a route of its own.
fn read_routes(id: &str, m: &Manifest, wrong: &mut Wrong) -> (Vec<(String, Route)>, Vec<Rule>) {
    let every = || {
        m.skills
            .iter()
            .map(|(id, _)| id.clone())
            .collect::<Vec<_>>()
    };
    if m.routes.is_empty() {
        let offers = m.skills.iter().any(|(_, s)| !s.tools.is_empty());
        let route = offers.then(|| (id.to_owned(), own_route(m, every())));
        return (route.into_iter().collect(), Vec::new());
    }
    wrong.ids("routes", m.routes.iter().map(|(id, _)| id));
    let mut routes = Vec::new();
    let mut rules = Vec::new();
    for (route, spec) in &m.routes {
        let skills = spec.skills.clone().unwrap_or_else(every);
        for skill in skills
            .iter()
            .filter(|s| !m.skills.iter().any(|(id, _)| id == *s))
        {
            wrong.0.push(format!("маршрут {route}: нет навыка {skill}"));
        }
        if let Some(call) = &spec.call {
            let own = m.tools.iter().any(|(name, _)| name == call);
            wrong.unless(own, || format!("маршрут {route}: нет инструмента {call}"));
        }
        for (i, rule) in spec.rules.iter().enumerate() {
            match Rule::compile(rule, Some(route)) {
                Ok(rule) => rules.push(rule),
                Err(why) => wrong
                    .0
                    .push(format!("маршрут {route}, правило {}: {why}", i + 1)),
            }
            wrong.unless(rule.route.is_none(), || {
                format!("маршрут {route}, правило {}: route здесь лишний", i + 1)
            });
        }
        let found = Route {
            about: spec.about.clone(),
            skills,
            call: spec.call.clone(),
        };
        routes.push((route.clone(), found));
    }
    (routes, rules)
}

fn own_route(m: &Manifest, skills: Vec<String>) -> Route {
    let said = m.skills.iter().flat_map(|(_, s)| &s.examples).take(3);
    let said: Vec<String> = said.map(|e| format!("«{e}»")).collect();
    let about = if m.description.is_empty() {
        &m.title
    } else {
        &m.description
    };
    let about = about.trim_end_matches('.');
    Route {
        about: if said.is_empty() {
            about.to_owned()
        } else {
            format!("{about}, например {}", said.join(", "))
        },
        skills,
        call: None,
    }
}

/// Files nothing in the manifest speaks of.
fn unclaimed(m: &Manifest, files: &Texts) -> Vec<FileError> {
    let timers = m
        .skills
        .iter()
        .filter_map(|(_, s): &(_, SkillSpec)| s.timer.as_ref());
    let claimed: BTreeSet<String> = [MANIFEST.to_owned(), "lib.rhai".to_owned()]
        .into_iter()
        .chain(m.tools.iter().map(|(name, _)| format!("{name}.rhai")))
        .chain(m.skills.iter().map(|(id, _)| format!("{id}.md")))
        .chain(timers.map(|t| t.script.clone()))
        .collect();
    files
        .keys()
        .filter(|name| !claimed.contains(*name))
        .map(|name| FileError {
            file: name.clone(),
            line: None,
            error: "файл не используется: его нет в manifest.json".into(),
        })
        .collect()
}
