//! What a provider offers: the lists the panel picks a model from.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use stationd_core::ProviderError;
use stationd_helpers::fs::revision;
use stationd_helpers::{http, lock};
use tokio::time::Instant;

use crate::api::{Api, MAX_JSON, bad, send};
use crate::{Preset, Secret, Stage, Wire};

const FRESH: Duration = Duration::from_secs(3600);
/// Every key that is typed makes a list of its own.
const MAX_LISTS: usize = 16;

/// A provider of the config, a preset, or either with what is being typed: a
/// key that is saved goes only to the address it was saved for.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ListAsk {
    pub provider: Option<String>,
    pub preset: Option<String>,
    pub url: Option<String>,
    pub key: Option<Secret>,
    pub stage: Stage,
    pub refresh: bool,
}

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum AskError {
    /// The user typed it wrong: `key` or `url`.
    #[error("{error}")]
    Field { field: &'static str, error: String },
    #[error("{0}")]
    Remote(String),
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct ModelList {
    pub models: Vec<Model>,
    /// An older list, because the provider does not answer now.
    pub stale: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Model {
    pub id: String,
    pub name: String,
    pub context: Option<u64>,
    /// Dollars for a million tokens.
    pub price_in: Option<f64>,
    pub price_out: Option<f64>,
    /// Copied into the route with `extra` when the model is chosen.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wire: Option<Wire>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extra: Option<Map<String, Value>>,
    pub voices: Vec<String>,
    pub hint: String,
    pub recommended: bool,
}

/// The lists fetched so far.
#[derive(Default)]
pub(crate) struct Lists(Mutex<HashMap<String, (Instant, Vec<Model>)>>);

impl Lists {
    pub(crate) fn key(base: &str, key: Option<&Secret>, stage: Stage) -> String {
        let key = key.map_or("", Secret::expose);
        revision(format!("{base}\n{key}\n{stage:?}").as_bytes())
    }

    /// The list and whether it is fresh.
    pub(crate) fn get(&self, key: &str) -> Option<(Vec<Model>, bool)> {
        let (at, models) = lock(&self.0).get(key)?.clone();
        Some((models, at.elapsed() < FRESH))
    }

    pub(crate) fn put(&self, key: String, models: Vec<Model>) {
        let mut lists = lock(&self.0);
        if lists.len() >= MAX_LISTS {
            lists.clear();
        }
        lists.insert(key, (Instant::now(), models));
    }
}

/// An entry of any provider's `/models`. Nothing but the id is sure to be
/// there, or to be of the type it was yesterday.
#[derive(Default, Deserialize)]
#[serde(default)]
struct Entry {
    id: Value,
    name: Value,
    display_name: Value,
    context_length: Value,
    context_window: Value,
    max_context_length: Value,
    max_input_tokens: Value,
    pricing: Value,
    supported_parameters: Value,
    supported_voices: Value,
    /// Paths that serve it: OpenRouter, then CommandCode.
    endpoints: Value,
    supported_endpoints: Value,
    reasoning: Value,
    reasoning_efforts: Value,
    capabilities: Value,
    active: Value,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Page {
    data: Option<Vec<Entry>>,
}

/// The models of an HTTP provider for `stage`.
pub(crate) async fn list(api: &Api, stage: Stage) -> Result<Vec<Model>, ProviderError> {
    let preset = api.preset;
    let path = match (preset.id, stage) {
        ("openrouter", Stage::Hearing) => "models?output_modalities=transcription",
        ("openrouter", Stage::Voices) => "models?output_modalities=speech",
        ("openrouter", Stage::Decisions) => "models?output_modalities=decisions",
        // A page is of 20 without this.
        ("anthropic", _) => "models?limit=1000",
        // Its list has only those that talk.
        (_, Stage::Decisions) => return Ok(known_decisions(preset)),
        _ => "models",
    };
    let request = api.request(Method::GET, path);
    let response = match send(request).await {
        // A server of one's own may have no list; the model is typed then.
        Err(ProviderError::Status { status: 404, .. }) if preset.url.is_none() => {
            return Ok(Vec::new());
        }
        other => other?,
    };
    let body = http::body(response, MAX_JSON).await?;
    let entries: Vec<Entry> = match body.trim_ascii_start().first() {
        Some(b'[') => serde_json::from_slice(&body).map_err(bad)?,
        _ => {
            let page: Page = serde_json::from_slice(&body).map_err(bad)?;
            page.data.unwrap_or_default()
        }
    };
    Ok(models(preset, stage, &entries))
}

fn known_decisions(preset: &Preset) -> Vec<Model> {
    let models = preset.decisions.map_or(&[][..], |d| d.models);
    let models = models.iter().map(|id| Model {
        id: (*id).to_owned(),
        name: (*id).to_owned(),
        ..Model::default()
    });
    models.collect()
}

fn models(preset: &Preset, stage: Stage, entries: &[Entry]) -> Vec<Model> {
    let named: Vec<(&str, &Entry)> = entries
        .iter()
        .filter_map(|e| Some((e.id.as_str()?.trim_start_matches("models/"), e)))
        .filter(|(_, e)| e.active != false)
        .collect();
    let mut fit: Vec<_> = named.clone();
    fit.retain(|(id, e)| serves(e, stage).unwrap_or_else(|| sounds_like(id, stage)));
    // The names on a server of one's own may say nothing.
    if fit.is_empty() && preset.url.is_none() {
        fit = named;
    }
    let mut models: Vec<Model> = fit
        .into_iter()
        .map(|(id, e)| model(preset, stage, id, e))
        .collect();
    models.sort_by_key(|m| !m.recommended);
    models
}

/// Whether the list itself says that the model can do the `stage`; a model that
/// takes no tools is of no use for answers.
fn serves(e: &Entry, stage: Stage) -> Option<bool> {
    let path = match stage {
        Stage::Models => "/chat/completions",
        Stage::Hearing => "/audio/transcriptions",
        Stage::Voices => "/audio/speech",
        Stage::Decisions => "/decisions",
    };
    let has = |list: &Value, what: &str| {
        let mut list = list.as_array()?.iter().filter_map(Value::as_str);
        Some(list.any(|v| v.ends_with(what)))
    };
    let able = |what: &str| e.capabilities[what].as_bool();
    let path = has(&e.endpoints, path);
    match stage {
        Stage::Models => {
            let tools = has(&e.supported_parameters, "tools").or(able("function_calling"));
            let talks = path.or(able("completion_chat"));
            // CommandCode lists only models that talk, each over its own APIs.
            let listed = e.supported_endpoints.is_array().then_some(true);
            (tools.is_some() || talks.is_some())
                .then(|| tools != Some(false) && talks != Some(false))
                .or(listed)
        }
        Stage::Hearing => path.or(able("audio_transcription")),
        Stage::Voices => path.or(able("audio_speech")),
        Stage::Decisions => path,
    }
}

const EARS: &[&str] = &["whisper", "transcri", "asr", "stt", "parakeet"];
const VOICES: &[&str] = &["tts", "speech", "piper", "kokoro", "orpheus"];
/// In the names of models that neither talk, nor hear, nor speak.
const OTHERS: &[&str] = &[
    "embed",
    "image",
    "moderation",
    "rerank",
    "realtime",
    "-live",
    "veo",
    "sora",
    "guard",
    "ocr",
    "dall-e",
    "audio",
];

/// What the name says, when the list says nothing.
fn sounds_like(id: &str, stage: Stage) -> bool {
    let id = id.to_lowercase();
    let any = |parts: &[&str]| parts.iter().any(|p| id.contains(p));
    match stage {
        Stage::Hearing => any(EARS),
        Stage::Voices => any(VOICES),
        _ => !any(EARS) && !any(VOICES) && !any(OTHERS),
    }
}

fn model(preset: &Preset, stage: Stage, id: &str, e: &Entry) -> Model {
    let name = [&e.display_name, &e.name];
    let name = name.into_iter().find_map(Value::as_str).unwrap_or(id);
    let context = [
        &e.context_length,
        &e.context_window,
        &e.max_context_length,
        &e.max_input_tokens,
    ];
    let voices = e.supported_voices.as_array().into_iter().flatten();
    let mut model = Model {
        id: id.to_owned(),
        name: name.to_owned(),
        voices: voices
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect(),
        hint: hint(id, e).into(),
        ..Model::default()
    };
    // The rest has a meaning only for a model that is paid by tokens.
    if stage == Stage::Models {
        let context = context.into_iter().find_map(Value::as_u64);
        model.context = context.filter(|n| *n > 0);
        model.price_in = price(&e.pricing["prompt"]);
        model.price_out = price(&e.pricing["completion"]);
        model.wire = wire(e);
        model.extra = no_thinking(preset, id, e);
        model.recommended = preset.recommended == Some(id);
    }
    model
}

fn hint(id: &str, e: &Entry) -> &'static str {
    if e.reasoning["mandatory"] == true {
        "Сначала думает, отвечает медленнее"
    } else if id.ends_with(":free") {
        "Бесплатно, с лимитом запросов"
    } else {
        ""
    }
}

/// From dollars for a token, written as text; -1 is a price that varies.
fn price(value: &Value) -> Option<f64> {
    let price: f64 = value.as_str()?.parse().ok()?;
    (price >= 0.0).then(|| (price * 1e10).round() / 1e4)
}

/// The API of a model that the usual one does not serve.
fn wire(e: &Entry) -> Option<Wire> {
    let served = e.supported_endpoints.as_array()?;
    let has = |path: &str| served.iter().any(|p| p == path);
    if has("/chat/completions") {
        None
    } else if has("/messages") {
        Some(Wire::Messages)
    } else {
        has("/responses").then_some(Wire::Responses)
    }
}

/// What turns thinking off: a voice cannot wait for it. Only where the list or
/// the documentation of the provider says that the model allows it.
fn no_thinking(preset: &Preset, id: &str, e: &Entry) -> Option<Map<String, Value>> {
    let starts = |names: &[&str]| names.iter().any(|n| id.starts_with(n));
    let types = &e.capabilities["thinking"]["types"];
    let efforts = e.reasoning_efforts.as_array().into_iter().flatten();
    let (allowed, extra) = match preset.id {
        "openrouter" => (
            e.reasoning["mandatory"] == false,
            json!({"reasoning": {"enabled": false}}),
        ),
        "anthropic" => (
            types["disabled"]["supported"] == true,
            json!({"thinking": {"type": "disabled"}}),
        ),
        "mistral" => (
            efforts.into_iter().any(|e| e == "none"),
            json!({"reasoning_effort": "none"}),
        ),
        "deepseek" => (true, json!({"thinking": {"type": "disabled"}})),
        "zai" => (
            id == "glm-5" || starts(&["glm-4.7", "glm-5.1", "glm-5.2"]),
            json!({"thinking": {"type": "disabled"}}),
        ),
        "gemini" => (
            starts(&["gemini-2.5-flash"]),
            json!({"reasoning_effort": "none"}),
        ),
        // Not in its documentation; tried with these two families.
        "commandcode" => (
            starts(&["deepseek/deepseek-v4", "tencent/hy4"]),
            json!({"reasoning_effort": "off"}),
        ),
        _ => return None,
    };
    let Value::Object(extra) = extra else {
        return None;
    };
    allowed.then_some(extra)
}

#[cfg(test)]
mod tests;
