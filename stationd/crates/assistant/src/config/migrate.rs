//! The settings of 0.4 in today's form. Nothing else knows the old keys.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde_json::{Map, Value, json};
use stationd_helpers::fs::write_atomic;
use stationd_helpers::journal::log;

use super::{Config, EditError, FILE, apply, from_value};
use crate::home::Problem;

mod package;
mod routes;
mod script;
mod skills;

/// What an old config becomes.
#[derive(Default)]
struct New {
    config: Map<String, Value>,
    /// Files under `keys/` with the files of old they are copied from, the
    /// first that is there.
    keys: Vec<(String, Vec<PathBuf>)>,
    /// Files under the config's directory.
    files: BTreeMap<String, String>,
    /// What has no place any more, for people.
    lost: Vec<String>,
}

impl New {
    fn integration(&mut self, folder: &str, key: &str, value: Value) {
        if !value.is_null() {
            self.config["integrations"][folder][key] = value;
        }
    }

    fn switch(&mut self, skill: &str, on: bool) {
        self.config["skills"][skill] = on.into();
    }
}

/// Rewrites the config of `dir` if it is an old one, and says what was lost.
pub(super) fn run(dir: &Path) -> Result<Vec<Problem>, Problem> {
    if !is_old(dir) {
        return Ok(Vec::new());
    }
    let lost = migrate(dir).map_err(|err| {
        log(format_args!("config: not migrated: {err:#}"));
        let text = format!(
            "Настройки версии 0.4 не перенеслись, работают обычные. Старый файл цел: {err:#}"
        );
        Problem::bad("config", text)
    })?;
    if lost.is_empty() {
        log(format_args!("config: migrated from 0.4"));
        return Ok(Vec::new());
    }
    let lost = lost.join("; ");
    // The panel shows it only until the next start.
    log(format_args!("config: migrated from 0.4 without: {lost}"));
    let text = format!("Настройки версии 0.4 перенесены, кроме: {lost}");
    Ok(vec![Problem::warn("migration", text)])
}

/// 0.4 did not start without `listen`, and there is no such key today.
fn is_old(dir: &Path) -> bool {
    let text = std::fs::read(dir.join(FILE)).unwrap_or_default();
    serde_json::from_slice(&text).is_ok_and(|v: Value| v.get("listen").is_some())
}

fn migrate(dir: &Path) -> Result<Vec<String>> {
    // Made by hand and then used instead of the other.
    let by_hand = dir.join("nomaind").join(FILE);
    let source = if by_hand.is_file() {
        by_hand
    } else {
        dir.join(FILE)
    };
    let text = std::fs::read(&source).with_context(|| source.display().to_string())?;
    write_atomic(&dir.join("config.json.v1"), &text, false)?;
    let old: Value = serde_json::from_slice(&text)?;
    let mut new = convert(&old, dir, source.parent().unwrap_or(dir));
    let config = fitting(Value::Object(new.config), &mut new.lost)?;
    copy_keys(dir, &new.keys)?;
    for (name, text) in &new.files {
        write_atomic(&dir.join(name), text.as_bytes(), false)?;
    }
    apply::save(dir, &config)?;
    Ok(new.lost)
}

/// `value` as a config, without what 0.4 let pass and today's does not: one odd
/// value must not cost all the others.
fn fitting(mut value: Value, lost: &mut Vec<String>) -> Result<Config> {
    loop {
        match from_value(value.clone()) {
            Err(EditError::Invalid { path, error }) if remove(&mut value, &path) => {
                lost.push(format!("{path} ({error})"));
            }
            done => return Ok(done?),
        }
    }
}

/// Takes out what `path` leads to, such as `voices[0].model`, or if that is not
/// there the nearest thing around it; and a list with nothing left.
fn remove(value: &mut Value, path: &str) -> bool {
    let keys = path.split(['.', '[', ']']).filter(|key| !key.is_empty());
    remove_at(value, &keys.collect::<Vec<_>>())
}

fn remove_at(value: &mut Value, keys: &[&str]) -> bool {
    let Some((key, rest)) = keys.split_first() else {
        return false;
    };
    let inner = match &mut *value {
        Value::Array(items) => key.parse().ok().and_then(|n: usize| items.get_mut(n)),
        other => other.get_mut(key),
    };
    let Some(inner) = inner else { return false };
    if remove_at(inner, rest) && *inner != json!([]) {
        return true;
    }
    match value {
        Value::Object(map) => map.remove(*key).is_some(),
        Value::Array(items) => key.parse().is_ok_and(|n| {
            items.remove(n);
            true
        }),
        _ => false,
    }
}

fn copy_keys(dir: &Path, keys: &[(String, Vec<PathBuf>)]) -> Result<()> {
    for (id, sources) in keys {
        let found = sources.iter().find_map(|f| std::fs::read_to_string(f).ok());
        if let Some(key) = found.as_deref().map(str::trim).filter(|k| !k.is_empty()) {
            write_atomic(&dir.join("keys").join(id), key.as_bytes(), true)?;
        }
    }
    Ok(())
}

/// Where a file an old config names may be: 0.4 took the path as it is.
fn places(dir: &Path, name: &Value) -> Vec<PathBuf> {
    let path = Path::new(name.as_str().unwrap_or_default());
    let beside = path.file_name().map(|n| dir.join("keys").join(n));
    [path.to_owned()].into_iter().chain(beside).collect()
}

fn convert(old: &Value, dir: &Path, old_dir: &Path) -> New {
    let sections = json!({"integrations": {}, "skills": {}, "providers": {}});
    let mut new = New::default();
    if let Value::Object(sections) = sections {
        new.config = sections;
    }
    routes::convert(old, dir, &mut new);
    skills::convert(old, dir, old_dir, &mut new);
    settings(old, &mut new);
    files(old, dir, &mut new);
    new
}

/// What is neither a route nor a skill.
fn settings(old: &Value, new: &mut New) {
    let voice = &old["user_voice"];
    if voice["whisper_at_night"] == true {
        new.integration("night", "whisper", true.into());
    }
    let switch = |mode: &Value| match mode.as_str() {
        Some("on") => json!(true),
        Some("off") => json!(false),
        _ => Value::Null,
    };
    let platform = &old["platform"];
    let wake: Vec<&str> = list(&platform["wake"])
        .filter_map(|w| Path::new(w.as_str()?).file_name()?.to_str())
        .collect();
    let speaker = set([
        ("wake", (!wake.is_empty()).then_some(wake).into()),
        ("led_color", platform["led_color"].clone()),
        ("wifi_country", platform["wifi_country"].clone()),
    ]);
    let user_voice = set([
        ("whisper", switch(&voice["whisper"])),
        ("noise", switch(&voice["noise"])),
        ("tempo", switch(&voice["rate"])),
    ]);
    let fillers = set([
        ("enabled", old["fillers"]["enabled"].clone()),
        ("phrases", old["fillers"]["phrases"].clone()),
    ]);
    let rest = set([
        ("timezone", old["timezone"].clone()),
        ("prompt", old["assistant"]["system_prompt"].clone()),
        ("record_phrases", old["capture"].is_object().into()),
        ("speaker", speaker),
        ("user_voice", user_voice),
        ("fillers", fillers),
        ("panel", set([("listen", old["ui"]["listen"].clone())])),
    ]);
    if let Value::Object(rest) = rest {
        new.config.extend(rest);
    }
}

/// What the config told of files and is known by the files now.
fn files(old: &Value, dir: &Path, new: &mut New) {
    let model = old["platform"]["model"].as_str().filter(|m| *m != "auto");
    if let Some(id) = model.filter(|_| !dir.join("profile.json").exists()) {
        let profile = format!("{:#}\n", json!({"id": id}));
        new.files.insert("profile.json".into(), profile);
    }
    let password = "ui-password";
    if !dir.join("keys").join(password).exists() {
        let from = places(dir, &old["ui"]["password_file"]);
        new.keys.push((password.into(), from));
    }
}

/// An object of what is set: no nulls and no empty texts.
fn set<const N: usize>(pairs: [(&str, Value); N]) -> Value {
    let given = pairs.into_iter().filter(|(_, v)| !v.is_null() && v != "");
    given.map(|(k, v)| (k.to_owned(), v)).collect()
}

/// Null when it is the default of 0.4, which is not worth writing.
fn unless(value: &Value, default: Value) -> Value {
    if *value == default {
        Value::Null
    } else {
        value.clone()
    }
}

fn list(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten()
}

fn entries(value: &Value) -> impl Iterator<Item = (&String, &Value)> {
    value.as_object().into_iter().flatten()
}

#[cfg(test)]
mod tests;
