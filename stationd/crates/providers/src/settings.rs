//! What the config says of providers and of the chains.

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// The step of an answer a model does.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum Stage {
    #[default]
    Models,
    Hearing,
    Voices,
    Decisions,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Settings {
    pub providers: BTreeMap<String, Provider>,
    pub models: Vec<ModelRoute>,
    pub hearing: Vec<HearingRoute>,
    pub voices: Vec<VoiceRoute>,
}

/// Its key is the file `keys/providers/<id>`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Provider {
    /// Without it the provider's id names the preset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preset: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

/// The API a chat model is asked over.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Wire {
    /// OpenAI's `/chat/completions`.
    Chat,
    /// OpenAI's `/responses`.
    Responses,
    /// Anthropic's `/messages`.
    Messages,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelRoute {
    pub provider: String,
    pub model: String,
    /// Without it, the preset's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wire: Option<Wire>,
    /// Laid over the request, except `model`, `stream`, `messages`, `input`.
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub extra: Map<String, Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HearingRoute {
    pub provider: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default = "russian")]
    pub language: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
}

fn russian() -> String {
    "ru".into()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VoiceRoute {
    pub provider: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voice: Option<String>,
    /// For people.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Asked of engines that pick a voice by language.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    /// Of raw PCM whose rate the engine does not tell.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    /// Put before each sentence, for voices that take a manner tag in the
    /// text, such as `[whispers]`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix: Option<String>,
    /// Speaks the whispered answers.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub whisper: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DecisionRoute {
    pub provider: String,
    pub model: String,
}

/// `<provider>/<model>`, or the provider alone.
fn key(provider: &str, model: Option<&str>) -> String {
    match model {
        Some(model) if !model.is_empty() => format!("{provider}/{model}"),
        _ => provider.to_owned(),
    }
}

impl ModelRoute {
    pub fn key(&self) -> String {
        key(&self.provider, Some(&self.model))
    }
}

impl HearingRoute {
    pub fn key(&self) -> String {
        key(&self.provider, self.model.as_deref())
    }
}

impl VoiceRoute {
    /// With the voice: two voices of a model rest apart.
    pub fn key(&self) -> String {
        let model = key(&self.provider, self.model.as_deref());
        key(&model, self.voice.as_deref())
    }
}

impl DecisionRoute {
    pub fn key(&self) -> String {
        key(&self.provider, Some(&self.model))
    }
}

/// A key or a token; its `Debug` output is redacted so that it cannot leak
/// into logs.
#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(transparent)]
pub struct Secret(String);

impl Secret {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(<redacted>)")
    }
}

/// The user's Home Assistant, for its speech engines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HaAccess {
    pub url: String,
    pub token: Secret,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn routes_read_and_write_only_what_was_set() {
        let model = json!({"provider": "openrouter", "model": "deepseek/v4"});
        let route: ModelRoute = serde_json::from_value(model.clone()).unwrap();
        assert_eq!(route.key(), "openrouter/deepseek/v4");
        assert_eq!(json!(route), model);
        let voice = json!({"provider": "x", "voice": "v", "whisper": true, "rate": 44_100});
        let route: VoiceRoute = serde_json::from_value(voice.clone()).unwrap();
        assert_eq!(route.key(), "x/v");
        assert_eq!(json!(route), voice);
        let heard: HearingRoute = serde_json::from_value(json!({"provider": "vosk"})).unwrap();
        assert_eq!(
            (heard.key().as_str(), heard.language.as_str()),
            ("vosk", "ru")
        );
        let typo = json!({"provider": "vosk", "modle": "x"});
        assert!(serde_json::from_value::<HearingRoute>(typo).is_err());
    }

    #[test]
    fn a_secret_does_not_show_in_debug_output() {
        assert!(!format!("{:?}", Secret::new("k3y")).contains("k3y"));
    }
}
