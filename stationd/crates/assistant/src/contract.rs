#![allow(dead_code, unused_variables)]

use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};

use serde_json::Value;
use stationd_cloud::Cloud;
use stationd_core::{Mic, Pcm, Profile, ProviderError, Speaker};
use stationd_helpers::gate::Gate;
use stationd_helpers::lock;
use stationd_providers::{Engines, HearingRoute, VoiceRoute};
use stationd_skills::Skills;
use tokio::sync::{mpsc, watch};

use crate::config::{self, Config, Edit, EditError};
use crate::home::{self, Problem};
use crate::turns::{Turn, Turns};

pub struct Parts {
    /// Where the config, the keys and the skills are.
    pub dir: PathBuf,
    pub profile: &'static Profile,
    pub mic: Mic,
    pub gate: Gate,
}

/// Everything from the microphone's stream to the sound of an answer.
pub struct Assistant {
    dir: PathBuf,
    profile: &'static Profile,
    config: RwLock<Arc<Config>>,
    load_problems: Mutex<Vec<Problem>>,
    turns: Turns,
    changed: watch::Sender<String>,
    engines: Engines,
    skills: Arc<Skills>,
    cloud: Cloud,
    speaker: Arc<dyn Speaker>,
}

/// Never fails: what does not work is in [`Assistant::problems`]. Must run
/// inside a tokio runtime.
pub fn start(p: Parts) -> Arc<Assistant> {
    todo!()
}

impl Assistant {
    pub fn config(&self) -> Arc<Config> {
        let config = self.config.read();
        config.unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Of the file on the disk now.
    pub fn revision(&self) -> String {
        config::revision(&self.dir)
    }

    /// The revision after every [`Assistant::apply`].
    pub fn changed(&self) -> watch::Receiver<String> {
        self.changed.subscribe()
    }

    /// The ids of the secrets that are saved.
    pub fn secrets(&self) -> Vec<String> {
        config::secrets(&self.dir)
    }

    /// Saves the change and works by it from the next phrase on; gives the new
    /// revision. Blocks for the time of a few small writes.
    pub fn apply(&self, e: Edit) -> Result<String, EditError> {
        let (config, revision) = config::apply(&self.dir, &e)?;
        let mut current = self.config.write().unwrap_or_else(|e| e.into_inner());
        *current = Arc::new(config);
        drop(current);
        self.changed.send_replace(revision.clone());
        Ok(revision)
    }

    pub fn problems(&self) -> Vec<Problem> {
        home::problems(self)
    }

    /// `GET /api/home` without `wifi`.
    pub fn home(&self) -> Value {
        home::home(self)
    }

    /// Newest first, and the id to go on from when there are older ones.
    pub fn turns(&self, n: usize, before: Option<&str>) -> (Vec<Turn>, Option<String>) {
        self.turns.page(n, before)
    }

    pub fn engines(&self) -> Engines {
        self.engines.clone()
    }

    pub fn skills(&self) -> &Arc<Skills> {
        &self.skills
    }

    pub fn cloud(&self) -> &Cloud {
        &self.cloud
    }

    pub fn speaker(&self) -> Arc<dyn Speaker> {
        self.speaker.clone()
    }

    /// `text` in the voice of `r`, Alice's too, for the panel to play.
    pub async fn preview(&self, r: &VoiceRoute, text: &str) -> Result<Pcm, ProviderError> {
        todo!()
    }

    /// What `r` hears in the built-in recording, and in how many milliseconds.
    pub async fn check_hearing(&self, r: &HearingRoute) -> Result<(String, u64), ProviderError> {
        todo!()
    }

    /// The action button held for the setup network. For `main`, once: a second
    /// receiver gets nothing.
    pub fn setup_held(&self) -> mpsc::UnboundedReceiver<()> {
        todo!()
    }

    /// Lights, the clock and a phrase about the setup network while it has a
    /// password.
    pub fn show_setup(&self, password: Option<String>) {
        todo!()
    }

    pub(crate) fn profile(&self) -> &'static Profile {
        self.profile
    }

    pub(crate) fn turns_store(&self) -> &Turns {
        &self.turns
    }

    /// What reading the config said.
    pub(crate) fn load_problems(&self) -> Vec<Problem> {
        lock(&self.load_problems).clone()
    }
}

/// What the recording of [`Assistant::check_hearing`] says.
pub const CHECK_PHRASE: &str = "Привет, это проверка связи.";

/// An assistant without sound, for the tests of the panel: the config is in
/// `dir`, the rest is what it is given.
#[cfg(any(test, feature = "testing"))]
pub(crate) fn silent(
    dir: &std::path::Path,
    engines: Engines,
    skills: Arc<Skills>,
    cloud: Cloud,
    speaker: Arc<dyn Speaker>,
) -> Arc<Assistant> {
    let (config, problems) = Config::load(dir);
    Arc::new(Assistant {
        dir: dir.to_owned(),
        profile: stationd_core::testing::profile("cucumber"),
        config: RwLock::new(Arc::new(config)),
        load_problems: Mutex::new(problems),
        turns: Turns::open(dir.join("turns.jsonl")),
        changed: watch::channel(config::revision(dir)).0,
        engines,
        skills,
        cloud,
        speaker,
    })
}
