//! `manifest.json`: what a folder brings and what it asks of its user.

use std::fmt;
use std::marker::PhantomData;

use serde::de::{Deserialize, Deserializer, MapAccess, Visitor};
use serde_json::{Map, Value, json};
use stationd_core::Category;

use crate::{Choice, RuleSpec};

/// A JSON object in the order it is written.
type Named<T> = Vec<(String, T)>;

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub title: String,
    #[serde(default)]
    pub description: String,
    /// Of the folders in the panel, and of their rules.
    #[serde(default = "default_order")]
    pub order: i64,
    /// The revision of the built-in folder this one was made of.
    #[serde(default)]
    pub copied_from: Option<String>,
    #[serde(default)]
    pub fields: Vec<Field>,
    #[serde(default, deserialize_with = "named")]
    pub connections: Named<ConnectionSpec>,
    #[serde(default, deserialize_with = "named")]
    pub tools: Named<ToolSpec>,
    #[serde(default, deserialize_with = "named")]
    pub skills: Named<SkillSpec>,
    #[serde(default, deserialize_with = "named")]
    pub routes: Named<RouteSpec>,
}

/// A setting of the folder: `integrations.<folder>.<key>` of the config, or a
/// file of `keys/` when it is a secret.
#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct Field {
    pub key: String,
    #[serde(rename = "type")]
    pub kind: FieldKind,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub help: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<Value>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub required: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<Choice>,
    /// A function of `lib.rhai` that finds the options.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub options_from: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum FieldKind {
    Text,
    Url,
    Secret,
    Number,
    Bool,
    Time,
    Choice,
    Multi,
    List,
    Map,
    Place,
    Model,
}

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectionSpec {
    #[serde(rename = "type", default)]
    pub kind: ConnectionKind,
    /// `{field}` here, in `hosts` and in `headers` is the value of the field.
    pub base_url: String,
    #[serde(default)]
    pub auth: Option<AuthSpec>,
    /// Allowed beside the host of `base_url`.
    #[serde(default)]
    pub hosts: Vec<String>,
    #[serde(default)]
    pub headers: std::collections::BTreeMap<String, String>,
    #[serde(default)]
    pub health: Option<HealthSpec>,
    #[serde(default)]
    pub allow_private: bool,
    #[serde(default = "default_connection_timeout")]
    pub timeout_s: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionKind {
    #[default]
    Http,
    HomeAssistant,
    Mcp,
}

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuthSpec {
    /// The key of a secret field.
    pub secret: String,
    #[serde(default = "default_header")]
    pub header: String,
    #[serde(default)]
    pub scheme: Option<String>,
}

/// What tells that the connection works; without it, any answer does.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HealthSpec {
    pub path: String,
    /// Any 2xx without it.
    #[serde(default)]
    pub status: Option<u16>,
}

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolSpec {
    pub description: String,
    pub parameters: Value,
    /// Connections and capabilities it is of no use without.
    #[serde(default)]
    pub uses: Vec<String>,
    /// Those it may reach but copes without.
    #[serde(default)]
    pub may_use: Vec<String>,
    #[serde(default = "default_tool_timeout")]
    pub timeout_s: u64,
    #[serde(default)]
    pub filler: Option<Category>,
    /// A good result ends the turn.
    #[serde(default)]
    pub settles: bool,
}

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SkillSpec {
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub examples: Vec<String>,
    /// Also of other folders, and `<mcp connection>__<tool>` or `…__*`.
    pub tools: Vec<String>,
    /// Home Assistant domains its tools may act on.
    #[serde(default)]
    pub ha_domains: Vec<String>,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    #[serde(default)]
    pub timer: Option<TimerSpec>,
}

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TimerSpec {
    pub every_s: u64,
    /// A file of the folder.
    pub script: String,
}

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RouteSpec {
    pub about: String,
    /// All skills of the folder without it.
    #[serde(default)]
    pub skills: Option<Vec<String>>,
    #[serde(default)]
    pub call: Option<String>,
    #[serde(default)]
    pub rules: Vec<RuleSpec>,
}

fn default_order() -> i64 {
    100
}

fn default_connection_timeout() -> u64 {
    10
}

fn default_tool_timeout() -> u64 {
    8
}

fn default_header() -> String {
    "Authorization".into()
}

fn default_enabled() -> bool {
    true
}

fn named<'de, T: Deserialize<'de>, D: Deserializer<'de>>(from: D) -> Result<Named<T>, D::Error> {
    struct InOrder<T>(PhantomData<T>);

    impl<'de, T: Deserialize<'de>> Visitor<'de> for InOrder<T> {
        type Value = Named<T>;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("an object")
        }

        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut out: Named<T> = Vec::new();
            while let Some((name, value)) = map.next_entry::<String, T>()? {
                if out.iter().any(|(taken, _)| *taken == name) {
                    return Err(serde::de::Error::custom(format!("{name} is written twice")));
                }
                out.push((name, value));
            }
            Ok(out)
        }
    }

    from.deserialize_map(InOrder(PhantomData))
}

impl Field {
    /// Why `value` does not suit the field.
    pub fn refuse(&self, value: &Value) -> Option<&'static str> {
        let text = |v: &Value| v.is_string();
        let known = |v: &Value| {
            self.options.is_empty() || self.options.iter().any(|option| option.value == *v)
        };
        let (fits, wants) = match self.kind {
            FieldKind::Text => (text(value), "нужна строка"),
            FieldKind::Secret => (false, "секрет не хранится в настройках"),
            FieldKind::Url => (
                value.as_str().is_some_and(is_web_url),
                "нужен адрес, http:// или https://",
            ),
            FieldKind::Number => {
                let within = |n: f64| {
                    self.min.is_none_or(|min| n >= min) && self.max.is_none_or(|max| n <= max)
                };
                (value.as_f64().is_some_and(within), "число не подходит")
            }
            FieldKind::Bool => (value.is_boolean(), "нужно true или false"),
            FieldKind::Time => (value.as_str().is_some_and(is_time), "нужно время ЧЧ:ММ"),
            FieldKind::Choice => (known(value), "такого варианта нет"),
            FieldKind::Multi => (
                value.as_array().is_some_and(|a| a.iter().all(known)),
                "нужен список из предложенного",
            ),
            FieldKind::List => (
                value.as_array().is_some_and(|a| a.iter().all(text)),
                "нужен список строк",
            ),
            FieldKind::Map => (
                value.as_object().is_some_and(|m| m.values().all(text)),
                "нужны пары «название — строка»",
            ),
            FieldKind::Place => (
                value["name"].is_string()
                    && value["latitude"].is_number()
                    && value["longitude"].is_number(),
                "нужны name, latitude, longitude",
            ),
            FieldKind::Model => (
                value["provider"].is_string() && value["model"].is_string(),
                "нужны provider и model",
            ),
        };
        (!fits).then_some(wants)
    }

    /// The value of a field nobody has filled in.
    pub fn unset(&self) -> Value {
        match (&self.default, self.kind) {
            (Some(default), _) => default.clone(),
            (None, FieldKind::Multi | FieldKind::List) => json!([]),
            (None, FieldKind::Map) => Value::Object(Map::new()),
            (None, _) => Value::Null,
        }
    }
}

fn is_web_url(text: &str) -> bool {
    reqwest::Url::parse(text)
        .is_ok_and(|url| matches!(url.scheme(), "http" | "https") && url.has_host())
}

fn is_time(text: &str) -> bool {
    text.len() == 5 && text.parse::<jiff::civil::Time>().is_ok()
}
