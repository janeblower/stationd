#![allow(dead_code, unused_variables)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use stationd_cloud::Cloud;
use stationd_core::{Category, Speaker};
use stationd_providers::{Engines, HaAccess, Secret};

use crate::Rule;

/// What the config says of the skills.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Values {
    /// By folder, then by the key of the field; only what differs from the
    /// manifest's defaults.
    pub integrations: BTreeMap<String, Map<String, Value>>,
    /// Switches by skill id.
    pub skills: BTreeMap<String, bool>,
}

/// The Home Assistant of the folder `home_assistant`, if it has an address and
/// a token.
pub fn ha_access(v: &Values, dir: &Path) -> Option<HaAccess> {
    let url = v.integrations.get("home_assistant")?.get("url")?.as_str()?;
    let token = dir.join("keys/integrations/home_assistant/token");
    let token = std::fs::read_to_string(token).ok()?;
    let (url, token) = (url.trim(), token.trim());
    (!url.is_empty() && !token.is_empty()).then(|| HaAccess {
        url: url.to_owned(),
        token: Secret::new(token),
    })
}

#[derive(Clone)]
pub struct Deps {
    /// Where `keys/` is.
    pub dir: PathBuf,
    /// The user's folders.
    pub skills_dir: PathBuf,
    pub engines: Engines,
    pub cloud: Cloud,
    pub speaker: Arc<dyn Speaker>,
    /// An IANA name.
    pub tz: String,
}

pub struct Skills {
    set: Arc<ToolSet>,
}

impl Skills {
    /// Never fails: a bad folder is left out with its errors in
    /// [`Skills::view`]. Must run inside a tokio runtime, as `reload`: timers
    /// start at once.
    pub fn load(v: Values, d: Deps) -> Arc<Self> {
        todo!()
    }

    pub fn reload(&self, v: Values, d: Deps) {
        #[cfg(any(test, feature = "testing"))]
        if self.set.fake {
            return;
        }
        todo!()
    }

    /// The tools now; a turn keeps the set it began with.
    pub fn set(&self) -> Arc<ToolSet> {
        self.set.clone()
    }

    /// Checks connections, definitions and changed files, for ever.
    pub async fn maintain(self: Arc<Self>) {
        todo!()
    }

    /// `GET /api/integrations`.
    pub fn view(&self) -> Value {
        #[cfg(any(test, feature = "testing"))]
        if self.set.fake {
            return serde_json::json!({"integrations": []});
        }
        todo!()
    }

    /// `POST /api/integrations/check`.
    pub async fn check(&self, a: CheckAsk) -> Result<Value, String> {
        todo!()
    }

    /// `POST /api/integrations/options`.
    pub async fn options(&self, a: OptionsAsk) -> Result<Vec<Choice>, String> {
        todo!()
    }

    pub fn files(&self, id: &str) -> Option<Files> {
        todo!()
    }

    /// Writes files of a folder, `None` removes one; the first write to a
    /// built-in copies it whole. Without `files` the user's folder goes. What is
    /// right is loaded at once, with the values of the last load.
    pub fn write(
        &self,
        id: &str,
        files: Option<BTreeMap<String, Option<String>>>,
    ) -> Result<(), Vec<FileError>> {
        todo!()
    }

    /// `POST /api/integrations/try`: runs a tool with nothing done on the
    /// speaker.
    pub async fn try_tool(&self, a: TryAsk) -> Value {
        todo!()
    }

    #[cfg(any(test, feature = "testing"))]
    pub(crate) fn fake(set: ToolSet) -> Arc<Self> {
        Arc::new(Self { set: Arc::new(set) })
    }
}

/// Values and secrets that are only being typed in, over the saved ones.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CheckAsk {
    pub id: String,
    pub values: Map<String, Value>,
    pub secrets: BTreeMap<String, Secret>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct OptionsAsk {
    pub id: String,
    pub field: String,
    pub query: String,
    pub values: Map<String, Value>,
    pub secrets: BTreeMap<String, Secret>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TryAsk {
    pub id: String,
    /// Not saved yet, over the folder's.
    pub files: BTreeMap<String, Option<String>>,
    pub tool: String,
    pub args: Map<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Choice {
    pub value: Value,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Files {
    pub source: Origin,
    pub files: BTreeMap<String, String>,
}

/// Where a folder comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Origin {
    Builtin,
    User,
    /// The user's, in place of a built-in one.
    Override,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FileError {
    pub file: String,
    pub line: Option<usize>,
    pub error: String,
}

/// A group of skills a phrase may be about.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Route {
    /// What a decision model is told of it.
    pub about: String,
    /// The skills whose tools the model is then offered.
    pub skills: Vec<String>,
    /// A tool run with the user's words as `query` before the model.
    pub call: Option<String>,
}

/// The tools of one moment.
#[derive(Default)]
pub struct ToolSet {
    routes: BTreeMap<String, Route>,
    rules: Vec<Rule>,
    #[cfg(any(test, feature = "testing"))]
    fake: bool,
    #[cfg(any(test, feature = "testing"))]
    tools: Vec<crate::testing::Fake>,
}

impl ToolSet {
    /// OpenAI function definitions of the tools on offer, of all skills or of
    /// `skills`. Ready at once: no script runs.
    pub fn definitions(&self, skills: Option<&[String]>) -> Vec<Value> {
        #[cfg(any(test, feature = "testing"))]
        if self.fake {
            let of = |f: &&crate::testing::Fake| skills.is_none_or(|s| s.contains(&f.skill));
            return self
                .tools
                .iter()
                .filter(of)
                .map(|f| f.definition())
                .collect();
        }
        todo!()
    }

    pub fn prompts(&self, skills: Option<&[String]>) -> Vec<String> {
        #[cfg(any(test, feature = "testing"))]
        if self.fake {
            return Vec::new();
        }
        todo!()
    }

    pub fn routes(&self) -> &BTreeMap<String, Route> {
        &self.routes
    }

    /// In the order they are tried.
    pub fn rules(&self) -> &[Rule] {
        &self.rules
    }

    pub fn offers(&self, tool: &str) -> bool {
        #[cfg(any(test, feature = "testing"))]
        if self.fake {
            return self.find(tool).is_some();
        }
        todo!()
    }

    /// What to say while the tool runs.
    pub fn filler(&self, tool: &str) -> Category {
        #[cfg(any(test, feature = "testing"))]
        if self.fake {
            return self.find(tool).map_or(Category::None, |f| f.filler);
        }
        todo!()
    }

    /// Whether a good result ends the turn.
    pub fn settles(&self, tool: &str) -> bool {
        #[cfg(any(test, feature = "testing"))]
        if self.fake {
            return self.find(tool).is_some_and(|f| f.settles);
        }
        todo!()
    }

    /// Runs a tool within its own time limit; the error is for the model.
    pub async fn run(self: &Arc<Self>, tool: &str, args: Value) -> Result<String, String> {
        #[cfg(any(test, feature = "testing"))]
        if self.fake {
            return match self.find(tool) {
                Some(fake) => fake.run(args),
                None => Err(format!("no tool {tool}")),
            };
        }
        todo!()
    }

    #[cfg(any(test, feature = "testing"))]
    fn find(&self, tool: &str) -> Option<&crate::testing::Fake> {
        self.tools.iter().find(|f| f.name == tool)
    }

    #[cfg(any(test, feature = "testing"))]
    pub(crate) fn of(
        tools: Vec<crate::testing::Fake>,
        routes: BTreeMap<String, Route>,
        rules: Vec<Rule>,
    ) -> Self {
        Self {
            routes,
            rules,
            fake: true,
            tools,
        }
    }
}
