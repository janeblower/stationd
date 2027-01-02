//! The tool folders in use: loaded, kept fresh, shown and edited.

use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use stationd_core::{By, Command, Speaker};
use stationd_helpers::fs::write_atomic;
use stationd_helpers::journal::{Edge, log};
use stationd_helpers::lock;
use stationd_providers::Secret;
use tokio::sync::Notify;
use tokio::task::JoinHandle;

use crate::catalog::{Catalog, Stamp, stamp};
use crate::folder::{Folder, MANIFEST, Texts, builtin_revision, is_id};
use crate::script::{Failure, shown};
use crate::set::{Deps, ToolSet, Typed};
use crate::values::{Values, secret_file};
use crate::view;

const CHECK_EVERY: Duration = Duration::from_secs(60);

pub struct Skills {
    set: RwLock<Arc<ToolSet>>,
    /// What one load at a time leaves for the next.
    loaded: Mutex<Loaded>,
    changed: Notify,
}

#[derive(Default)]
struct Loaded {
    files: Stamp,
    timers: Option<JoinHandle<()>>,
}

impl Skills {
    /// Never fails: a bad folder is left out with its errors in
    /// [`Skills::view`]. Must run inside a tokio runtime, as `reload`: timers
    /// start at once.
    pub fn load(v: Values, d: Deps) -> Arc<Self> {
        // The guarded clients expect TLS to be set up.
        let _ = stationd_helpers::http::client();
        let skills = Self::with(ToolSet::default());
        skills.replace(Some((v, d)));
        skills
    }

    pub fn reload(&self, v: Values, d: Deps) {
        // Fakes stay as they are.
        if self.set().deps.is_some() {
            self.replace(Some((v, d)));
        }
    }

    /// Loads the folders with new settings, or with those in use by then.
    fn replace(&self, given: Option<(Values, Deps)>) {
        let mut loaded = lock(&self.loaded);
        let old = self.set();
        let in_use = || Some((old.values.clone(), old.deps.clone()?));
        let Some((v, d)) = given.or_else(in_use) else {
            return;
        };
        loaded.files = stamp(&d.skills_dir);
        let catalog = Arc::new(Catalog::load(&d.skills_dir));
        for (id, errors) in catalog.left_out() {
            log(format_args!("skills: {id} is left out: {errors:?}"));
        }
        let speaker = d.speaker.clone();
        let set = Arc::new(ToolSet::build(catalog, v, d, &old, None));
        *self.set.write().unwrap_or_else(PoisonError::into_inner) = set.clone();
        let before = loaded.timers.take();
        if let Some(before) = &before {
            before.abort();
        }
        loaded.timers = Some(tokio::spawn(run_timers(set, before, speaker)));
        self.changed.notify_one();
    }

    /// The tools now; a turn keeps the set it began with.
    pub fn set(&self) -> Arc<ToolSet> {
        let set = self.set.read().unwrap_or_else(PoisonError::into_inner);
        set.clone()
    }

    /// Checks connections, definitions and changed files, for ever.
    pub async fn maintain(self: Arc<Self>) {
        loop {
            self.reload_changed();
            let set = self.set();
            tokio::select! {
                () = set.refresh(None) => {
                    let _ = tokio::time::timeout(CHECK_EVERY, self.changed.notified()).await;
                }
                () = self.changed.notified() => {}
            }
        }
    }

    /// Loads the folders again if somebody edited them on the disk.
    fn reload_changed(&self) {
        let set = self.set();
        let Some(deps) = &set.deps else { return };
        if lock(&self.loaded).files != stamp(&deps.skills_dir) {
            self.replace(None);
        }
    }

    /// `GET /api/integrations`.
    pub fn view(&self) -> Value {
        view::view(&self.set())
    }

    /// `POST /api/integrations/check`.
    pub async fn check(&self, a: CheckAsk) -> Result<Value, String> {
        let set = self.trial(&a.id, None, &a.values, &a.secrets);
        let set = set.map_err(|errors| told(&errors))?;
        let folder = found(&set, &a.id)?;
        set.refresh(Some(&a.id)).await;
        let (state, why) = view::state(&set, &folder);
        let tools = view::tools(&set, &folder);
        let ok = state == "ok";
        let text = match why.as_str() {
            "" => format!("Работает, инструментов: {}", tools.len()),
            _ => why,
        };
        Ok(json!({ "ok": ok, "text": text, "tools": tools }))
    }

    /// `POST /api/integrations/options`.
    pub async fn options(&self, a: OptionsAsk) -> Result<Vec<Choice>, String> {
        let set = self.trial(&a.id, None, &a.values, &a.secrets);
        let set = set.map_err(|errors| told(&errors))?;
        let folder = found(&set, &a.id)?;
        let field = folder.manifest.fields.iter().find(|f| f.key == a.field);
        let field = field.ok_or_else(|| format!("нет поля {}", a.field))?;
        let Some(function) = &field.options_from else {
            return Ok(field.options.clone());
        };
        let options = set.options(&folder, function, &a.query).await?;
        serde_json::from_value(options).map_err(|e| format!("{function}: {e}"))
    }

    pub fn files(&self, id: &str) -> Option<Files> {
        let set = self.set();
        let files = set.catalog.texts(id)?.clone();
        Some(Files {
            source: set.catalog.source(id),
            files,
        })
    }

    /// Writes files of a folder, `None` removes one; the first write to a
    /// built-in copies it whole. Without `files` the user's folder goes. What is
    /// right is loaded at once, with the values of the last load.
    pub fn write(
        &self,
        id: &str,
        files: Option<BTreeMap<String, Option<String>>>,
    ) -> Result<(), Vec<FileError>> {
        let set = self.set();
        let of_folder = |error: String| vec![FileError::new("", error)];
        let deps = set.deps().map_err(of_folder)?;
        // One that is there already has a plain name, if a wrong one.
        let removed = files.is_none() && set.catalog.is_users(id);
        if !is_id(id) && !removed {
            return Err(of_folder(format!("имя папки {id:?} не подходит")));
        }
        let texts = files.map(|files| edited(&set, id, &files));
        let catalog = Arc::new(set.catalog.with(id, texts.clone())?);
        let trial = ToolSet::build(catalog, set.values.clone(), deps.clone(), &set, None);
        let dir = deps.skills_dir.join(id);
        save(&dir, texts.as_ref()).map_err(|e| of_folder(format!("{}: {e}", dir.display())))?;
        forget_moved_secrets(&set, &trial, id, deps);
        self.replace(None);
        Ok(())
    }

    /// `POST /api/integrations/try`: runs a tool with nothing done on the
    /// speaker.
    pub async fn try_tool(&self, a: TryAsk) -> Value {
        let set = match self.trial(&a.id, Some(&a.files), &Map::new(), &BTreeMap::new()) {
            Ok(set) => set,
            Err(errors) => {
                let first = errors.into_iter().next();
                let failure = first.map_or_else(
                    || String::new().into(),
                    |e| Failure {
                        error: e.error,
                        file: Some(e.file),
                        line: e.line,
                    },
                );
                return tried(Err(failure), &[], 0);
            }
        };
        let own = set
            .catalog
            .folder(&a.id)
            .is_some_and(|f| f.tool(&a.tool).is_some());
        if !own {
            let error = format!("в папке {} нет инструмента {}", a.id, a.tool);
            return tried(Err(error.into()), &[], 0);
        }
        let started = std::time::Instant::now();
        let out = set.run_script(&a.tool, Value::Object(a.args), true).await;
        tried(out.result, &out.logs, started.elapsed().as_millis())
    }

    /// The set as it would be with what is being typed in.
    fn trial(
        &self,
        id: &str,
        files: Option<&BTreeMap<String, Option<String>>>,
        values: &Map<String, Value>,
        secrets: &BTreeMap<String, Secret>,
    ) -> Result<Arc<ToolSet>, Vec<FileError>> {
        let set = self.set();
        let deps = set
            .deps()
            .map_err(|error| vec![FileError::new("", error)])?;
        let catalog = match files.filter(|files| !files.is_empty()) {
            Some(files) => Arc::new(set.catalog.with(id, Some(edited(&set, id, files)))?),
            None => set.catalog.clone(),
        };
        let mut all = set.values.clone();
        let own = all.integrations.entry(id.to_owned()).or_default();
        own.extend(values.clone());
        let typed = Typed {
            folder: id,
            secrets,
        };
        let trial = ToolSet::build(catalog, all, deps.clone(), &set, Some(&typed));
        Ok(Arc::new(trial))
    }

    /// Lets [`Skills::maintain`] go round at once.
    #[cfg(test)]
    pub(crate) fn poke(&self) {
        self.changed.notify_one();
    }

    pub(crate) fn with(set: ToolSet) -> Arc<Self> {
        Arc::new(Self {
            set: RwLock::new(Arc::new(set)),
            loaded: Mutex::default(),
            changed: Notify::new(),
        })
    }
}

/// Runs the timers of the skills until aborted, once those of the last set are
/// over and what they did to the volume and the voice is undone.
async fn run_timers(set: Arc<ToolSet>, before: Option<JoinHandle<()>>, speaker: Arc<dyn Speaker>) {
    if let Some(before) = before {
        let _ = before.await;
        let usual = Command::SpeechMode {
            percent: 100,
            whisper: false,
        };
        for command in [Command::VolumeCap(None), usual] {
            if let Err(why) = speaker.run(command, By::Skill) {
                log(format_args!("skills: {why}"));
            }
        }
    }
    let set = &set;
    let timers = set.timers().into_iter();
    let timers = timers.map(|(folder, skill, script, pause)| async move {
        let edge = Edge::new(&format!("skill {skill}, timer"));
        loop {
            edge.note(&set.run_timer(&folder, &skill, &script).await);
            tokio::time::sleep(pause).await;
        }
    });
    futures_util::future::join_all(timers).await;
}

fn found(set: &ToolSet, id: &str) -> Result<Arc<Folder>, String> {
    let folder = set.catalog.folder(id).cloned();
    folder.ok_or_else(|| format!("нет папки {id}"))
}

fn told(errors: &[FileError]) -> String {
    let texts: Vec<String> = errors.iter().map(FileError::to_string).collect();
    texts.join("; ")
}

fn tried(result: Result<Value, Failure>, logs: &[String], ms: u128) -> Value {
    let mut out = json!({ "logs": logs, "ms": ms as u64 });
    match result {
        Ok(value) if shown(&value).ends_with('…') => out["result"] = shown(&value).into(),
        Ok(value) => out["result"] = value,
        Err(failure) => {
            out["error"] = failure.error.into();
            if let Some(file) = failure.file {
                out["file"] = file.into();
            }
            if let Some(line) = failure.line {
                out["line"] = line.into();
            }
        }
    }
    out
}

/// The files of folder `id` with `files` laid over them. A copy of a built-in
/// one remembers which version it was made of.
fn edited(set: &ToolSet, id: &str, files: &BTreeMap<String, Option<String>>) -> Texts {
    let mut texts = set.catalog.texts(id).cloned().unwrap_or_default();
    for (name, text) in files {
        match text {
            Some(text) => _ = texts.insert(name.clone(), text.clone()),
            None => _ = texts.remove(name),
        }
    }
    let copied = !set.catalog.is_users(id);
    if let Some(revision) = builtin_revision(id).filter(|_| copied)
        && let Some(manifest) = texts.get_mut(MANIFEST)
        && !manifest.contains("\"copied_from\"")
    {
        *manifest = manifest.replacen('{', &format!("{{\n  \"copied_from\": \"{revision}\","), 1);
    }
    texts
}

/// Makes the folder hold `texts` and nothing else, or removes it.
fn save(dir: &PathBuf, texts: Option<&Texts>) -> std::io::Result<()> {
    let linked = std::fs::symlink_metadata(dir).is_ok_and(|meta| meta.is_symlink());
    if linked {
        return Err(std::io::Error::other("это ссылка, а не папка"));
    }
    let Some(texts) = texts else {
        return match std::fs::remove_dir_all(dir) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            done => done,
        };
    };
    for (name, text) in texts {
        write_atomic(&dir.join(name), text.as_bytes(), false)?;
    }
    for entry in std::fs::read_dir(dir)?.flatten() {
        let name = entry.file_name();
        let known = name.to_str().is_none_or(|name| {
            texts.contains_key(name) || crate::folder::file_limit(name).is_none()
        });
        if !known {
            std::fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}

/// A saved secret is only for the address it was saved for: edited files, or
/// somebody else's folder of the same name, must not take it elsewhere.
fn forget_moved_secrets(old: &ToolSet, new: &ToolSet, id: &str, deps: &Deps) {
    let Some(folder) = new.catalog.folder(id) else {
        let _ = std::fs::remove_dir_all(secret_file(&deps.dir, id, ""));
        return;
    };
    let address = |set: &ToolSet, id: &str| set.connection(id).and_then(|c| c.address.clone());
    for (connection, spec) in &folder.manifest.connections {
        let Some(auth) = &spec.auth else { continue };
        if address(old, connection) == address(new, connection) {
            continue;
        }
        let file = secret_file(&deps.dir, id, &auth.secret);
        if std::fs::remove_file(&file).is_ok() {
            log(format_args!(
                "skills: {id}: the address is new, {} is forgotten",
                auth.secret
            ));
        }
    }
}

/// Values and secrets that are only being typed in, over the saved ones.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CheckAsk {
    pub id: String,
    pub values: Map<String, Value>,
    pub secrets: BTreeMap<String, Secret>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct OptionsAsk {
    pub id: String,
    pub field: String,
    pub query: String,
    pub values: Map<String, Value>,
    pub secrets: BTreeMap<String, Secret>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TryAsk {
    pub id: String,
    /// Not saved yet, over the folder's.
    pub files: BTreeMap<String, Option<String>>,
    pub tool: String,
    pub args: Map<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Choice {
    pub value: Value,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Files {
    pub source: Origin,
    pub files: BTreeMap<String, String>,
}

/// Where a folder comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Origin {
    Builtin,
    User,
    /// The user's, in place of a built-in one.
    Override,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FileError {
    /// Empty when it is about the folder.
    pub file: String,
    pub line: Option<usize>,
    pub error: String,
}

impl fmt::Display for FileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.file.as_str() {
            "" => f.write_str(&self.error),
            file => write!(f, "{file}: {}", self.error),
        }
    }
}

impl FileError {
    pub(crate) fn new(file: &str, error: impl Into<String>) -> Self {
        Self {
            file: file.to_owned(),
            line: None,
            error: error.into(),
        }
    }
}
