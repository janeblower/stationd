//! An assistant without sound, for the tests of the panel.

use std::path::Path;
use std::sync::Arc;

use stationd_cloud::Cloud;
use stationd_core::Speaker;
use stationd_providers::Engines;
use stationd_skills::Skills;
use tokio::sync::mpsc;

use crate::brain::Ctx;
use crate::think::think;
use crate::tone::Style;
use crate::trace::Trace;
use crate::{Answerer, Assistant, Outcome, Turn};

/// The config, the keys and the turns are in `dir`; the rest is what it is
/// given: `testing` of each crate makes one that answers from a script.
pub fn assistant(
    dir: &Path,
    engines: Engines,
    skills: Arc<Skills>,
    cloud: Cloud,
    speaker: Arc<dyn Speaker>,
) -> Arc<Assistant> {
    Assistant::silent(dir, engines, skills, cloud, speaker)
}

/// As if this was said and answered.
pub fn said(a: &Assistant, turn: Turn) {
    a.brain().turns.push(turn);
}

/// Answers `phrase` as if it was heard, without a sound; gives the turn with
/// its steps.
pub async fn ask(a: &Assistant, phrase: &str) -> Turn {
    let b = a.brain();
    let live = b.live();
    let trace = Trace::new(Some(&b.turns), Answerer::Model);
    trace.heard(phrase);
    let c = Ctx {
        b,
        live: &live,
        trace: &trace,
    };
    b.manner.begin();
    let (to, _sentences) = mpsc::unbounded_channel();
    match think(c, phrase, &Style::default(), to).await {
        Ok(thought) => {
            trace.answered(thought.by, &thought.text);
            trace.over(Outcome::Ok, "");
        }
        Err(err) => trace.over(Outcome::Failed, &err.to_string()),
    }
    drop(trace);
    let (mut turns, _) = a.turns(1, None);
    turns.remove(0)
}

/// Scripts to fill in, then a brain or an assistant of them.
#[cfg(test)]
pub(crate) struct Fakes {
    pub dir: std::path::PathBuf,
    pub engines: stationd_providers::testing::Script,
    pub cloud: stationd_cloud::testing::Script,
    pub tools: Vec<stationd_skills::testing::Fake>,
    pub routes: std::collections::BTreeMap<String, stationd_skills::Route>,
    rules: Vec<stationd_skills::Rule>,
    engines_sent: stationd_providers::testing::Sent,
    cloud_sent: stationd_cloud::testing::Sent,
}

#[cfg(test)]
impl Fakes {
    pub fn new(name: &str, config: serde_json::Value) -> Self {
        let fakes = Self {
            dir: stationd_helpers::testing::temp_dir(name),
            engines: Default::default(),
            cloud: Default::default(),
            tools: Vec::new(),
            routes: Default::default(),
            rules: Vec::new(),
            engines_sent: Default::default(),
            cloud_sent: Default::default(),
        };
        fakes.configure(config);
        fakes
    }

    /// The provider `p` is always there.
    pub fn configure(&self, mut config: serde_json::Value) {
        let p = serde_json::json!({"preset": "openai-compatible", "url": "http://127.0.0.1:9/v1"});
        config["providers"]["p"] = p;
        std::fs::write(self.dir.join("config.json"), config.to_string()).unwrap();
    }

    /// A rule of a manifest.
    pub fn rule(&mut self, spec: serde_json::Value) {
        let spec = serde_json::from_value(spec).unwrap();
        self.rules
            .push(stationd_skills::Rule::compile(&spec, None).unwrap());
    }

    /// Takes the scripts; what is asked by it is noted here.
    pub async fn assistant(&mut self) -> Arc<Assistant> {
        use std::mem::take;
        let (engines, sent) = stationd_providers::testing::engines(take(&mut self.engines));
        self.engines_sent = sent;
        let (cloud, sent) = stationd_cloud::testing::server(take(&mut self.cloud)).await;
        self.cloud_sent = sent;
        let (tools, routes) = (take(&mut self.tools), take(&mut self.routes));
        let skills = stationd_skills::testing::skills(tools, routes, take(&mut self.rules));
        let speaker = stationd_core::testing::Recorder::new();
        assistant(&self.dir, engines, skills, cloud, speaker)
    }

    pub async fn brain(&mut self) -> Arc<crate::brain::Brain> {
        self.assistant().await.brain().clone()
    }

    pub fn engines_sent(&self) -> Vec<stationd_providers::testing::Asked> {
        stationd_helpers::lock(&self.engines_sent).clone()
    }

    pub fn cloud_sent(&self) -> Vec<stationd_cloud::testing::Asked> {
        stationd_helpers::lock(&self.cloud_sent).clone()
    }
}

#[cfg(test)]
impl Drop for Fakes {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[cfg(test)]
pub(crate) fn config(value: serde_json::Value) -> crate::Config {
    serde_json::from_value(value).unwrap()
}

/// A station whose sounds are only noted, and what it orders.
#[cfg(test)]
pub(crate) fn station(
    dir: &Path,
) -> (
    crate::station::Station,
    Arc<std::sync::Mutex<Vec<stationd_player::Played>>>,
    mpsc::UnboundedReceiver<crate::station::Order>,
) {
    let (orders, ordered) = mpsc::unbounded_channel();
    let (mut station, _) = crate::station::Station::new(
        dir,
        stationd_core::testing::profile("cucumber"),
        stationd_helpers::gate::Gate::new(),
        jiff::tz::TimeZone::UTC,
        None,
        orders,
    );
    let (output, played) = stationd_player::recorder();
    station.output = output;
    (station, played, ordered)
}

/// A phrase that is over.
#[cfg(test)]
pub(crate) fn whole(pcm: &[i16]) -> crate::hear::Whole {
    use futures_util::FutureExt;
    let phrase = Arc::new(phrase(pcm, stationd_core::End::Silence));
    std::future::ready(Ok(phrase)).boxed().shared()
}

#[cfg(test)]
pub(crate) fn phrase(pcm: &[i16], end: stationd_core::End) -> stationd_core::Phrase {
    let span = std::time::Duration::from_secs(1);
    stationd_core::Phrase {
        pcm: pcm.to_vec(),
        end,
        listened: span,
        speech: span,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use serde_json::json;
    use stationd_core::testing::Recorder;
    use stationd_helpers::testing::temp_dir;

    use super::*;
    use crate::Edit;

    fn turn(id: &str) -> Turn {
        Turn {
            id: id.into(),
            at: 0,
            text: "привет".into(),
            answer: "Привет!".into(),
            ms: 5,
            outcome: Outcome::Ok,
            by: Answerer::Alice,
            error: String::new(),
            steps: Vec::new(),
        }
    }

    #[tokio::test]
    async fn the_panel_can_be_tried_against_an_assistant_of_fakes() {
        let dir = temp_dir("assistant");
        let (engines, _) = stationd_providers::testing::engines(Default::default());
        let (cloud, _) = stationd_cloud::testing::server(Default::default()).await;
        let skills = stationd_skills::testing::skills(Vec::new(), BTreeMap::new(), Vec::new());
        let a = assistant(&dir, engines, skills, cloud, Recorder::new());
        for id in ["a", "b", "c"] {
            said(&a, turn(id));
        }
        let (page, older) = a.turns(2, None);
        assert_eq!(page[0].id, "c");
        let (page, older) = a.turns(2, older.as_deref());
        assert_eq!((page.len(), page[0].id.as_str(), older), (1, "a", None));

        let mut changed = a.changed();
        let edit = Edit {
            patch: json!({"alice": {"enabled": false}}),
            ..Edit::default()
        };
        let revision = a.apply(edit).unwrap();
        assert!(!a.config().alice.enabled);
        assert_eq!(*changed.borrow_and_update(), revision);
        assert_eq!(a.revision(), revision);
        assert_eq!(a.home()["alice"]["state"], "off");
        assert_eq!(a.home()["talks"][0]["by"], "alice");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
