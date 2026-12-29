//! What adding a model changes in the settings.

use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::{Map, Value, json};
use stationd_assistant::{Config, Edit};
use stationd_providers::{ListAsk, Model, ModelRoute, Need, Provider, Secret, preset};

/// The id of the user's own server, which has no better name.
const SERVER: &str = "server";

/// `POST /api/models/add`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Add {
    provider: Option<String>,
    preset: Option<String>,
    url: Option<String>,
    key: Option<Secret>,
    pub model: Model,
    /// Answers before the others.
    #[serde(default = "yes")]
    first: bool,
    /// Saves without trying it.
    #[serde(default)]
    pub unchecked: bool,
}

fn yes() -> bool {
    true
}

fn typed(text: Option<&str>) -> Option<&str> {
    text.map(str::trim).filter(|t| !t.is_empty())
}

impl Add {
    pub fn ask(&self) -> ListAsk {
        ListAsk {
            provider: self.provider.clone(),
            preset: self.preset.clone(),
            url: typed(self.url.as_deref()).map(str::to_owned),
            key: typed(self.key.as_ref().map(Secret::expose)).map(Secret::new),
            ..ListAsk::default()
        }
    }

    /// The change of `config`, which `revision` names, and the key of the new
    /// route; `None` when nothing known is asked for.
    pub fn edit(&self, config: &Config, revision: String) -> Option<(Edit, String)> {
        let ask = self.ask();
        let id = provider_id(&config.providers, &ask)?;
        let mut provider = Map::new();
        if let Some(preset) = ask.preset.filter(|p| ask.provider.is_none() && *p != id) {
            provider.insert("preset".into(), preset.into());
        }
        if let Some(url) = ask.url {
            provider.insert("url".into(), url.into());
        }
        let route = ModelRoute {
            provider: id.clone(),
            model: self.model.id.clone(),
            wire: self.model.wire,
            extra: self.model.extra.clone().unwrap_or_default(),
            timeout_ms: None,
        };
        let mut models = config.models.clone();
        let key = route.key();
        models.retain(|m| m.key() != key);
        let place = if self.first { 0 } else { models.len() };
        models.insert(place, route);
        let providers = Map::from_iter([(id.clone(), Value::Object(provider))]);
        let edit = Edit {
            patch: json!({"providers": providers, "models": models}),
            secrets: ask
                .key
                .map(|key| (format!("providers/{id}"), Some(key)))
                .into_iter()
                .collect(),
            revision: Some(revision),
            replace: false,
        };
        Some((edit, key))
    }
}

/// The provider asked for, or the one that already is this service at this
/// address, or a new id.
fn provider_id(providers: &BTreeMap<String, Provider>, ask: &ListAsk) -> Option<String> {
    if ask.provider.is_some() {
        return ask.provider.clone();
    }
    let preset = preset(ask.preset.as_deref()?)?;
    let same = providers
        .iter()
        .find(|(id, p)| p.preset.as_ref().unwrap_or(id) == preset.id && p.url == ask.url);
    if let Some((id, _)) = same {
        return Some(id.clone());
    }
    let own = preset.needs.contains(&Need::Url);
    let base = if own { SERVER } else { preset.id };
    let numbered = (2..).map(|n| format!("{base}{n}"));
    std::iter::once(base.to_owned())
        .chain(numbered)
        .find(|id| !providers.contains_key(id))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edit(config: &Value, add: Value) -> Edit {
        let config: Config = serde_json::from_value(config.clone()).unwrap();
        let add: Add = serde_json::from_value(add).unwrap();
        add.edit(&config, "r".into()).unwrap().0
    }

    #[test]
    fn a_model_comes_with_its_provider_key_and_settings() {
        let extra = json!({"reasoning": {"enabled": false}});
        let made = edit(
            &json!({}),
            json!({"preset": "openrouter", "key": " k3y\n",
                   "model": {"id": "a/b", "extra": extra, "wire": "responses"}}),
        );
        let route =
            json!({"provider": "openrouter", "model": "a/b", "wire": "responses", "extra": extra});
        assert_eq!(
            made.patch,
            json!({"providers": {"openrouter": {}}, "models": [route]})
        );
        let key = Some(Secret::new("k3y"));
        assert_eq!(made.secrets, [("providers/openrouter".into(), key)].into());
        assert_eq!(made.revision.as_deref(), Some("r"));
    }

    #[test]
    fn a_model_is_put_first_or_last_and_never_twice() {
        let config = json!({"providers": {"openrouter": {}}, "models": [
            {"provider": "openrouter", "model": "a"}, {"provider": "openrouter", "model": "b"},
        ]});
        let order = |model: &str, first: bool| {
            let add = json!({"provider": "openrouter", "model": {"id": model}, "first": first});
            let models = edit(&config, add).patch["models"].take();
            let models: Vec<ModelRoute> = serde_json::from_value(models).unwrap();
            models.into_iter().map(|m| m.model).collect::<String>()
        };
        assert_eq!(order("c", true), "cab");
        assert_eq!(order("c", false), "abc");
        assert_eq!(order("b", true), "ba");
    }

    #[test]
    fn a_second_server_gets_its_own_id_and_the_same_one_is_found() {
        let own =
            |url: &str| json!({"preset": "openai-compatible", "url": url, "model": {"id": "m"}});
        let config = json!({"providers": {
            "server": {"preset": "openai-compatible", "url": "http://a/v1"},
        }});
        let other = json!({"preset": "openai-compatible", "url": "http://b/v1"});
        assert_eq!(
            edit(&config, own(" http://b/v1 ")).patch["providers"],
            json!({"server2": other})
        );
        let same = edit(&config, own("http://a/v1"));
        assert_eq!(same.patch["models"][0]["provider"], "server");
        assert!(same.secrets.is_empty());

        let nobody: Add = serde_json::from_value(json!({"model": {"id": "m"}})).unwrap();
        assert!(nobody.edit(&Config::default(), "r".into()).is_none());
    }
}
