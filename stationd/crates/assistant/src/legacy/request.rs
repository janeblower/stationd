//! One voice request: recognition, the answer, its speech.

use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use regex::Regex;
use tokio::sync::mpsc;

use crate::legacy::brain::{Brain, Phrase, RULE_ROUTE};
use crate::legacy::capture::{Capture, Utterance};
use crate::legacy::voice_features::{self, Style};
use stationd_core::legacy::device::Player;
use stationd_helpers::journal::log;
use stationd_providers::legacy::fallback::{Attempt, ChainError, Success};
use stationd_providers::legacy::local_asr;
use stationd_providers::legacy::speech::Live;

/// Shown as the recognized text when speech recognition itself failed.
const UNHEARD: &str = "…";

/// stationd's own phrase starts a little before the wake event, so the
/// word's tail may be heard too.
static WAKE_WORD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^\W*алиса\b\W*").expect("valid pattern"));

/// What was said after the wake word.
pub struct VoiceRequest {
    pub id: String,
    /// Ogg/Opus.
    pub audio: Vec<u8>,
    pub player: Option<Player>,
}

/// Where the speech of an answer goes: Ogg/Opus in pieces.
pub type Speech = mpsc::UnboundedSender<Vec<u8>>;

/// Runs the cascade for one request. A failed request gets a recorded phrase.
/// `live` is the phrase already being recognized on the first stt route.
pub async fn handle(
    brain: Arc<Brain>,
    live: Option<Live>,
    capture: Option<Arc<Capture>>,
    req: VoiceRequest,
    speech: Speech,
) {
    let id = req.id;
    match &req.player {
        Some(p) => log(format_args!(
            "{id}: player {} {} at {} ms",
            p.state, p.stream_id, p.offset_ms
        )),
        None => log(format_args!("{id}: no player")),
    }
    let quiet = nothing_plays(req.player.as_ref());
    brain.set_player(req.player);
    let started = Instant::now();
    let (verdict, (heard, local_heard)) = tokio::join!(
        brain.assess(&id, &req.audio),
        brain.transcribe(&req.audio, live)
    );
    let verdict = verdict.unwrap_or_default();
    let (text, trusted) = match &heard {
        Ok(ok) => {
            log_stage(&id, "stt", started.elapsed(), ok, &ok.value.text);
            if let Some(t) = ok.value.usage {
                log(format_args!(
                    "{id}: stt tokens {} in, {} out",
                    t.prompt, t.completion
                ));
            }
            let text = without_wake_word(&ok.value.text).to_owned();
            (text, ok.route.starts_with(local_asr::ROUTE))
        }
        Err(err) if heard_nothing(err) => {
            log(format_args!("{id}: nothing heard: {err}"));
            (String::new(), false)
        }
        Err(err) => {
            log(format_args!("{id}: stt failed: {err}"));
            (UNHEARD.to_owned(), false)
        }
    };
    if let Some(capture) = &capture {
        let ok = heard.as_ref().ok();
        capture.keep(
            req.audio.clone(),
            Utterance {
                message_id: id.clone(),
                at: jiff::Timestamp::now().to_string(),
                text: ok.map(|s| s.value.text.clone()),
                route: ok.map(|s| s.route.clone()),
                local_text: local_heard.as_ref().map(|h| h.text.clone()),
                local_score: local_heard.and_then(|h| h.score),
                local_used: trusted,
            },
        );
    }
    // The speaker's own recognizer was sure: a command, not a false trigger.
    let dropped = verdict.drop.filter(|_| !trusted);
    if let Some(why) = dropped {
        log(format_args!("{id}: dropped silently ({why}): {text}"));
    }
    if text.is_empty() || dropped.is_some() {
        return;
    }
    // A ring or an answer the word stops itself; this one has nothing to stop.
    if quiet && crate::legacy::router::only_stops(&text) {
        return log(format_args!("{id}: nothing to stop: {text}"));
    }
    if heard.is_ok() && !trusted && verdict.noisy && voice_features::unsure(&text) {
        return reask(&brain, &id, &text, &speech).await;
    }
    let style = verdict.style();
    let failure = match heard {
        Ok(_) => answer(&brain, &id, &text, &style, started, &speech).await,
        Err(error) => Some(error),
    };
    if let Some(failure) = failure {
        apologize(&brain, &id, &failure, &speech).await;
    }
    log(format_args!(
        "{id}: done in {} ms",
        started.elapsed().as_millis()
    ));
}

fn nothing_plays(player: Option<&Player>) -> bool {
    player.is_none_or(|p| p.state != "playing")
}

/// Every recognizer answered, and none heard words: talk far off or the
/// room, as after the wake word cut a ring. Nothing to answer or apologize for.
fn heard_nothing(err: &stationd_providers::legacy::fallback::ChainError) -> bool {
    !err.0.is_empty()
        && err.0.iter().all(|a| {
            matches!(
                a.error,
                stationd_core::legacy::ProviderError::BadResponse(_)
            )
        })
}

/// Asks the user to repeat a phrase that noise may have garbled.
async fn reask(brain: &Brain, id: &str, text: &str, speech: &Speech) {
    log(format_args!(
        "{id}: noisy and unsure of [{text}], asking again"
    ));
    match brain.voice(voice_features::REASK).await {
        Ok(voiced) => {
            let _ = speech.send(voiced.value);
        }
        Err(err) => log(format_args!("{id}: tts failed: {err}")),
    }
}

/// Speaks `text`, as a reminder.
pub async fn say(brain: Arc<Brain>, text: String, speech: Speech) {
    let id = uuid::Uuid::new_v4();
    log(format_args!("{id}: saying {text}"));
    match brain.voice(&text).await {
        Ok(voiced) => {
            let _ = speech.send(voiced.value);
        }
        Err(err) => log(format_args!("{id}: tts failed: {err}")),
    }
}

/// Speaks the answer sentence by sentence while the model is still writing it.
async fn answer(
    brain: &Brain,
    id: &str,
    text: &str,
    style: &Style,
    request_started: Instant,
    speech: &Speech,
) -> Option<ChainError> {
    let started = Instant::now();
    let (said_tx, mut said_rx) = mpsc::unbounded_channel();
    let thinking = async move {
        let decision = brain.route(text).await;
        if let Some(d) = &decision {
            let sure = d.confidence.map(|c| format!(" {c:.2}")).unwrap_or_default();
            let ms = d.took.as_millis();
            log(format_args!(
                "{id}: route {} by {}{sure} in {ms} ms",
                d.route, d.by
            ));
            if let Some(t) = d.tokens {
                log(format_args!(
                    "{id}: route tokens {} in, {} out",
                    t.prompt, t.completion
                ));
            }
        }
        let thought = brain
            .think_as(text, decision.as_ref(), style, &said_tx)
            .await;
        drop(said_tx);
        (thought, started.elapsed())
    };
    // Logged once the answer is known to be the model's, not a rule's.
    let first_sentence = std::sync::OnceLock::new();
    let sentences = futures_util::stream::poll_fn(|cx| said_rx.poll_recv(cx)).inspect(|_| {
        let _ = first_sentence.set(started.elapsed().as_millis());
    });
    let ((thought, thinking_took), unspoken) = tokio::join!(
        thinking,
        speak(brain, id, sentences, style, request_started, speech)
    );
    let by_rule = matches!(&thought, Ok(t) if t.route == RULE_ROUTE);
    if let Some(ms) = first_sentence.get().filter(|_| !by_rule) {
        log(format_args!("{id}: llm first sentence after {ms} ms"));
    }
    match thought {
        Ok(thought) => {
            for tool in &thought.value.tools {
                log(format_args!("{id}: tool {tool}"));
            }
            let stage = if by_rule { "reply" } else { "llm" };
            log_stage(id, stage, thinking_took, &thought, &thought.value.text);
            if let Some(t) = thought.value.tokens {
                let cached = t
                    .cached
                    .map(|c| format!(", {c} cached"))
                    .unwrap_or_default();
                log(format_args!(
                    "{id}: llm tokens {} in, {} out{cached}",
                    t.prompt, t.completion
                ));
            }
            if let Some(err) = &thought.value.cut {
                log(format_args!("{id}: llm broke off: {err}"));
            }
        }
        Err(error) => {
            log(format_args!("{id}: llm failed: {error}"));
            return Some(error);
        }
    }
    unspoken
}

/// Streams the speech of `sentences`; the error if none of it was sent.
async fn speak(
    brain: &Brain,
    id: &str,
    sentences: impl futures_util::Stream<Item = String> + Unpin,
    style: &Style,
    request_started: Instant,
    speech: &Speech,
) -> Option<ChainError> {
    let mut spoken = 0;
    let mut sentence_bytes = 0;
    let mut audio_sent = false;
    let result = brain
        .voice_stream(sentences, style, |piece| {
            sentence_bytes += piece.audio.len();
            if let Some(voiced) = &piece.voiced {
                spoken += 1;
                log_sentence(id, spoken, voiced, std::mem::take(&mut sentence_bytes));
            }
            if piece.audio.is_empty() {
                return;
            }
            if !audio_sent {
                audio_sent = true;
                let ms = request_started.elapsed().as_millis();
                log(format_args!("{id}: first audio after {ms} ms"));
            }
            let _ = speech.send(piece.audio);
        })
        .await;
    match result {
        Err(error) if !audio_sent => {
            log(format_args!("{id}: tts failed: {error}"));
            return Some(error);
        }
        Err(error) => log(format_args!(
            "{id}: tts stopped after {spoken} sentences: {error}"
        )),
        Ok(()) => {}
    }
    None
}

/// Plays the recorded phrase that explains the failure.
async fn apologize(brain: &Brain, id: &str, failure: &ChainError, speech: &Speech) {
    let phrase = Phrase::for_failure(failure);
    match brain.phrase(phrase).await {
        Ok(reply) => {
            let _ = speech.send(reply.audio);
        }
        Err(err) => log(format_args!("{id}: {phrase:?} phrase failed: {err}")),
    }
}

fn log_sentence(id: &str, n: usize, voiced: &Success<Duration>, bytes: usize) {
    let stage = format!("tts {n}");
    log_stage(id, &stage, voiced.value, voiced, &format!("{bytes} bytes"));
}

fn log_stage<T>(id: &str, stage: &str, took: Duration, ok: &Success<T>, what: &str) {
    let skipped: Vec<String> = ok
        .failures
        .iter()
        .map(|Attempt { route, error }| format!("{route}: {error}"))
        .collect();
    log(format_args!(
        "{id}: {stage} {} ms via {}{}: {what}",
        took.as_millis(),
        ok.route,
        if skipped.is_empty() {
            String::new()
        } else {
            format!(" after [{}]", skipped.join("; "))
        },
    ));
}

pub(crate) fn without_wake_word(text: &str) -> &str {
    WAKE_WORD.find(text).map_or(text, |m| &text[m.end()..])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drops_the_wake_word() {
        assert_eq!(without_wake_word("Алиса, какая погода?"), "какая погода?");
        assert_eq!(without_wake_word("алиса"), "");
        assert_eq!(without_wake_word("Какая погода"), "Какая погода");
        assert_eq!(without_wake_word("Алисам привет"), "Алисам привет");
    }

    #[test]
    fn a_bare_stop_with_nothing_playing_asks_for_nothing() {
        let player = |state| Player {
            state,
            stream_id: String::new(),
            offset_ms: 0,
        };
        assert!(nothing_plays(None));
        assert!(nothing_plays(Some(&player("paused"))));
        assert!(!nothing_plays(Some(&player("playing"))));
        for text in ["Стоп.", "хватит", "пауза", "Выключись!", "поставь на паузу"]
        {
            assert!(crate::legacy::router::only_stops(text), "{text}");
        }
        for text in [
            "стоп музыка",
            "выключи свет",
            "выключи радио через минуту",
            "пауза между песнями",
        ] {
            assert!(!crate::legacy::router::only_stops(text), "{text}");
        }
    }

    #[test]
    fn nothing_heard_by_every_recognizer_is_no_failure() {
        use stationd_core::legacy::ProviderError;
        use stationd_providers::legacy::fallback::{Attempt, ChainError};
        let attempt = |error| Attempt {
            route: "stt".into(),
            error,
        };
        let empty = || attempt(ProviderError::BadResponse("empty transcript".into()));
        assert!(heard_nothing(&ChainError(vec![empty(), empty()])));
        assert!(!heard_nothing(&ChainError(vec![
            empty(),
            attempt(ProviderError::Timeout)
        ])));
        assert!(!heard_nothing(&ChainError(Vec::new())));
    }
}
