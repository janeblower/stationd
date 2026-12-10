//! One voice request: recognition, the answer, its speech, reported as
//! `Progress` to whoever plays it.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use regex::Regex;
use tokio::sync::mpsc;

use crate::brain::{Brain, Phrase, RULE_ROUTE};
use crate::capture::{Capture, Utterance};
use crate::config;
use crate::fallback::{Attempt, ChainError, Success};
use crate::journal::log;
use crate::local_asr::{self, Heard, LocalAsr};
use crate::providers::Transcript;
use crate::session::{Reply, VoiceRequest};
use crate::speech::Live;
use crate::voice_features::{self, Style};

/// Shown as the recognized text when speech recognition itself failed.
const UNHEARD: &str = "…";

/// stationd's own phrase starts a little before the wake event, so the
/// word's tail may be heard too.
static WAKE_WORD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^\W*алиса\b\W*").expect("valid pattern"));

/// Progress of one voice request, reported back to its connection.
pub enum Progress {
    Heard { id: String, text: String },
    Answered { id: String, reply: Reply },
    Speaking { id: String, text: String },
    Audio { id: String, audio: Vec<u8> },
    Spoken { id: String },
    Done { id: String },
}

/// A request left without a spoken answer; `speaking` tells whether its card
/// and speech stream were already sent.
struct Unanswered {
    error: ChainError,
    speaking: bool,
}

/// The speaker's offline recognizer, tried before cloud recognition.
#[derive(Clone)]
pub struct Local {
    pub asr: Arc<LocalAsr>,
    pub settings: Arc<config::LocalAsr>,
    pub commands: Arc<HashSet<String>>,
}

/// Runs the cascade for one request. A failed request gets a recorded phrase.
/// `live` is the phrase already being recognized on the first stt route.
pub async fn handle(
    brain: Arc<Brain>,
    local: Option<Local>,
    live: Option<Live>,
    capture: Option<Arc<Capture>>,
    req: VoiceRequest,
    progress: mpsc::UnboundedSender<Progress>,
) {
    let id = req.message_id;
    match &req.player {
        Some(p) => log(format_args!(
            "{id}: player {} {} at {} ms",
            p.state, p.stream_id, p.offset_ms
        )),
        None => log(format_args!("{id}: no player")),
    }
    let quiet = nothing_plays(req.player.as_ref());
    brain.set_player(req.player);
    let report = |p| {
        let _ = progress.send(p);
    };
    let started = Instant::now();
    let request_id = req.request_id.as_deref();
    let (verdict, (heard, local_heard)) = tokio::join!(
        brain.assess(&id, request_id, &req.audio),
        hear(&brain, local.as_ref(), live, &id, &req.audio)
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
    brain.note_recognized(&id, &text);
    if let Some(capture) = &capture {
        let ok = heard.as_ref().ok();
        capture.keep(
            req.audio.clone(),
            Utterance {
                message_id: id.clone(),
                request_id: req.request_id.clone(),
                at: jiff::Timestamp::now().to_string(),
                text: ok.map(|s| s.value.text.clone()),
                route: ok.map(|s| s.route.clone()),
                local_text: local_heard.as_ref().map(|h| h.text.clone()),
                local_score: local_heard.and_then(|h| h.score),
                local_used: trusted,
            },
        );
    }
    // The speaker's own recognizer was confident: a command, not a false trigger.
    let dropped = verdict.drop.filter(|_| !trusted);
    if let Some(why) = dropped {
        log(format_args!("{id}: dropped silently ({why}): {text}"));
    }
    report(Progress::Heard {
        id: id.clone(),
        text: if dropped.is_some() {
            String::new()
        } else {
            text.clone()
        },
    });
    if text.is_empty() || dropped.is_some() {
        report(Progress::Done { id });
        return;
    }
    // A ring or an answer the word stops itself; this one has nothing to stop.
    if quiet && crate::router::only_stops(&text) {
        log(format_args!("{id}: nothing to stop: {text}"));
        report(Progress::Done { id });
        return;
    }
    if heard.is_ok() && !trusted && verdict.noisy && voice_features::unsure(&text) {
        reask(&brain, &id, &text, &report).await;
        report(Progress::Done { id });
        return;
    }
    let style = verdict.style();
    let failure = match heard {
        Ok(_) => answer(&brain, &id, &text, &style, started, &report).await,
        Err(error) => Some(Unanswered {
            error,
            speaking: false,
        }),
    };
    if let Some(failure) = failure {
        apologize(&brain, &id, failure, &report).await;
    }
    log(format_args!(
        "{id}: done in {} ms",
        started.elapsed().as_millis()
    ));
    report(Progress::Done { id });
}

/// The player is known to be silent; «unknown» may be maind's own.
fn nothing_plays(player: Option<&crate::device::Player>) -> bool {
    player.is_none_or(|p| matches!(p.state, "idle" | "stopped" | "paused" | "finished"))
}

/// Every recognizer answered, and none heard words: talk far off or the
/// room, as after the wake word cut a ring. Nothing to answer or apologize for.
fn heard_nothing(err: &crate::fallback::ChainError) -> bool {
    !err.0.is_empty()
        && err
            .0
            .iter()
            .all(|a| matches!(a.error, crate::providers::ProviderError::BadResponse(_)))
}

/// Asks the user to repeat a phrase that noise may have garbled.
async fn reask(brain: &Brain, id: &str, text: &str, report: &impl Fn(Progress)) {
    log(format_args!(
        "{id}: noisy and unsure of [{text}], asking again"
    ));
    match brain.voice(voice_features::REASK).await {
        Ok(voiced) => report(Progress::Answered {
            id: id.to_owned(),
            reply: Reply {
                text: voice_features::REASK.to_owned(),
                audio: voiced.value,
            },
        }),
        Err(err) => log(format_args!("{id}: tts failed: {err}")),
    }
}

/// Speaks `text` as the answer to a pushed say action's request.
pub async fn say(
    brain: Arc<Brain>,
    id: String,
    text: String,
    progress: mpsc::UnboundedSender<Progress>,
) {
    log(format_args!("{id}: saying {text}"));
    match brain.voice(&text).await {
        Ok(voiced) => {
            let reply = Reply {
                text,
                audio: voiced.value,
            };
            let _ = progress.send(Progress::Answered {
                id: id.clone(),
                reply,
            });
        }
        Err(err) => log(format_args!("{id}: tts failed: {err}")),
    }
    let _ = progress.send(Progress::Done { id });
}

/// The offline recognizer's phrase when it is there and confident enough,
/// otherwise cloud recognition of `audio`; with the offline phrase, if any.
async fn hear(
    brain: &Brain,
    local: Option<&Local>,
    live: Option<Live>,
    id: &str,
    audio: &[u8],
) -> (Result<Success<Transcript>, ChainError>, Option<Heard>) {
    let mut heard = None;
    if let Some(Local {
        asr,
        settings,
        commands,
    }) = local
    {
        let wait = Duration::from_millis(settings.wait_ms);
        match asr.take(id, wait).await {
            Some(h)
                if local_asr::accepts(
                    &h,
                    (settings.min_score, settings.command_min_score),
                    commands,
                ) =>
            {
                let score = h.score.map_or("?".into(), |s| format!("{s:.3}"));
                let ok = Success {
                    value: h.text.clone().into(),
                    route: format!("{}, score {score}", local_asr::ROUTE),
                    failures: Vec::new(),
                };
                return (Ok(ok), Some(h));
            }
            Some(h) => {
                log(format_args!(
                    "{id}: local phrase [{}] score {:?} not used",
                    h.text, h.score
                ));
                heard = Some(h);
            }
            None => log(format_args!("{id}: no local phrase")),
        }
    }
    let hint = heard.as_ref().map(|h| h.text.as_str());
    let (result, scored) = brain.transcribe(audio, hint, live).await;
    (result, heard.or(scored))
}

/// Speaks the answer sentence by sentence while the model is still writing it.
async fn answer(
    brain: &Brain,
    id: &str,
    text: &str,
    style: &Style,
    request_started: Instant,
    report: &impl Fn(Progress),
) -> Option<Unanswered> {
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
    let announced = AtomicBool::new(false);
    // Logged once the answer is known to be the model's, not a rule's.
    let first_sentence = std::sync::OnceLock::new();
    // The answer card goes out with the first sentence: aliced needs it
    // before the speech, and the rest is not written yet.
    let sentences = futures_util::stream::poll_fn(|cx| said_rx.poll_recv(cx)).inspect(|first| {
        if !announced.swap(true, Ordering::Relaxed) {
            let _ = first_sentence.set(started.elapsed().as_millis());
            report(Progress::Speaking {
                id: id.to_owned(),
                text: first.clone(),
            });
        }
    });
    let ((thought, thinking_took), unspoken) = tokio::join!(
        thinking,
        speak(brain, id, sentences, style, request_started, report)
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
            let speaking = announced.load(Ordering::Relaxed);
            return Some(Unanswered { error, speaking });
        }
    }
    unspoken.map(|error| Unanswered {
        error,
        speaking: announced.load(Ordering::Relaxed),
    })
}

/// Streams the speech of `sentences`; the first one is announced with
/// `Progress::Speaking` before it is pulled.
async fn speak(
    brain: &Brain,
    id: &str,
    sentences: impl futures_util::Stream<Item = String> + Unpin,
    style: &Style,
    request_started: Instant,
    report: &impl Fn(Progress),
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
            let audio = piece.audio;
            report(Progress::Audio {
                id: id.to_owned(),
                audio,
            });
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
    report(Progress::Spoken { id: id.to_owned() });
    None
}

/// Plays the recorded phrase that explains the failure. If even that is
/// missing, aliced times out and plays its own error sound.
async fn apologize(brain: &Brain, id: &str, failure: Unanswered, report: &impl Fn(Progress)) {
    let phrase = Phrase::for_failure(&failure.error);
    let reply = brain
        .phrase(phrase)
        .await
        .inspect_err(|e| log(format_args!("{id}: {phrase:?} phrase failed: {e}")))
        .ok();
    let id = id.to_owned();
    match (reply, failure.speaking) {
        (Some(reply), false) => report(Progress::Answered { id, reply }),
        (reply, true) => {
            if let Some(reply) = reply {
                let audio = reply.audio;
                report(Progress::Audio {
                    id: id.clone(),
                    audio,
                });
            }
            report(Progress::Spoken { id });
        }
        (None, false) => {}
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
        let player = |state| crate::device::Player {
            state,
            stream_id: String::new(),
            offset_ms: 0,
        };
        assert!(nothing_plays(None));
        assert!(nothing_plays(Some(&player("paused"))));
        assert!(!nothing_plays(Some(&player("playing"))));
        assert!(!nothing_plays(Some(&player("unknown"))));
        for text in ["Стоп.", "хватит", "пауза", "Выключись!", "поставь на паузу"]
        {
            assert!(crate::router::only_stops(text), "{text}");
        }
        for text in [
            "стоп музыка",
            "выключи свет",
            "выключи радио через минуту",
            "пауза между песнями",
        ] {
            assert!(!crate::router::only_stops(text), "{text}");
        }
    }

    #[test]
    fn nothing_heard_by_every_recognizer_is_no_failure() {
        use crate::fallback::{Attempt, ChainError};
        use crate::providers::ProviderError;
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
