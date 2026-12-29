//! The steps of a turn: a line each in the log, and a [`Turn`] for the panel.

use std::sync::Mutex;

use stationd_helpers::journal::log;
use stationd_helpers::lock;
use stationd_helpers::text::cut;
use stationd_providers::Usage;
use stationd_providers::fallback::Attempt;
use tokio::time::Instant;
use uuid::Uuid;

use crate::turns::{Answerer, Outcome, Step, StepStage, Tokens, Turn, Turns};

const STEP_CHARS: usize = 300;

/// Dropped before [`Trace::over`], it is a turn the user cut off.
pub(crate) struct Trace<'a> {
    /// None for what is no turn, such as a reminder.
    turns: Option<&'a Turns>,
    started: Instant,
    turn: Mutex<Turn>,
}

impl<'a> Trace<'a> {
    pub fn new(turns: Option<&'a Turns>, by: Answerer) -> Self {
        Self {
            turns,
            started: Instant::now(),
            turn: Mutex::new(Turn {
                id: Uuid::new_v4().to_string(),
                at: jiff::Timestamp::now().as_millisecond(),
                text: String::new(),
                answer: String::new(),
                ms: 0,
                outcome: Outcome::Cancelled,
                by,
                error: String::new(),
                steps: Vec::new(),
            }),
        }
    }

    pub fn id(&self) -> String {
        lock(&self.turn).id.clone()
    }

    /// A step that began at `since` and is over now.
    pub fn step(&self, stage: StepStage, title: &str, since: Instant, text: &str) {
        self.asked(stage, title, since, text, None, &[]);
    }

    /// [`Trace::step`] done by a route, after the routes in `failed`.
    pub fn asked(
        &self,
        stage: StepStage,
        title: &str,
        since: Instant,
        text: &str,
        usage: Option<Usage>,
        failed: &[Attempt],
    ) {
        let step = Step {
            stage,
            title: title.to_owned(),
            at_ms: millis(since - self.started),
            ms: millis(since.elapsed()),
            text: cut(text, STEP_CHARS),
            tokens: usage.map(|u| Tokens {
                input: u.prompt,
                out: u.completion,
                cached: u.cached.unwrap_or(0),
            }),
            failed: failed
                .iter()
                .map(|a| format!("{}: {}", a.route, a.error))
                .collect(),
        };
        let mut turn = lock(&self.turn);
        log(format_args!("{}: {}", turn.id, line(&step)));
        turn.steps.push(step);
    }

    pub fn note(&self, what: &str) {
        log(format_args!("{}: {what}", lock(&self.turn).id));
    }

    pub fn heard(&self, text: &str) {
        text.clone_into(&mut lock(&self.turn).text);
    }

    pub fn answered(&self, by: Answerer, answer: &str) {
        let mut turn = lock(&self.turn);
        turn.by = by;
        answer.clone_into(&mut turn.answer);
    }

    /// `error` says why a turn failed or was dropped.
    pub fn over(&self, outcome: Outcome, error: &str) {
        let mut turn = lock(&self.turn);
        turn.outcome = outcome;
        error.clone_into(&mut turn.error);
    }
}

impl Drop for Trace<'_> {
    fn drop(&mut self) {
        let Some(turns) = self.turns else { return };
        let mut turn = lock(&self.turn).clone();
        turn.ms = millis(self.started.elapsed());
        let why = Some(turn.error.as_str()).filter(|e| !e.is_empty());
        log(format_args!(
            "{}: {:?} in {} ms{}",
            turn.id,
            turn.outcome,
            turn.ms,
            why.map(|w| format!(": {w}")).unwrap_or_default()
        ));
        turns.push(turn);
    }
}

fn line(step: &Step) -> String {
    let tokens = step.tokens.map_or_else(String::new, |t| {
        format!(", {} + {} tokens, {} cached", t.input, t.out, t.cached)
    });
    let failed = match &step.failed[..] {
        [] => String::new(),
        failed => format!(" after [{}]", failed.join("; ")),
    };
    format!(
        "{:?} {} {} ms{tokens}{failed}: {}",
        step.stage, step.title, step.ms, step.text
    )
}

fn millis(span: std::time::Duration) -> u64 {
    u64::try_from(span.as_millis()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use stationd_helpers::testing::temp_dir;

    #[tokio::test]
    async fn a_turn_dropped_before_its_end_was_cut_off() {
        let dir = temp_dir("trace");
        let turns = Turns::open(dir.join("turns.jsonl"));
        let trace = Trace::new(Some(&turns), Answerer::Model);
        trace.heard("который час");
        trace.step(StepStage::Tool, "clock", Instant::now(), "12:00");
        drop(trace);
        let trace = Trace::new(Some(&turns), Answerer::Model);
        trace.answered(Answerer::Rule, "Полдень.");
        trace.over(Outcome::Ok, "");
        drop(trace);
        drop(Trace::new(None, Answerer::Clip));

        let (page, _) = turns.page(5, None);
        assert_eq!(page.len(), 2);
        assert_eq!((page[0].outcome, page[0].by), (Outcome::Ok, Answerer::Rule));
        assert_eq!(page[1].outcome, Outcome::Cancelled);
        assert_eq!(
            (page[1].text.as_str(), page[1].steps.len()),
            ("который час", 1)
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}
