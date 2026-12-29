//! Recognizing a phrase, while it is said if the recognizer takes it so.

use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use futures_util::future::{BoxFuture, Shared};
use stationd_core::{Blocks, Phrase, ProviderError};
use stationd_providers::HearingRoute;
use stationd_providers::fallback::{Chain, ChainError};
use tokio::sync::mpsc;
use tokio::time::Instant;

use crate::brain::{Ctx, cloud_hears, keyed, replay};
use crate::config::Who;
use crate::turns::StepStage;

/// The phrase once it is over, for everybody who waits for it.
pub(crate) type Whole = Shared<BoxFuture<'static, Result<Arc<Phrase>, String>>>;

/// How long after the phrase the text of a live recognizer may take.
const LIVE_WITHIN: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Heard {
    pub text: String,
    pub route: String,
    /// What the speaker's own recognizer heard.
    pub local: Option<String>,
    /// It was sure of that: a command, not a misheard word.
    pub sure: bool,
}

/// Asks the recognizers in turn. A phrase one of them was unsure of is a hint
/// for the next ones, and the answer when all of them fail.
pub(crate) async fn hear(
    c: Ctx<'_>,
    mut audio: Blocks,
    phrase: Whole,
) -> Result<Heard, ChainError> {
    let (tx, live) = mpsc::unbounded_channel();
    // Read here and not by a recognizer: one that fails would close the audio,
    // and that ends the phrase in the middle of a word.
    let feed = async move {
        while let Some(block) = audio.recv().await {
            let _ = tx.send(block);
        }
        drop(tx);
        std::future::pending::<Infallible>().await
    };
    tokio::select! {
        heard = ask(c, live, phrase) => heard,
        never = feed => match never {},
    }
}

async fn ask(c: Ctx<'_>, live: Blocks, phrase: Whole) -> Result<Heard, ChainError> {
    let began = Instant::now();
    let order = keyed(c.live.chains(&c.b.cloud).hearing, HearingRoute::key);
    let mut chain = Chain::new(order, c.live.engines.cooldowns());
    let mut live = Some(live);
    let mut unsure: Option<Heard> = None;
    while let Some(who) = chain.next() {
        let hint = unsure.as_ref().map(|h| h.text.as_str());
        match attempt(c, &who, &mut live, &phrase, hint).await {
            Ok(text) => {
                let ok = chain.done(());
                let (trace, stage) = (c.trace, StepStage::Hear);
                trace.asked(stage, &ok.route, began, &text, None, &ok.failures);
                let sure = who == Who::Local;
                let local = unsure.map(|h| h.text);
                return Ok(Heard {
                    local: if sure { Some(text.clone()) } else { local },
                    text,
                    route: ok.route,
                    sure,
                });
            }
            Err(err) => {
                if let ProviderError::Unsure(text) = &err {
                    unsure = Some(Heard {
                        text: text.clone(),
                        route: "unsure".into(),
                        local: Some(text.clone()),
                        sure: false,
                    });
                }
                chain.failed(err);
            }
        }
    }
    let err = chain.give_up();
    let text = unsure.as_ref().map_or("", |h| h.text.as_str());
    let (trace, stage) = (c.trace, StepStage::Hear);
    trace.asked(stage, "", began, text, None, &err.0);
    unsure.ok_or(err)
}

async fn attempt(
    c: Ctx<'_>,
    who: &Who<HearingRoute>,
    live: &mut Option<Blocks>,
    phrase: &Whole,
    hint: Option<&str>,
) -> Result<String, ProviderError> {
    let whole = || async { phrase.clone().await.map_err(ProviderError::Transport) };
    if let Who::Route(route) = who {
        let heard = c
            .live
            .engines
            .hear(route, &whole().await?.pcm, hint)
            .await?;
        return spoken(heard.text);
    }
    let audio = match live.take() {
        Some(audio) => audio,
        None => replay(&whole().await?.pcm),
    };
    let hearing = async {
        match who {
            Who::Local => c.live.engines.local().live(audio).await.map(|t| t.text),
            _ => cloud_hears(&c.b.cloud, audio).await,
        }
    };
    let late = async {
        let _ = whole().await;
        tokio::time::sleep(LIVE_WITHIN).await;
    };
    tokio::select! {
        heard = hearing => spoken(heard?),
        () = late => Err(ProviderError::Timeout),
    }
}

fn spoken(text: String) -> Result<String, ProviderError> {
    match text.trim().is_empty() {
        true => Err(ProviderError::NoSpeech),
        false => Ok(text),
    }
}

/// Every recognizer answered, and none heard words: talk far off or the room,
/// as after the wake word cut a ring. Nothing to answer or apologize for.
pub(crate) fn nothing_said(err: &ChainError) -> bool {
    !err.0.is_empty() && err.0.iter().all(|a| a.error == ProviderError::NoSpeech)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{Fakes, whole};
    use crate::trace::Trace;
    use crate::turns::Answerer;
    use serde_json::json;
    use stationd_core::Transcript;
    use stationd_providers::fallback::Attempt;

    fn text(text: &str) -> Result<Transcript, ProviderError> {
        Ok(Transcript {
            text: text.into(),
            score: None,
        })
    }

    async fn hears(fakes: &mut Fakes) -> Result<Heard, ChainError> {
        let b = fakes.brain().await;
        let live = b.live();
        let trace = Trace::new(None, Answerer::Model);
        let c = Ctx {
            b: &b,
            live: &live,
            trace: &trace,
        };
        hear(c, replay(&[0; 1024]), whole(&[0; 1024])).await
    }

    fn two_ears() -> Fakes {
        let route = |model: &str| json!({"provider": "p", "model": model});
        Fakes::new("hear", json!({"hearing": [route("a"), route("b")]}))
    }

    #[tokio::test]
    async fn an_unsure_phrase_is_a_hint_and_the_last_resort() {
        let mut fakes = two_ears();
        let unsure = || Err(ProviderError::Unsure("выключи свет".into()));
        fakes.engines.hear = [unsure(), text("Включи свет.")].into();
        let heard = hears(&mut fakes).await.unwrap();
        assert_eq!(
            (heard.text.as_str(), heard.route.as_str()),
            ("Включи свет.", "p/b")
        );
        assert_eq!(heard.local.as_deref(), Some("выключи свет"));
        assert!(!heard.sure);

        let mut fakes = two_ears();
        fakes.engines.hear = [unsure(), Err(ProviderError::Timeout)].into();
        let heard = hears(&mut fakes).await.unwrap();
        assert_eq!(heard.text, "выключи свет");
    }

    #[tokio::test]
    async fn alice_hears_what_the_others_could_not() {
        let mut fakes = two_ears();
        fakes.cloud.hear = [Ok("Который час?".into())].into();
        let heard = hears(&mut fakes).await.unwrap();
        assert_eq!(
            (heard.text.as_str(), heard.route.as_str()),
            ("Который час?", "alice")
        );
    }

    #[tokio::test]
    async fn words_nobody_heard_are_silence_and_garbage_is_a_failure() {
        let mut fakes = two_ears();
        fakes.engines.hear = [text(" "), Err(ProviderError::NoSpeech)].into();
        fakes.cloud.hear = [Ok(String::new())].into();
        assert!(nothing_said(&hears(&mut fakes).await.unwrap_err()));

        let garbage = ProviderError::BadResponse("not JSON".into());
        let attempt = |error| Attempt {
            route: "p/a".into(),
            error,
        };
        let failed = ChainError(vec![attempt(ProviderError::NoSpeech), attempt(garbage)]);
        assert!(!nothing_said(&failed));
        assert!(!nothing_said(&ChainError(Vec::new())));
    }
}
