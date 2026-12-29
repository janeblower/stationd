//! The folders at work: loaded as a user's would be, with the services they
//! speak to played by a mock.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use serde_json::{Map, Value, json};
use stationd_core::testing::Recorder;
use stationd_core::{By, Command, Done, Now, PlayerEvent, Speaker, State};
use stationd_helpers::fs::write_atomic;
use stationd_helpers::testing::temp_dir;
use tokio::sync::{broadcast, watch};

use crate::folder::{MANIFEST, Texts, builtin_files};
use crate::set::Deps;
use crate::values::secret_file;
use crate::{Skills, Values};

mod folders;
mod home;
mod phrases;
mod sandbox;
mod tools;

/// A recorder whose player holds what it is told to play.
pub struct Room(pub Arc<Recorder>);

impl Speaker for Room {
    fn run(&self, command: Command, by: By) -> Result<Done, String> {
        let done = self.0.run(command.clone(), by)?;
        match command {
            Command::Play(stream) => self.now(&stream.id, true, stream.offset_ms),
            Command::StopPlayer => self.0.set(|s| s.now = None),
            Command::Pause => self.0.set(|s| {
                s.now = s.now.take().map(|n| Now {
                    playing: false,
                    ..n
                });
            }),
            Command::Volume(level) => self.0.set(|s| s.volume = level),
            _ => {}
        }
        Ok(done)
    }

    fn state(&self) -> State {
        self.0.state()
    }

    fn events(&self) -> broadcast::Receiver<PlayerEvent> {
        self.0.events()
    }

    fn changed(&self) -> watch::Receiver<u64> {
        self.0.changed()
    }
}

impl Room {
    pub fn now(&self, id: &str, playing: bool, position_ms: u64) {
        let now = Now {
            id: id.into(),
            title: "t".into(),
            subtitle: String::new(),
            by: By::Skill,
            playing,
            position_ms,
            duration_ms: None,
            seekable: false,
        };
        self.0.set(|s| s.now = Some(now));
    }
}

/// Skills in a directory of their own.
pub struct Bench {
    pub dir: PathBuf,
    pub skills: Arc<Skills>,
    pub room: Arc<Room>,
    pub deps: Deps,
    pub values: Values,
}

impl Drop for Bench {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// What a bench starts with.
#[derive(Default)]
pub struct Setup {
    /// User's folders.
    pub folders: Vec<(&'static str, Texts)>,
    /// `<folder>` to its values.
    pub integrations: Value,
    /// `<folder>/<key>` to the secret.
    pub secrets: Vec<(&'static str, &'static str)>,
    pub skills: Vec<(&'static str, bool)>,
    pub engines: stationd_providers::testing::Script,
    pub alice: stationd_cloud::testing::Script,
}

impl Bench {
    pub async fn new(setup: Setup) -> Self {
        let dir = temp_dir("skills");
        for (id, texts) in &setup.folders {
            for (name, text) in texts {
                let file = dir.join("skills").join(id).join(name);
                write_atomic(&file, text.as_bytes(), false).unwrap();
            }
        }
        for (at, secret) in &setup.secrets {
            let (folder, key) = at.split_once('/').unwrap();
            write_atomic(&secret_file(&dir, folder, key), secret.as_bytes(), true).unwrap();
        }
        let room = Arc::new(Room(Recorder::new()));
        let deps = Deps {
            dir: dir.clone(),
            skills_dir: dir.join("skills"),
            engines: stationd_providers::testing::engines(setup.engines).0,
            cloud: stationd_cloud::testing::server(setup.alice).await.0,
            speaker: room.clone(),
            tz: "Europe/Moscow".into(),
        };
        let values = Values {
            integrations: serde_json::from_value(match setup.integrations {
                Value::Null => json!({}),
                given => given,
            })
            .unwrap(),
            skills: setup
                .skills
                .iter()
                .map(|(id, on)| ((*id).to_owned(), *on))
                .collect(),
        };
        let skills = Skills::load(values.clone(), deps.clone());
        Self {
            dir,
            skills,
            room,
            deps,
            values,
        }
    }

    /// With the user's folders as they come and nothing set.
    pub async fn plain() -> Self {
        Self::new(Setup::default()).await
    }

    /// The JSON a tool gives; the error as the model reads it.
    pub async fn run(&self, tool: &str, args: Value) -> Result<Value, String> {
        let text = self.skills.set().run(tool, args).await?;
        Ok(serde_json::from_str(&text).unwrap_or(Value::String(text)))
    }

    /// As the 60 s check does.
    pub async fn refresh(&self) {
        self.skills.set().refresh(None).await;
    }

    pub fn definition(&self, tool: &str) -> Option<Value> {
        let all = self.skills.set().definitions(None);
        all.into_iter()
            .map(|mut d| d["function"].take())
            .find(|d| d["name"] == tool)
    }

    pub fn names(&self) -> Vec<String> {
        let all = self.skills.set().definitions(None);
        let name = |d: &Value| d["function"]["name"].as_str().unwrap().to_owned();
        all.iter().map(name).collect()
    }

    pub fn view(&self, id: &str) -> Value {
        let view = self.skills.view();
        let all = view["integrations"].as_array().unwrap();
        all.iter().find(|i| i["id"] == id).cloned().unwrap()
    }

    /// The commands since the last call.
    pub fn sent(&self) -> Vec<Command> {
        self.room.0.sent().into_iter().map(|(c, _)| c).collect()
    }
}

/// A built-in folder as a user's copy, with `from` written as `to` everywhere:
/// its connections then lead to a mock.
pub fn copy(id: &str, changes: &[(&str, &str)]) -> Texts {
    let mut texts = builtin_files(id).unwrap();
    for text in texts.values_mut() {
        for (from, to) in changes {
            *text = text.replace(from, to);
        }
    }
    let manifest = texts.get_mut(MANIFEST).unwrap();
    let mut value: Value = serde_json::from_str(manifest).unwrap();
    for connection in value["connections"].as_object_mut().into_iter().flatten() {
        connection.1["allow_private"] = json!(true);
    }
    *manifest = value.to_string();
    texts
}

/// A folder of one skill and one tool, both named `id`, running `script`.
pub fn folder(id: &str, script: &str, uses: &[&str]) -> Texts {
    folder_with(id, script, json!({ "uses": uses }), json!({}))
}

/// The same with more in the tool and at the root of the manifest.
pub fn folder_with(id: &str, script: &str, tool: Value, root: Value) -> Texts {
    let mut spec = json!({"description": "Does it.",
        "parameters": {"type": "object", "properties": {}}});
    let mut manifest = json!({"title": id,
        "skills": {id: {"title": id, "tools": [id]}}});
    let over = |target: &mut Value, more: Value| {
        let more: Map<String, Value> = serde_json::from_value(more).unwrap();
        target.as_object_mut().unwrap().extend(more);
    };
    over(&mut spec, tool);
    manifest["tools"] = json!({ id: spec });
    over(&mut manifest, root);
    BTreeMap::from([
        (MANIFEST.to_owned(), manifest.to_string()),
        (format!("{id}.rhai"), script.to_owned()),
    ])
}
