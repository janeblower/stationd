//! Saving settings.

use std::collections::BTreeMap;
use std::io;
use std::path::Path;
use std::sync::Mutex;

use serde::Deserialize;
use serde_json::{Value, json};
use stationd_helpers::{fs, json, lock};
use stationd_providers::{Secret, preset};
use stationd_skills::Folders;

use super::check::{is_word, preset_of};
use super::{BACKUP, Config, FILE, from_value, in_effect, invalid, read};

/// A change of the settings, as the panel sends it.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Edit {
    /// RFC 7386; with `replace` the whole config.
    pub patch: Value,
    pub replace: bool,
    /// By id, the path under `keys/`; `None` removes one.
    pub secrets: BTreeMap<String, Option<Secret>>,
    /// The one the change was made on; a change of a list and `replace` need it.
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
    static SAVING: Mutex<()> = Mutex::new(());
    let _one_at_a_time = lock(&SAVING);

    let text = read(&dir.join(FILE))?;
    match &edit.revision {
        Some(seen) if *seen != fs::revision(&text) => return Err(EditError::Stale),
        None if edit.replace || has_list(&edit.patch) => {
            return Err(invalid("revision", "нужна версия изменяемых настроек"));
        }
        _ => {}
    }
    let (old, broken) = in_effect(dir, &text);
    let mut value = if edit.replace { json!({}) } else { json!(old) };
    if !edit.patch.is_null() {
        json::merge(&mut value, &edit.patch);
    }
    let new = from_value(value)?;
    if new.panel != old.panel {
        return Err(invalid("panel", "меняется только в файле на колонке"));
    }
    let folders = Folders::load(&dir.join(&new.skills_dir));
    if let Some((path, error)) = folders.refuse(&old.values(), &new.values()) {
        return Err(invalid(path, error));
    }
    check_secrets(edit)?;
    let orphans = moved_secrets(dir, edit, &folders, &old, &new)?;

    save_secrets(dir, edit, &orphans)?;
    let kept = if broken.is_some() {
        "config.json.bad"
    } else {
        BACKUP
    };
    fs::write_atomic(&dir.join(kept), &text, false)?;
    let revision = save(dir, &new)?;
    Ok((new, revision))
}

/// Writes what differs from the defaults; gives the revision.
pub(super) fn save(dir: &Path, config: &Config) -> io::Result<String> {
    let sparse = json::sparse(json!(config), &json!(Config::default()));
    let text = format!("{sparse:#}\n");
    fs::write_atomic(&dir.join(FILE), text.as_bytes(), false)?;
    Ok(fs::revision(text.as_bytes()))
}

fn has_list(value: &Value) -> bool {
    match value {
        Value::Array(_) => true,
        Value::Object(map) => map.values().any(has_list),
        _ => false,
    }
}

fn check_secrets(edit: &Edit) -> Result<(), EditError> {
    for (id, secret) in &edit.secrets {
        if !is_secret(id) {
            return Err(invalid(format!("secrets.{id}"), "нет такого ключа"));
        }
        let empty = |s: &Secret| s.expose().trim().is_empty();
        if secret.as_ref().is_some_and(empty) {
            return Err(invalid(format!("secrets.{id}"), "ключ пустой"));
        }
    }
    Ok(())
}

/// A saved secret goes only to the address it was saved for: with a new one it
/// has to be typed again. Gives those whose address is gone, to be removed.
fn moved_secrets(
    dir: &Path,
    edit: &Edit,
    folders: &Folders,
    old: &Config,
    new: &Config,
) -> Result<Vec<String>, EditError> {
    let mut orphans = Vec::new();
    for id in secrets(dir) {
        let is = addresses(folders, new, &id);
        if edit.secrets.contains_key(&id) || is == addresses(folders, old, &id) {
            continue;
        }
        if !is.is_empty() {
            let error = "адрес изменился, введите ключ ещё раз";
            return Err(invalid(format!("secrets.{id}"), error));
        }
        orphans.push(id);
    }
    Ok(orphans)
}

/// Where the secret `id` may be sent.
fn addresses(folders: &Folders, config: &Config, id: &str) -> Vec<String> {
    match id.split('/').collect::<Vec<_>>()[..] {
        ["providers", id] => {
            let provider = config.providers.get(id);
            let url = provider.and_then(|p| p.url.clone());
            let own = provider.map_or_else(|| preset(id), |p| preset_of(id, p));
            let url = url.or_else(|| own?.url.map(str::to_owned));
            let mut urls: Vec<String> = url
                .map(|u| u.trim_end_matches('/').to_owned())
                .into_iter()
                .collect();
            if config.live.provider == id
                && let Some(live_url) = config
                    .live
                    .url
                    .as_deref()
                    .map(str::trim)
                    .filter(|u| !u.is_empty())
            {
                let live_url = live_url.trim_end_matches('/').to_owned();
                if !urls.contains(&live_url) {
                    urls.push(live_url);
                }
            }
            urls
        }
        ["integrations", folder, key] => folders.addresses(folder, key, &config.values()),
        _ => Vec::new(),
    }
}

fn save_secrets(dir: &Path, edit: &Edit, orphans: &[String]) -> io::Result<()> {
    let typed = edit.secrets.iter().map(|(id, s)| (id, s.as_ref()));
    for (id, secret) in typed.chain(orphans.iter().map(|id| (id, None))) {
        let file = dir.join("keys").join(id);
        match secret {
            Some(secret) => fs::write_atomic(&file, secret.expose().trim().as_bytes(), true)?,
            None if file.exists() => std::fs::remove_file(file)?,
            None => {}
        }
    }
    Ok(())
}

/// Names the config as it is on the disk now.
pub fn revision(dir: &Path) -> String {
    fs::revision(&std::fs::read(dir.join(FILE)).unwrap_or_default())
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
    named && parts.iter().all(|part| is_word(part))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    use stationd_helpers::testing::temp_dir;

    struct Speaker(PathBuf);

    impl Speaker {
        fn new(name: &str) -> Self {
            Self(temp_dir(name))
        }

        /// The change `value`, made on the settings as they are now.
        fn apply(&self, mut value: Value) -> Result<Config, EditError> {
            value["revision"] = revision(&self.0).into();
            let edit: Edit = serde_json::from_value(value).unwrap();
            apply(&self.0, &edit).map(|(config, _)| config)
        }

        fn refused(&self, value: Value) -> String {
            let before = revision(&self.0);
            match self.apply(value) {
                Err(EditError::Invalid { path, .. }) => {
                    assert_eq!(revision(&self.0), before);
                    path
                }
                other => panic!("{other:?}"),
            }
        }

        fn text(&self, name: &str) -> String {
            std::fs::read_to_string(self.0.join(name)).unwrap()
        }
    }

    impl Drop for Speaker {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_change_is_laid_over_the_file_with_its_secrets() {
        let s = Speaker::new("apply");
        let add = json!({
            "patch": {"providers": {"openrouter": {}},
                      "models": [{"provider": "openrouter", "model": "m"}],
                      "record_phrases": false},
            "secrets": {"providers/openrouter": " k3y\n"},
        });
        assert_eq!(s.apply(add).unwrap().models.len(), 1);
        assert_eq!(secrets(&s.0), ["providers/openrouter"]);
        assert_eq!(s.text("keys/providers/openrouter"), "k3y");
        let text = s.text(FILE);
        assert!(!text.contains("record_phrases") && !text.contains("k3y"));

        assert_eq!(
            s.refused(json!({"patch": {"models": [{"provider": "x", "model": 5}]}})),
            "models[0].model"
        );
        let off = json!({"replace": true, "secrets": {"providers/openrouter": null}});
        assert_eq!(s.apply(off).unwrap(), Config::default());
        assert!(secrets(&s.0).is_empty());
        assert_eq!(s.text(FILE), "{}\n");
        assert_eq!(s.text(BACKUP), text);
    }

    #[test]
    fn an_older_revision_is_stale_and_a_list_needs_one() {
        let s = Speaker::new("stale");
        let made = |value: Value| apply(&s.0, &serde_json::from_value(value).unwrap());
        let seen = revision(&s.0);
        made(json!({"patch": {"record_phrases": true}})).unwrap();
        let stale = json!({"patch": {"record_phrases": false}, "revision": seen});
        assert_eq!(made(stale), Err(EditError::Stale));
        for change in [
            json!({"patch": {"router": {"alice_first": ["news"]}}}),
            json!({"replace": true}),
        ] {
            let Err(EditError::Invalid { path, .. }) = made(change) else {
                panic!("taken");
            };
            assert_eq!(path, "revision");
        }
    }

    #[test]
    fn an_edit_by_hand_is_kept() {
        let s = Speaker::new("by-hand");
        std::fs::write(s.0.join(FILE), r#"{"prompt": "Короче."}"#).unwrap();
        let config = s.apply(json!({"patch": {"record_phrases": true}})).unwrap();
        assert!(config.record_phrases);
        assert_eq!(config.prompt, "Короче.");
    }

    #[test]
    fn a_broken_file_is_put_aside_and_the_last_good_one_is_changed() {
        let s = Speaker::new("broken-save");
        std::fs::write(s.0.join(BACKUP), r#"{"prompt": "Короче."}"#).unwrap();
        std::fs::write(s.0.join(FILE), "{oops").unwrap();
        let config = s.apply(json!({"patch": {"record_phrases": true}})).unwrap();
        assert_eq!(config.prompt, "Короче.");
        assert_eq!(s.text("config.json.bad"), "{oops");
        assert!(s.text(BACKUP).contains("Короче"));
    }

    #[test]
    fn the_panels_own_address_and_wild_secrets_are_refused() {
        let s = Speaker::new("refused");
        let panel = json!({"patch": {"panel": {"listen": "0.0.0.0:80"}}});
        assert_eq!(s.refused(panel), "panel");
        for id in [
            "providers/../x",
            "ui-password",
            "integrations/x",
            "providers/a/b",
        ] {
            let path = s.refused(json!({"secrets": {id: "k3y"}}));
            assert_eq!(path, format!("secrets.{id}"));
        }
        let empty = json!({"secrets": {"providers/openai": " "}});
        assert_eq!(s.refused(empty), "secrets.providers/openai");
    }

    #[test]
    fn a_saved_secret_does_not_go_to_a_new_address() {
        let s = Speaker::new("moved");
        s.apply(json!({
            "patch": {"providers": {"home": {"preset": "openai-compatible", "url": "http://a/v1"},
                                    "openrouter": {}},
                      "integrations": {"music": {"url": "https://a"}, "search": {"sources": ["alice"]}}},
            "secrets": {"providers/home": "k3y", "providers/openrouter": "k3y",
                        "integrations/music/token": "k3y", "integrations/search/key": "k3y"},
        }))
        .unwrap();

        let home = json!({"patch": {"providers": {"home": {"url": "http://b/v1"}}}});
        assert_eq!(s.refused(home.clone()), "secrets.providers/home");
        let music = json!({"patch": {"integrations": {"music": {"url": "https://b"}}}});
        assert_eq!(s.refused(music), "secrets.integrations/music/token");
        let to_preset = json!({"patch": {"providers": {"openrouter": {"url": "http://b"}}}});
        assert_eq!(s.refused(to_preset), "secrets.providers/openrouter");

        let mut with_key = home;
        with_key["secrets"] = json!({"providers/home": "n3w"});
        s.apply(with_key).unwrap();
        assert_eq!(s.text("keys/providers/home"), "n3w");
        s.apply(json!({"patch": {"integrations": {"search": {"sources": ["tavily"]}}}}))
            .unwrap();

        let gone = json!({"patch": {"providers": {"home": null, "openrouter": null}}});
        s.apply(gone).unwrap();
        let left = secrets(&s.0);
        assert!(!left.contains(&"providers/home".into()), "{left:?}");
        assert!(left.contains(&"providers/openrouter".into()), "{left:?}");
    }

    /// A folder of the user's whose address is not written as one.
    fn put_folder(s: &Speaker) {
        let manifest = json!({"title": "Полив",
            "fields": [{"key": "host", "type": "text", "title": "Хост"},
                       {"key": "zone", "type": "number", "title": "Зона", "max": 4},
                       {"key": "token", "type": "secret", "title": "Ключ"}],
            "connections": {"pump": {"base_url": "http://{host}/", "auth": {"secret": "token"}}},
            "skills": {"pump": {"title": "Насос", "tools": []}}});
        let file = s.0.join("skills/pump/manifest.json");
        fs::write_atomic(&file, manifest.to_string().as_bytes(), false).unwrap();
    }

    #[test]
    fn what_no_folder_takes_is_refused_but_what_was_there_stays() {
        let s = Speaker::new("no-folder");
        put_folder(&s);
        let left =
            r#"{"integrations": {"gone": {"a": 1}, "night": {"x": 1}}, "skills": {"gone": true}}"#;
        std::fs::write(s.0.join(FILE), left).unwrap();
        for (patch, path) in [
            (
                json!({"integrations": {"nihgt": {"start": "22:00"}}}),
                "integrations.nihgt.start",
            ),
            (
                json!({"integrations": {"night": {"strat": "22:00"}}}),
                "integrations.night.strat",
            ),
            (
                json!({"integrations": {"night": {"start": "ночью"}}}),
                "integrations.night.start",
            ),
            (
                json!({"integrations": {"pump": {"zone": 5}}}),
                "integrations.pump.zone",
            ),
            (
                json!({"integrations": {"pump": {"token": "k3y"}}}),
                "integrations.pump.token",
            ),
            (json!({"skills": {"nihgt": true}}), "skills.nihgt"),
        ] {
            assert_eq!(s.refused(json!({ "patch": patch })), path);
        }
        let good = json!({"patch": {"skills": {"night": true, "pump": false},
            "integrations": {"night": {"start": "22:00", "end": ""}, "pump": {"zone": 4}}}});
        assert_eq!(s.apply(good).unwrap().integrations["gone"]["a"], 1);
    }

    #[test]
    fn a_host_without_a_scheme_is_an_address_too() {
        let s = Speaker::new("moved-host");
        put_folder(&s);
        let host = |host: &str| json!({"patch": {"integrations": {"pump": {"host": host}}}});
        let mut first = host("a.lan");
        first["secrets"] = json!({"integrations/pump/token": "k3y"});
        s.apply(first).unwrap();
        s.apply(json!({"patch": {"integrations": {"pump": {"zone": 1}}}}))
            .unwrap();
        assert_eq!(s.text("keys/integrations/pump/token"), "k3y");
        assert_eq!(s.refused(host("b.lan")), "secrets.integrations/pump/token");
    }
}
