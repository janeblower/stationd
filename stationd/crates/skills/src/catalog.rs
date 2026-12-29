//! Every tool folder, the built-in ones and the user's.

use std::collections::BTreeMap;
use std::io;
use std::path::Path;
use std::sync::Arc;
use std::time::SystemTime;

use stationd_helpers::journal::log;

use crate::folder::{CAPABILITIES, Folder, MANIFEST, Texts, builtin, file_limit};
use crate::{FileError, Origin};

const MAX_FOLDERS: usize = 64;

type Read = Result<Texts, Vec<FileError>>;

/// The folders that work, by `order`, and what is wrong with the others.
#[derive(Default)]
pub struct Catalog {
    pub folders: Vec<Arc<Folder>>,
    /// The errors of a folder left out and what else is wrong in one that works.
    pub errors: BTreeMap<String, Vec<FileError>>,
    /// The user's folders as they are on the disk.
    user: BTreeMap<String, Read>,
}

impl Catalog {
    pub fn load(dir: &Path) -> Self {
        let user = subfolders(dir)
            .into_iter()
            .map(|id| {
                let texts = read(&dir.join(&id));
                (id, texts)
            })
            .collect();
        Self::new(user)
    }

    /// A user's folder goes in place of the built-in one of its name. One that is
    /// wrong or takes a name used by another is left out, and the built-in one is
    /// back.
    fn new(user: BTreeMap<String, Read>) -> Self {
        let mut errors: BTreeMap<String, Vec<FileError>> = BTreeMap::new();
        let mut accepted: BTreeMap<&str, Arc<Folder>> = BTreeMap::new();
        for (id, texts) in &user {
            let texts = texts.clone();
            let parsed = texts.and_then(|texts| Folder::parse(id, users(id), texts));
            let parsed = parsed.and_then(|folder| {
                let others = builtin().iter().filter(|(other, _)| *other != id);
                let others = others.map(|(_, folder)| folder).chain(accepted.values());
                let taken = taken(&folder, others);
                if taken.is_empty() {
                    Ok(folder)
                } else {
                    Err(taken)
                }
            });
            match parsed {
                Ok(folder) => _ = accepted.insert(id, Arc::new(folder)),
                Err(wrong) => _ = errors.insert(id.clone(), wrong),
            }
        }
        for (id, folder) in builtin() {
            accepted.entry(id).or_insert_with(|| folder.clone());
        }
        let mut folders: Vec<_> = accepted.into_values().collect();
        folders.sort_by_key(|f| f.manifest.order);
        for folder in &folders {
            let unknown = unknown_names(folder, &folders);
            let warnings = folder.warnings.iter().cloned().chain(unknown);
            errors
                .entry(folder.id.clone())
                .or_default()
                .extend(warnings);
        }
        errors.retain(|_, wrong| !wrong.is_empty());
        Self {
            folders,
            errors,
            user,
        }
    }

    /// The folders as they would be with these files of the folder `id`, or
    /// without the user's one.
    pub fn with(&self, id: &str, texts: Option<Texts>) -> Result<Self, Vec<FileError>> {
        let mut user = self.user.clone();
        let given = texts.is_some();
        match texts {
            Some(texts) => user.insert(id.to_owned(), Ok(texts)),
            None => user.remove(id),
        };
        let catalog = Self::new(user);
        let loaded = catalog
            .folder(id)
            .is_some_and(|f| f.origin != Origin::Builtin);
        match catalog.errors.get(id) {
            Some(errors) if given && !loaded => Err(errors.clone()),
            _ => Ok(catalog),
        }
    }

    pub fn folder(&self, id: &str) -> Option<&Arc<Folder>> {
        self.folders.iter().find(|f| f.id == id)
    }

    /// Whether the user has a folder `id`, right or wrong.
    pub fn is_users(&self, id: &str) -> bool {
        self.user.contains_key(id)
    }

    /// Whose the folder is, also when the user's own one does not load.
    pub fn source(&self, id: &str) -> Origin {
        if self.is_users(id) {
            users(id)
        } else {
            Origin::Builtin
        }
    }

    /// The files of the user's folder, else of the built-in one.
    pub fn texts(&self, id: &str) -> Option<&Texts> {
        match self.user.get(id) {
            Some(read) => read.as_ref().ok(),
            None => self.folder(id).map(|f| &f.files),
        }
    }

    /// What is wrong with the user's folders that are left out.
    pub fn left_out(&self) -> impl Iterator<Item = (&String, &Vec<FileError>)> {
        self.errors.iter().filter(|(id, _)| {
            let folder = self.folder(id);
            self.is_users(id) && folder.is_none_or(|f| f.origin == Origin::Builtin)
        })
    }
}

fn users(id: &str) -> Origin {
    if builtin().contains_key(id) {
        Origin::Override
    } else {
        Origin::User
    }
}

fn taken<'a>(folder: &Folder, others: impl Iterator<Item = &'a Arc<Folder>>) -> Vec<FileError> {
    others
        .flat_map(|other| {
            let same = |(what, id)| other.ids().any(|used| used == (what, id));
            let ids = folder.ids().filter(move |id| same(*id));
            ids.map(|(what, id)| {
                let error = format!("{what} {id}: имя занято папкой {}", other.id);
                FileError::new(MANIFEST, error)
            })
            .collect::<Vec<_>>()
        })
        .collect()
}

/// Tools and connections of no folder that `folder` names.
fn unknown_names(folder: &Folder, all: &[Arc<Folder>]) -> Vec<FileError> {
    let connection = |id: &str| {
        all.iter()
            .any(|f| f.manifest.connections.iter().any(|(c, _)| c == id))
    };
    let tool = |name: &str| match name.split_once("__") {
        Some((id, _)) => connection(id),
        None => all.iter().any(|f| f.tool(name).is_some()),
    };
    let m = &folder.manifest;
    let uses = m
        .tools
        .iter()
        .flat_map(|(_, t)| t.uses.iter().chain(&t.may_use));
    let tools = m.skills.iter().flat_map(|(_, s)| &s.tools);
    let lost = uses
        .filter(|id| !CAPABILITIES.contains(&id.as_str()) && !connection(id))
        .map(|id| format!("нет подключения {id}"))
        .chain(
            tools
                .filter(|name| !tool(name))
                .map(|name| format!("нет инструмента {name}")),
        );
    lost.map(|error| FileError::new(MANIFEST, error)).collect()
}

fn subfolders(dir: &Path) -> Vec<String> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Vec::new(),
        Err(e) => {
            log(format_args!("skills: read {}: {e}", dir.display()));
            return Vec::new();
        }
    };
    let mut ids: Vec<String> = entries
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|name| !name.starts_with('.'))
        .collect();
    ids.sort();
    ids.truncate(MAX_FOLDERS);
    ids
}

/// The files of a folder; other people's names, such as `README.md`, are passed
/// over.
fn read(dir: &Path) -> Read {
    let failed = |file: &str, error: String| vec![FileError::new(file, error)];
    let entries = std::fs::read_dir(dir).map_err(|e| failed("", e.to_string()))?;
    let mut texts = Texts::new();
    for entry in entries.filter_map(Result::ok) {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let Some(limit) = file_limit(&name) else {
            continue;
        };
        let meta = std::fs::symlink_metadata(entry.path());
        let meta = meta.map_err(|e| failed(&name, e.to_string()))?;
        if !meta.is_file() {
            return Err(failed(&name, "это не обычный файл".into()));
        }
        if meta.len() > limit as u64 {
            return Err(failed(&name, format!("больше {} КиБ", limit >> 10)));
        }
        let text = std::fs::read_to_string(entry.path());
        texts.insert(
            name.clone(),
            text.map_err(|e| failed(&name, e.to_string()))?,
        );
    }
    Ok(texts)
}

/// The files of `dir` as of now, to tell when they change.
pub type Stamp = Vec<(String, u64, Option<SystemTime>)>;

pub fn stamp(dir: &Path) -> Stamp {
    let mut files = Stamp::new();
    for id in subfolders(dir) {
        for entry in std::fs::read_dir(dir.join(&id))
            .into_iter()
            .flatten()
            .flatten()
        {
            let Ok(meta) = entry.metadata() else { continue };
            let name = format!("{id}/{}", entry.file_name().to_string_lossy());
            files.push((name, meta.len(), meta.modified().ok()));
        }
        files.push((id, 0, None));
    }
    files.sort();
    files
}
