//! What the user has set for a folder, and `{field}` in its manifest.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value};
use stationd_helpers::journal::log;
use stationd_providers::{HaAccess, Secret};

use crate::folder::Folder;
use crate::manifest::{Field, FieldKind, SkillSpec};

const HOME_ASSISTANT: &str = "home_assistant";

/// What the config says of the skills.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Values {
    /// By folder, then by the key of the field; only what differs from the
    /// manifest's defaults.
    pub integrations: BTreeMap<String, Map<String, Value>>,
    /// Switches by skill id.
    pub skills: BTreeMap<String, bool>,
}

impl Values {
    pub(crate) fn is_on(&self, id: &str, skill: &SkillSpec) -> bool {
        self.skills.get(id).copied().unwrap_or(skill.enabled)
    }
}

/// The Home Assistant of the folder `home_assistant`, if it has an address and
/// a token.
pub fn ha_access(v: &Values, dir: &Path) -> Option<HaAccess> {
    let url = v.integrations.get(HOME_ASSISTANT)?.get("url")?.as_str()?;
    let url = url.trim();
    let token = secret(dir, HOME_ASSISTANT, "token")?;
    (!url.is_empty()).then(|| HaAccess {
        url: url.to_owned(),
        token: Secret::new(token),
    })
}

pub fn secret_file(dir: &Path, folder: &str, key: &str) -> PathBuf {
    dir.join("keys/integrations").join(folder).join(key)
}

pub fn secret(dir: &Path, folder: &str, key: &str) -> Option<String> {
    let text = std::fs::read_to_string(secret_file(dir, folder, key)).ok()?;
    Some(text.trim().to_owned()).filter(|t| !t.is_empty())
}

/// Every field of the folder but the secrets, with its default where the user
/// has set nothing, or nothing that suits it.
pub fn settings(folder: &Folder, given: Option<&Map<String, Value>>) -> Map<String, Value> {
    let open = |f: &&Field| f.kind != FieldKind::Secret;
    let fields = folder.manifest.fields.iter().filter(open);
    fields
        .map(|f| {
            let value = given.and_then(|g| g.get(&f.key)).filter(|v| !v.is_null());
            let value = value.filter(|value| match f.refuse(value) {
                None => true,
                Some(why) => {
                    log(format_args!("integrations.{}.{}: {why}", folder.id, f.key));
                    false
                }
            });
            (f.key.clone(), value.cloned().unwrap_or_else(|| f.unset()))
        })
        .collect()
}

static FIELD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\{([a-z0-9_]+)\}").expect("a constant pattern"));

/// The fields a template speaks of.
pub fn fields_in(template: &str) -> impl Iterator<Item = &str> {
    FIELD
        .captures_iter(template)
        .filter_map(|c| Some(c.get(1)?.as_str()))
}

/// `template` with its fields filled in. One that is only a field with a list
/// or a map gives every value of it; one with an unset field gives nothing.
pub fn fill(template: &str, settings: &Map<String, Value>) -> Vec<String> {
    let whole = template.strip_prefix('{').and_then(|t| t.strip_suffix('}'));
    match whole.and_then(|key| settings.get(key)) {
        Some(Value::Array(items)) => return items.iter().filter_map(text).collect(),
        Some(Value::Object(map)) => return map.values().filter_map(text).collect(),
        _ => {}
    }
    let mut unset = false;
    let filled = FIELD.replace_all(template, |c: &regex::Captures<'_>| {
        let value = settings.get(&c[1]).and_then(text);
        unset |= value.is_none();
        value.unwrap_or_default()
    });
    (!unset).then(|| filled.into_owned()).into_iter().collect()
}

fn text(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.trim().to_owned()).filter(|t| !t.is_empty()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use stationd_helpers::testing::temp_dir;

    use super::*;

    #[test]
    fn templates_take_values_and_whole_lists() {
        let settings = json!({"url": " http://a ", "feeds": ["http://b/1", "http://c/2"],
            "stations": {"x": "http://d"}, "n": 5, "none": null});
        let settings = settings.as_object().unwrap();
        for (template, filled) in [
            ("https://api", vec!["https://api"]),
            ("{url}/v1", vec!["http://a/v1"]),
            ("{feeds}", vec!["http://b/1", "http://c/2"]),
            ("{stations}", vec!["http://d"]),
            ("n={n}", vec!["n=5"]),
            ("{none}", vec![]),
            ("x{missing}", vec![]),
        ] {
            assert_eq!(fill(template, settings), filled, "{template}");
        }
    }

    #[test]
    fn home_assistant_is_lent_only_with_an_address_and_a_token() {
        let dir = temp_dir("ha-access");
        let url = json!({"url": "http://ha:8123 "});
        let values = Values {
            integrations: [(HOME_ASSISTANT.into(), url.as_object().unwrap().clone())].into(),
            ..Values::default()
        };
        assert_eq!(ha_access(&values, &dir), None);
        let file = secret_file(&dir, HOME_ASSISTANT, "token");
        stationd_helpers::fs::write_atomic(&file, b"t0k\n", true).unwrap();
        let access = ha_access(&values, &dir).unwrap();
        assert_eq!(
            (access.url.as_str(), access.token.expose()),
            ("http://ha:8123", "t0k")
        );
        assert_eq!(ha_access(&Values::default(), &dir), None);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
