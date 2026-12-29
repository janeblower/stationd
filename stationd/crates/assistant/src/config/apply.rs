//! Saving settings.
#![allow(dead_code, unused_variables)]

use std::collections::BTreeMap;
use std::io;
use std::path::Path;

use serde::Deserialize;
use serde_json::{Value, json};
use stationd_helpers::{fs, json};
use stationd_providers::Secret;

use super::Config;

/// A change of the settings, as the panel sends it.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Edit {
    /// RFC 7386; with `replace` the whole config.
    pub patch: Value,
    pub replace: bool,
    /// By id, the path under `keys/`; `None` removes one.
    pub secrets: BTreeMap<String, Option<Secret>>,
    /// The one the change was made on.
    pub revision: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EditError {
    #[error("настройки уже изменились")]
    Stale,
    /// `path` is where, as in `voices[0].model`.
    #[error("{path}: {error}")]
    Invalid { path: String, error: String },
    #[error("{0}")]
    Io(String),
}

impl From<io::Error> for EditError {
    fn from(err: io::Error) -> Self {
        Self::Io(err.to_string())
    }
}

/// Writes the change over the file as it is now and gives the new config with
/// its revision. Nothing is written when anything is wrong.
pub fn apply(dir: &Path, edit: &Edit) -> Result<(Config, String), EditError> {
    let path = dir.join("config.json");
    let text = std::fs::read(&path).unwrap_or_default();
    if edit
        .revision
        .as_ref()
        .is_some_and(|r| *r != fs::revision(&text))
    {
        return Err(EditError::Stale);
    }
    let mut value = if edit.replace {
        json!({})
    } else {
        serde_json::from_slice(&text).unwrap_or_else(|_| json!({}))
    };
    json::merge(&mut value, &edit.patch);
    let config: Config =
        serde_path_to_error::deserialize(value).map_err(|err| EditError::Invalid {
            path: err.path().to_string(),
            error: err.into_inner().to_string(),
        })?;
    if let Some(id) = edit.secrets.keys().find(|id| !is_secret(id)) {
        return Err(EditError::Invalid {
            path: format!("secrets.{id}"),
            error: "нет такого ключа".into(),
        });
    }
    for (id, secret) in &edit.secrets {
        let file = dir.join("keys").join(id);
        match secret {
            Some(secret) => fs::write_atomic(&file, secret.expose().as_bytes(), true)?,
            None if file.exists() => std::fs::remove_file(file)?,
            None => {}
        }
    }
    let sparse = json::sparse(json!(config), &json!(Config::default()));
    let text = format!("{sparse:#}\n");
    fs::write_atomic(&path, text.as_bytes(), false)?;
    Ok((config, fs::revision(text.as_bytes())))
}

/// Names the config as it is on the disk now.
pub fn revision(dir: &Path) -> String {
    fs::revision(&std::fs::read(dir.join("config.json")).unwrap_or_default())
}

/// The ids of the secrets that are saved.
pub fn secrets(dir: &Path) -> Vec<String> {
    let names = |under: &str| {
        let entries = std::fs::read_dir(dir.join("keys").join(under));
        let mut names: Vec<String> = entries
            .into_iter()
            .flatten()
            .filter_map(|e| e.ok()?.file_name().into_string().ok())
            .map(|name| format!("{under}/{name}"))
            .collect();
        names.sort();
        names
    };
    let folders = names("integrations");
    names("providers")
        .into_iter()
        .chain(folders.iter().flat_map(|folder| names(folder)))
        .filter(|id| is_secret(id))
        .collect()
}

/// `providers/<id>` or `integrations/<folder>/<key>`, no way out of `keys/`.
fn is_secret(id: &str) -> bool {
    let parts: Vec<&str> = id.split('/').collect();
    let named = matches!(parts[..], ["providers", _] | ["integrations", _, _]);
    let word = |part: &&str| {
        !part.is_empty()
            && part
                .chars()
                .all(|c| matches!(c, 'a'..='z' | '0'..='9' | '_' | '-'))
    };
    named && parts.iter().all(word)
}

#[cfg(test)]
mod tests {
    use super::*;
    use stationd_helpers::testing::temp_dir;

    fn edit(value: Value) -> Edit {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn a_change_is_laid_over_the_file_with_its_secrets() {
        let dir = temp_dir("apply");
        let add = edit(json!({
            "patch": {"models": [{"provider": "openrouter", "model": "m"}], "record_phrases": false},
            "secrets": {"providers/openrouter": "k3y"},
        }));
        let (config, revision) = apply(&dir, &add).unwrap();
        assert_eq!(config.models.len(), 1);
        assert_eq!(super::revision(&dir), revision);
        assert_eq!(secrets(&dir), ["providers/openrouter"]);
        let text = std::fs::read_to_string(dir.join("config.json")).unwrap();
        assert!(!text.contains("record_phrases") && !text.contains("k3y"));

        let stale = edit(json!({"patch": {}, "revision": "0"}));
        assert_eq!(apply(&dir, &stale), Err(EditError::Stale));
        let bad = edit(json!({"patch": {"models": [{"provider": "x", "model": 5}]}}));
        let Err(EditError::Invalid { path, .. }) = apply(&dir, &bad) else {
            panic!("taken");
        };
        assert_eq!(path, "models[0].model");
        let out = edit(json!({"patch": {}, "secrets": {"providers/../x": "k3y"}}));
        assert!(matches!(apply(&dir, &out), Err(EditError::Invalid { .. })));

        let off =
            edit(json!({"patch": {}, "replace": true, "secrets": {"providers/openrouter": null}}));
        assert_eq!(apply(&dir, &off).unwrap().0, Config::default());
        assert!(secrets(&dir).is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
