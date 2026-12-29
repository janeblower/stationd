//! `ha_script` tools: Home Assistant scripts offered to the model, their
//! `fields` turned into parameters, and the import that makes them.

use std::collections::BTreeSet;

use anyhow::bail;
use serde::Serialize;
use serde_json::{Map, Value, json};

use super::web::RESULT_MAX_CHARS;
use crate::legacy::config::{HaScriptTool, Implementation, Plugin, Skill, Tool};

/// The plugin and the skill that imported scripts land in.
pub const PLUGIN: &str = "ha_scripts";
const TITLE: &str = "Скрипты Home Assistant";
const HA: &str = "home_assistant";

/// A script as Home Assistant describes it, ready to become a tool.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Found {
    pub id: String,
    pub title: String,
    pub description: String,
    pub parameters: Value,
}

/// The scripts among the `script` domain's services: those that also exist
/// as `script.*` entities, which leaves out `turn_on`, `reload` and the like.
pub fn found(services: &Value, states: &Value) -> Vec<Found> {
    let names: Vec<(&str, &str)> = states
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| {
            let id = s["entity_id"].as_str()?.strip_prefix("script.")?;
            Some((id, s["attributes"]["friendly_name"].as_str().unwrap_or(id)))
        })
        .collect();
    let script_services = services
        .as_array()
        .into_iter()
        .flatten()
        .find(|d| d["domain"] == "script")
        .and_then(|d| d["services"].as_object());
    let Some(script_services) = script_services else {
        return Vec::new();
    };
    names
        .into_iter()
        .filter_map(|(id, friendly)| {
            let service = script_services.get(id)?;
            let text = |key: &str| {
                service[key]
                    .as_str()
                    .map(str::trim)
                    .filter(|t| !t.is_empty())
            };
            let title = text("name").unwrap_or(friendly).to_owned();
            let empty = Map::new();
            Some(Found {
                id: id.to_owned(),
                description: text("description").unwrap_or(&title).to_owned(),
                title,
                parameters: parameters(service["fields"].as_object().unwrap_or(&empty)),
            })
        })
        .collect()
}

/// A JSON schema for a script's `fields`; fields in collapsible sections
/// count as top-level ones, as Home Assistant passes them.
pub fn parameters(fields: &Map<String, Value>) -> Value {
    let mut properties = Map::new();
    let mut required = Vec::new();
    collect_fields(fields, &mut properties, &mut required);
    let mut schema = json!({"type": "object", "properties": properties});
    if !required.is_empty() {
        schema["required"] = json!(required);
    }
    schema
}

fn collect_fields(
    fields: &Map<String, Value>,
    properties: &mut Map<String, Value>,
    required: &mut Vec<String>,
) {
    for (name, field) in fields {
        if let Some(inner) = field["fields"].as_object() {
            collect_fields(inner, properties, required);
            continue;
        }
        if field["required"] == true {
            required.push(name.clone());
        }
        properties.insert(name.clone(), field_schema(name, field));
    }
}

fn field_schema(name: &str, field: &Value) -> Value {
    let (kind, options) = field["selector"]
        .as_object()
        .and_then(|s| s.iter().next())
        .map_or(("", &Value::Null), |(k, v)| (k.as_str(), v));
    let (mut schema, hint) = selector_schema(kind, options);
    let text = |key: &str| field[key].as_str().map(str::trim).filter(|t| !t.is_empty());
    let mut parts: Vec<String> = text("description")
        .or(text("name"))
        .unwrap_or(name)
        .lines()
        .map(str::to_owned)
        .collect();
    parts.extend(hint);
    if let Some(example) = field.get("example").filter(|e| !e.is_null()) {
        let example = example
            .as_str()
            .map_or_else(|| example.to_string(), str::to_owned);
        parts.push(format!("e.g. {example}"));
    }
    schema["description"] = json!(parts.join(". "));
    if let Some(default) = field.get("default").filter(|d| !d.is_null()) {
        schema["default"] = default.clone();
    }
    schema
}

/// The schema of one selector and a hint for the description; unknown
/// selectors take text, which Home Assistant converts where it can.
fn selector_schema(kind: &str, options: &Value) -> (Value, Option<String>) {
    let bounds = |mut schema: Value, min: &str, max: &str| {
        if options[min].is_number() {
            schema["minimum"] = options[min].clone();
        }
        if options[max].is_number() {
            schema["maximum"] = options[max].clone();
        }
        schema
    };
    let multiple = options["multiple"] == true;
    let list = |item: Value| many(item, multiple);
    let string = || json!({"type": "string"});
    match kind {
        "number" => {
            let whole = |key: &str| options[key].as_f64().is_none_or(|n| n.fract() == 0.0);
            let kind = if whole("step") && whole("min") && whole("max") {
                "integer"
            } else {
                "number"
            };
            let unit = options["unit_of_measurement"]
                .as_str()
                .map(|u| format!("unit {u}"));
            (bounds(json!({"type": kind}), "min", "max"), unit)
        }
        "boolean" => (json!({"type": "boolean"}), None),
        "select" => select(options, multiple),
        "color_temp" => {
            let unit = options["unit"].as_str().unwrap_or("mired");
            let schema = bounds(json!({"type": "integer"}), "min", "max");
            (schema, Some(format!("colour temperature in {unit}")))
        }
        "color_rgb" => (
            json!({"type": "array", "minItems": 3, "maxItems": 3,
                   "items": {"type": "integer", "minimum": 0, "maximum": 255}}),
            Some("[r, g, b]".into()),
        ),
        "object" => (json!({"type": "object"}), None),
        "time" => (string(), Some("HH:MM:SS".into())),
        "date" => (string(), Some("YYYY-MM-DD".into())),
        "datetime" => (string(), Some("YYYY-MM-DD HH:MM:SS".into())),
        "duration" => (string(), Some("HH:MM:SS".into())),
        "entity" => {
            let domain = options["filter"][0]["domain"]
                .as_str()
                .or(options["domain"].as_str())
                .unwrap_or("light");
            (
                list(string()),
                Some(format!("entity_id, e.g. {domain}.kitchen")),
            )
        }
        _ => (list(string()), None),
    }
}

/// An enum of the option values; labels that differ go to the description.
fn select(options: &Value, multiple: bool) -> (Value, Option<String>) {
    let pairs: Vec<(Value, Option<&str>)> = options["options"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|o| match o {
            Value::Object(o) => (
                o.get("value").cloned().unwrap_or_default(),
                o.get("label").and_then(Value::as_str),
            ),
            other => (other.clone(), None),
        })
        .collect();
    if pairs.is_empty() || options["custom_value"] == true {
        let hint = pairs.iter().map(|(v, _)| text(v)).collect::<Vec<_>>();
        let schema = json!({"type": "string"});
        return (
            many(schema, multiple),
            (!hint.is_empty()).then(|| format!("e.g. {}", hint.join(", "))),
        );
    }
    let values: Vec<&Value> = pairs.iter().map(|(v, _)| v).collect();
    let item = json!({"type": "string", "enum": values});
    let labels: Vec<String> = pairs
        .iter()
        .filter_map(|(v, l)| {
            l.filter(|l| *l != text(v))
                .map(|l| format!("{} = {l}", text(v)))
        })
        .collect();
    (
        many(item, multiple),
        (!labels.is_empty()).then(|| labels.join(", ")),
    )
}

/// A selector with `multiple` takes a list.
fn many(item: Value, multiple: bool) -> Value {
    if multiple {
        json!({"type": "array", "items": item})
    } else {
        item
    }
}

fn text(value: &Value) -> String {
    value
        .as_str()
        .map_or_else(|| value.to_string(), str::to_owned)
}

/// The service call that runs `tool`: a path under `/api/` and its body.
/// Started with `script.turn_on`, a script runs on while Home Assistant
/// answers at once; called by its own service, Home Assistant waits for it
/// and can hand back what the script returns.
pub fn request(tool: &HaScriptTool, args: &Value) -> anyhow::Result<(String, Value)> {
    let variables = match args {
        Value::Null => Map::new(),
        Value::Object(map) => map.clone(),
        _ => bail!("arguments must be an object"),
    };
    Ok(if tool.response {
        (
            format!("services/script/{}?return_response", tool.script),
            Value::Object(variables),
        )
    } else {
        (
            "services/script/turn_on".into(),
            json!({"entity_id": format!("script.{}", tool.script), "variables": variables}),
        )
    })
}

/// What the model gets back: that the script started, or what it returned.
pub fn result(tool: &HaScriptTool, answer: &Value) -> Value {
    if !tool.response {
        return json!({"ok": true, "started": format!("script.{}", tool.script)});
    }
    let response = answer.get("service_response").cloned().unwrap_or_default();
    let shown = response.to_string();
    let response = if shown.chars().count() > RESULT_MAX_CHARS {
        let head: String = shown.chars().take(RESULT_MAX_CHARS).collect();
        Value::String(format!("{head}…"))
    } else {
        response
    };
    json!({"ok": true, "response": response})
}

/// `existing` with the `picked` scripts added or brought up to date. HA owns
/// a script's parameters, so they are always replaced; the description is
/// replaced only while it is still the one last imported, so an edit made in
/// stationd survives. `taken` holds tool names used outside this plugin.
pub fn merge(
    existing: Option<&Plugin>,
    found: &[Found],
    picked: &[String],
    with_skill: bool,
    taken: &BTreeSet<String>,
) -> Plugin {
    let mut plugin = existing.cloned().unwrap_or_else(|| Plugin {
        title: Some(TITLE.into()),
        description: Some("Скрипты из Home Assistant как инструменты модели.".into()),
        ..Plugin::default()
    });
    let mut names = Vec::new();
    for f in found.iter().filter(|f| picked.contains(&f.id)) {
        let own = plugin
            .tools
            .iter()
            .find_map(|(name, t)| match &t.implementation {
                Implementation::HaScript(s) if s.script == f.id => Some(name.clone()),
                _ => None,
            });
        let name = match own {
            Some(name) => {
                if let Some(tool) = plugin.tools.get_mut(&name) {
                    refresh(tool, f);
                }
                name
            }
            None => {
                let name = free_name(&f.id, |n| taken.contains(n) || plugin.tools.contains_key(n));
                plugin.tools.insert(name.clone(), new_tool(f));
                name
            }
        };
        names.push(name);
    }
    for skill in plugin.skills.values_mut() {
        for (tool, pins) in &mut skill.pinned {
            if let Some(props) = plugin
                .tools
                .get(tool)
                .and_then(|t| t.parameters["properties"].as_object())
            {
                pins.retain(|p, _| props.contains_key(p));
            }
        }
        skill.pinned.retain(|_, pins| !pins.is_empty());
    }
    if with_skill {
        let skill = plugin.skills.entry(PLUGIN.into()).or_insert_with(|| Skill {
            title: Some(TITLE.into()),
            description: Some("Запускает выбранные скрипты Home Assistant.".into()),
            ha_domains: Some(vec!["script".into()]),
            ..Skill::switched(true)
        });
        for name in names {
            if !skill.tools.contains(&name) {
                skill.tools.push(name);
            }
        }
    }
    plugin
}

fn new_tool(f: &Found) -> Tool {
    Tool {
        description: f.description.clone(),
        parameters: f.parameters.clone(),
        implementation: Implementation::HaScript(HaScriptTool {
            script: f.id.clone(),
            response: false,
            imported_description: Some(f.description.clone()),
        }),
        uses: vec![HA.into()],
        filler: None,
    }
}

fn refresh(tool: &mut Tool, f: &Found) {
    tool.parameters = f.parameters.clone();
    if let Implementation::HaScript(s) = &mut tool.implementation {
        if s.imported_description.as_deref() == Some(tool.description.as_str()) {
            tool.description = f.description.clone();
        }
        s.imported_description = Some(f.description.clone());
    }
}

/// The script id as a tool name: single underscores, and `script_` in front
/// when the bare id is taken or would shadow a built-in tool.
fn free_name(id: &str, taken: impl Fn(&str) -> bool) -> String {
    let base = id
        .split('_')
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join("_");
    let base = if base.is_empty() {
        "script".to_owned()
    } else {
        base
    };
    std::iter::once(base.clone())
        .chain((1..).map(|n| match n {
            1 => format!("script_{base}"),
            n => format!("script_{base}_{n}"),
        }))
        .find(|n| !taken(n))
        .unwrap_or(base)
}

#[cfg(test)]
mod tests;
