//! An assistant without sound, for the tests of the panel.

use std::path::Path;
use std::sync::Arc;

use stationd_cloud::Cloud;
use stationd_core::Speaker;
use stationd_providers::Engines;
use stationd_skills::Skills;

use crate::{Assistant, Turn};

/// The config, the keys and the turns are in `dir`; the rest is what it is
/// given: `testing` of each crate makes one that answers from a script.
pub fn assistant(
    dir: &Path,
    engines: Engines,
    skills: Arc<Skills>,
    cloud: Cloud,
    speaker: Arc<dyn Speaker>,
) -> Arc<Assistant> {
    crate::contract::silent(dir, engines, skills, cloud, speaker)
}

/// As if this was said and answered.
pub fn said(a: &Assistant, turn: Turn) {
    a.turns_store().push(turn);
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use serde_json::json;
    use stationd_core::testing::Recorder;
    use stationd_helpers::testing::temp_dir;

    use super::*;
    use crate::{Answerer, Edit, Outcome};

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
        assert_eq!(a.home()["alice"]["state"], "ok");
        assert_eq!(a.home()["talks"][0]["by"], "alice");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
