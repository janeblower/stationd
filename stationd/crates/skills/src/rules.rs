//! Phrases answered without a model.

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// A rule as a manifest or the config writes it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuleSpec {
    /// Searched in the normalized words; `{n:number}` and `{t:duration}` are
    /// slots.
    #[serde(rename = "match")]
    pub pattern: String,
    /// Run with `args` instead of asking the model; without it the rule only
    /// picks the route.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub args: Map<String, Value>,
    /// The answer once the tool has run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub say: Option<String>,
    /// Only in the config: a rule of a manifest belongs to the route it is in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route: Option<String>,
}

/// A rule ready to match.
#[derive(Debug, Clone)]
pub struct Rule {
    pattern: Regex,
    hit: Hit,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Hit {
    pub route: Option<String>,
    pub tool: Option<String>,
    /// With the slots filled.
    pub args: Value,
    pub say: Option<String>,
}

impl Rule {
    /// `route` is the one a manifest has the rule in.
    pub fn compile(r: &RuleSpec, route: Option<&str>) -> Result<Self, String> {
        if r.pattern.contains(":number}") || r.pattern.contains(":duration}") {
            todo!("slots")
        }
        Ok(Self {
            pattern: Regex::new(&r.pattern).map_err(|e| e.to_string())?,
            hit: Hit {
                route: r.route.clone().or_else(|| route.map(str::to_owned)),
                tool: r.tool.clone(),
                args: Value::Object(r.args.clone()),
                say: r.say.clone(),
            },
        })
    }

    /// `normalized` is what `stationd_helpers::text::normalize` gives.
    pub fn hit(&self, normalized: &str) -> Option<Hit> {
        self.pattern.is_match(normalized).then(|| self.hit.clone())
    }

    /// The answer when it is always the same, to be voiced ahead of time.
    pub fn ready_say(&self) -> Option<&str> {
        self.hit.say.as_deref()
    }
}
