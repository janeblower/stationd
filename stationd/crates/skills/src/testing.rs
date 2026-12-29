//! Tools that only answer, for the tests of the crates above.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use stationd_core::Category;
use stationd_helpers::lock;

use crate::{Route, Rule, Skills, ToolSet};

/// A tool of the skill `skill` that always gives `answer`.
#[derive(Debug, Clone)]
pub struct Fake {
    pub name: String,
    pub skill: String,
    pub filler: Category,
    pub settles: bool,
    pub answer: Result<String, String>,
    /// The arguments of every run.
    pub runs: Arc<Mutex<Vec<Value>>>,
}

impl Fake {
    pub fn new(name: &str, answer: Result<&str, &str>) -> Self {
        Self {
            name: name.into(),
            skill: name.into(),
            filler: Category::None,
            settles: false,
            answer: answer.map(str::to_owned).map_err(str::to_owned),
            runs: Arc::default(),
        }
    }

    pub(crate) fn definition(&self) -> Value {
        json!({
            "type": "function",
            "function": {
                "name": self.name,
                "description": self.name,
                "parameters": {"type": "object", "properties": {}},
            },
        })
    }

    pub(crate) fn run(&self, args: Value) -> Result<String, String> {
        lock(&self.runs).push(args);
        self.answer.clone()
    }
}

/// Skills with these tools and nothing else; a reload changes nothing.
pub fn skills(tools: Vec<Fake>, routes: BTreeMap<String, Route>, rules: Vec<Rule>) -> Arc<Skills> {
    Skills::with(ToolSet::of(tools, routes, rules))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::RuleSpec;

    #[tokio::test]
    async fn fake_tools_answer_and_keep_their_arguments() {
        let light = Fake::new("light", Ok("ok"));
        let runs = light.runs.clone();
        let spec: RuleSpec = serde_json::from_value(json!({
            "match": "^свет$", "tool": "light", "args": {"on": true}, "say": "Готово."
        }))
        .unwrap();
        let rule = Rule::compile(&spec, Some("home")).unwrap();
        let skills = skills(vec![light], BTreeMap::new(), vec![rule]);
        let set = skills.set();
        let hit = set.rules()[0].hit("свет").unwrap();
        assert_eq!(hit.route.as_deref(), Some("home"));
        assert!(set.rules()[0].hit("свет включи").is_none());
        assert_eq!(set.run("light", hit.args).await.as_deref(), Ok("ok"));
        assert_eq!(*lock(&runs), [json!({"on": true})]);
        assert_eq!(set.definitions(Some(&["other".into()])).len(), 0);
        assert!(set.run("dark", json!({})).await.is_err());
    }
}
