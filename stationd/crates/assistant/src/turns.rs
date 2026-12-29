//! What was said and how it was answered, for the panel.
#![allow(dead_code, unused_variables)]

use std::path::PathBuf;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use stationd_helpers::lock;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Turn {
    pub id: String,
    /// Unix milliseconds.
    pub at: i64,
    pub text: String,
    pub answer: String,
    pub ms: u64,
    pub outcome: Outcome,
    pub by: Answerer,
    pub error: String,
    pub steps: Vec<Step>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Outcome {
    Ok,
    Failed,
    /// Cut by the user.
    Cancelled,
    /// Nothing was said, or not to the speaker.
    Dropped,
}

/// Who gave the answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Answerer {
    Alice,
    Model,
    Rule,
    /// A recorded phrase, when nobody could.
    Clip,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Step {
    pub stage: StepStage,
    pub title: String,
    /// Since the turn began.
    pub at_ms: u64,
    pub ms: u64,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens: Option<Tokens>,
    /// Routes that failed before: `openrouter/x: 429`.
    #[serde(default)]
    pub failed: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StepStage {
    Wake,
    Hear,
    Route,
    Model,
    Tool,
    Voice,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tokens {
    #[serde(rename = "in")]
    pub input: u64,
    pub out: u64,
    pub cached: u64,
}

/// The last turns in memory, and a file of bounded size behind them.
pub struct Turns {
    path: PathBuf,
    recent: Mutex<Vec<Turn>>,
}

impl Turns {
    pub fn open(path: PathBuf) -> Self {
        Self {
            path,
            recent: Mutex::default(),
        }
    }

    pub fn push(&self, turn: Turn) {
        lock(&self.recent).push(turn);
    }

    /// Up to `n` turns, newest first, older than the turn `before`; and the id
    /// to go on from when there are more.
    pub fn page(&self, n: usize, before: Option<&str>) -> (Vec<Turn>, Option<String>) {
        let recent = lock(&self.recent);
        let end = before
            .and_then(|id| recent.iter().position(|t| t.id == id))
            .unwrap_or(recent.len());
        let start = end.saturating_sub(n);
        let page: Vec<Turn> = recent[start..end].iter().rev().cloned().collect();
        let older = page.last().filter(|_| start > 0).map(|t| t.id.clone());
        (page, older)
    }
}
