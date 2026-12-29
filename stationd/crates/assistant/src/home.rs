//! What the panel's first page shows.
#![allow(dead_code, unused_variables)]

use serde::Serialize;
use serde_json::{Value, json};

use crate::Assistant;

const TALKS: usize = 5;

/// Something a person can fix.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Problem {
    /// Stays the same while the problem does: `key:openrouter`.
    pub id: String,
    pub level: Severity,
    pub text: String,
    pub fix: Option<Fix>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Bad,
    Warn,
}

/// A button: its title and the address in the page it opens.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Fix {
    pub title: String,
    pub go: String,
}

impl Problem {
    pub fn bad(id: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            level: Severity::Bad,
            text: text.into(),
            fix: None,
        }
    }
}

/// `GET /api/home` without `wifi`.
pub(crate) fn home(a: &Assistant) -> Value {
    let status = a.cloud().status().borrow().clone();
    let profile = a.profile();
    let (talks, _) = a.turns(TALKS, None);
    json!({
        "boot": "",
        "version": env!("CARGO_PKG_VERSION"),
        "device": {
            "model": profile.id,
            "title": profile.title,
            "name": profile.name,
            "verified": profile.verified,
        },
        "answers": {"title": "Алиса", "provider": "", "own": false},
        "alice": {"state": status.key(), "text": status.text()},
        "problems": a.problems(),
        "talks": talks,
    })
}

/// Every problem there is now, the worst first.
pub(crate) fn problems(a: &Assistant) -> Vec<Problem> {
    a.load_problems()
}
