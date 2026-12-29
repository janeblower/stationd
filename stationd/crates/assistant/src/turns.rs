//! What was said and how it was answered, for the panel.

use std::collections::VecDeque;
use std::fs::OpenOptions;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use stationd_helpers::journal::Edge;
use stationd_helpers::{fs, lock};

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

/// The last turns, in memory and in a file, so that they outlive the daemon.
pub struct Turns {
    path: PathBuf,
    kept: Mutex<Kept>,
    written: Edge,
}

struct Kept {
    /// The oldest first.
    turns: VecDeque<Turn>,
    /// Bytes of the file.
    size: usize,
}

const IN_MEMORY: usize = 300;
const MAX_BYTES: usize = 1 << 20;

impl Turns {
    pub fn open(path: PathBuf) -> Self {
        let text = std::fs::read(&path).unwrap_or_default();
        let lines = text.rsplit(|b| *b == b'\n');
        let newest = lines.filter_map(|line| serde_json::from_slice(line).ok());
        let mut turns: Vec<Turn> = newest.take(IN_MEMORY).collect();
        turns.reverse();
        // A line cut by a crash would spoil the next one: the file is written anew.
        let whole = text.ends_with(b"\n");
        Self {
            path,
            kept: Mutex::new(Kept {
                turns: turns.into(),
                size: if whole { text.len() } else { MAX_BYTES },
            }),
            written: Edge::new("turns"),
        }
    }

    pub fn push(&self, turn: Turn) {
        let mut kept = lock(&self.kept);
        kept.turns.push_back(turn);
        if kept.turns.len() > IN_MEMORY {
            kept.turns.pop_front();
        }
        let result = kept.write(&self.path);
        if result.is_err() {
            // Half a line may be there: the next turn writes the file anew.
            kept.size = MAX_BYTES;
        }
        self.written.note(&result.map_err(|e| e.to_string()));
    }

    /// Up to `n` turns, newest first, older than the turn `before`; and the id
    /// to go on from when there are more. Nothing is older than a turn that is
    /// no longer kept.
    pub fn page(&self, n: usize, before: Option<&str>) -> (Vec<Turn>, Option<String>) {
        let turns = &lock(&self.kept).turns;
        let end = match before {
            Some(id) => turns.iter().position(|t| t.id == id).unwrap_or(0),
            None => turns.len(),
        };
        let start = end.saturating_sub(n);
        let page: Vec<Turn> = turns.range(start..end).rev().cloned().collect();
        let older = page.last().filter(|_| start > 0).map(|t| t.id.clone());
        (page, older)
    }
}

impl Kept {
    /// Adds the newest turn to the file, or writes the newer half of the limit
    /// anew when the file is not there or full.
    fn write(&mut self, path: &Path) -> io::Result<()> {
        let line = |turn: &Turn| serde_json::to_string(turn).map(|json| json + "\n");
        let Some(newest) = self.turns.back().map(line).transpose()? else {
            return Ok(());
        };
        if self.size + newest.len() <= MAX_BYTES
            && let Ok(mut file) = OpenOptions::new().append(true).open(path)
        {
            file.write_all(newest.as_bytes())?;
            self.size += newest.len();
            return Ok(());
        }
        let mut lines = Vec::new();
        let mut size = 0;
        for turn in self.turns.iter().rev() {
            let line = line(turn)?;
            if size > 0 && size + line.len() > MAX_BYTES / 2 {
                break;
            }
            size += line.len();
            lines.push(line);
        }
        lines.reverse();
        fs::write_atomic(path, lines.concat().as_bytes(), true)?;
        self.size = size;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use stationd_helpers::testing::temp_dir;

    fn turn(n: usize, text: &str) -> Turn {
        Turn {
            id: n.to_string(),
            at: 0,
            text: text.into(),
            answer: String::new(),
            ms: 0,
            outcome: Outcome::Ok,
            by: Answerer::Model,
            error: String::new(),
            steps: Vec::new(),
        }
    }

    fn ids(turns: &[Turn]) -> Vec<&str> {
        turns.iter().map(|t| t.id.as_str()).collect()
    }

    #[test]
    fn turns_outlive_the_daemon_and_are_read_by_pages() {
        let dir = temp_dir("turns");
        let path = dir.join("run/turns.jsonl");
        let turns = Turns::open(path.clone());
        assert_eq!(turns.page(5, None), (Vec::new(), None));
        for n in 0..IN_MEMORY + 5 {
            turns.push(turn(n, "привет"));
        }
        let mut file = OpenOptions::new().append(true).open(&path).unwrap();
        file.write_all(b"{\"id\": \"cut").unwrap();

        let turns = Turns::open(path);
        let (page, older) = turns.page(2, None);
        assert_eq!(ids(&page), ["304", "303"]);
        let (page, older) = turns.page(IN_MEMORY, older.as_deref());
        assert_eq!((page.len(), older), (IN_MEMORY - 2, None));
        assert_eq!(turns.page(5, Some("4")), (Vec::new(), None), "forgotten");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_file_is_bounded() {
        let dir = temp_dir("turns-file");
        let path = dir.join("turns.jsonl");
        let turns = Turns::open(path.clone());
        let text = "а".repeat(MAX_BYTES / 40);
        for n in 0..50 {
            turns.push(turn(n, &text));
            let size = std::fs::metadata(&path).unwrap().len();
            assert!(size <= MAX_BYTES as u64, "{size}");
        }
        assert_eq!(Turns::open(path).page(1, None).0[0].id, "49");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
