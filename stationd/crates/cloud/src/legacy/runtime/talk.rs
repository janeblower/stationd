//! A turn that does not go along the pipeline, journalled the way
//! the assistant does its own, for the panel's conversations.

use std::time::Instant;

use super::execute::Outcome;
use stationd_helpers::journal::log;

/// As the assistant names the route of a turn Alice answers.
const ALICE_ROUTE: &str = "@alice";

/// Logged as cancelled if dropped before [`Self::done`].
pub(super) struct Talk {
    id: String,
    started: Instant,
    /// The phrase as last recognized, until it is logged.
    phrase: Option<String>,
    heard: Instant,
    answered: Instant,
    routed: bool,
    over: bool,
}

impl Talk {
    pub(super) fn new(request_id: &str) -> Self {
        let now = Instant::now();
        Self {
            id: request_id.to_owned(),
            started: now,
            phrase: None,
            heard: now,
            answered: now,
            routed: false,
            over: false,
        }
    }

    /// Takes the phrase as recognized so far; only the last is logged.
    pub(super) fn hears(&mut self, text: String) {
        if !self.routed {
            self.phrase = Some(text);
            self.heard = Instant::now();
        }
    }

    pub(super) fn typed(&mut self, text: &str) {
        self.log(format_args!("typed: {text}"));
        self.route();
    }

    /// The answer began to come: the phrase is complete.
    pub(super) fn answers(&mut self) {
        self.answered = Instant::now();
        self.log_phrase();
    }

    fn log_phrase(&mut self) {
        if let Some(text) = self.phrase.take() {
            let ms = (self.heard - self.started).as_millis();
            self.log(format_args!("stt {ms} ms via stt alice: {text}"));
            self.route();
        }
    }

    fn route(&mut self) {
        self.routed = true;
        self.log(format_args!("route {ALICE_ROUTE} by yandex in 0 ms"));
    }

    pub(super) fn answered(&mut self, text: &str) {
        self.log_phrase();
        let ms = (self.answered - self.heard).as_millis();
        self.log(format_args!("llm {ms} ms via llm alice: {text}"));
    }

    pub(super) fn acted(&self, outcomes: &[Outcome]) {
        for (name, done) in outcomes {
            let result = match done {
                Ok(()) => serde_json::json!({ "ok": true }),
                Err(err) => serde_json::json!({ "error": format!("{err:#}") }),
            };
            self.log(format_args!("tool {name} 0 ms (yandex): {result}"));
        }
    }

    pub(super) fn dropped(&mut self) {
        let text = self.phrase.take().unwrap_or_default();
        self.log(format_args!(
            "dropped silently (the cloud did not hear the wake word): {text}"
        ));
        self.over = true;
    }

    /// `stage` is `stt` or `llm`.
    pub(super) fn failed(&mut self, stage: &str, why: &str) {
        self.log_phrase();
        self.log(format_args!("{stage} failed: {why}"));
        self.done();
    }

    pub(super) fn done(&mut self) {
        let ms = self.started.elapsed().as_millis();
        self.log(format_args!("done in {ms} ms"));
        self.over = true;
    }

    fn log(&self, what: std::fmt::Arguments<'_>) {
        log(format_args!("{}: {what}", self.id));
    }
}

impl Drop for Talk {
    fn drop(&mut self) {
        if !self.over {
            self.log_phrase();
            self.log(format_args!("cancelled"));
        }
    }
}
