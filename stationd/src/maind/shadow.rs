//! `voice.mode = "shadow"`: stationd hears each wake word itself and logs
//! that next to what the Uniproxy request of the same word heard. Nothing
//! here reaches the request: the recognition has its own route cooldowns
//! and timeout, and its errors are only logged.

use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::{Phrase, mic};
use crate::audio::encode_ogg_opus;
use crate::brain::Brain;
use crate::capture::{Capture, Utterance};
use crate::eou::End;
use crate::journal::log;
use crate::request::without_wake_word;

const STT_TIMEOUT: Duration = Duration::from_secs(20);
/// The Uniproxy request of the same word is recognized well within this.
const REAL_WAIT: Duration = Duration::from_secs(30);

struct Heard {
    text: String,
    route: String,
    ogg: Vec<u8>,
}

/// Hears the phrase after the wake event at `spotted` and logs it against
/// the request recognized after that moment.
pub(super) async fn compare(
    brain: Arc<Brain>,
    capture: Option<Arc<Capture>>,
    spotted: Instant,
    phrase: impl Future<Output = Result<Phrase, String>>,
) {
    let mut recognized = brain.recognized();
    let phrase = match phrase.await {
        Ok(phrase) => phrase,
        Err(err) => return log(format_args!("shadow: no phrase: {err}")),
    };
    let heard = match phrase.end {
        End::Silent => None,
        End::Spoken | End::Cut => Some(transcribe(&brain, phrase.pcm).await),
    };
    let deadline = tokio::time::Instant::from_std(spotted + REAL_WAIT);
    let after_spot =
        |r: &Option<crate::brain::Recognized>| r.as_ref().is_some_and(|r| r.at > spotted);
    let real = match tokio::time::timeout_at(deadline, recognized.wait_for(after_spot)).await {
        Ok(Ok(r)) => r.clone(),
        _ => None,
    };
    let vs = real
        .as_ref()
        .map_or_else(|| "no request".to_owned(), |r| format!("real «{}»", r.text));
    let listened = phrase.listened.as_millis();
    let speech = phrase.speech.as_millis();
    let timing = match phrase.end {
        End::Cut => format!("cut at {listened} ms, speech {speech} ms"),
        _ => format!("eou {listened} ms, speech {speech} ms"),
    };
    match heard {
        None => log(format_args!("shadow: silence ({listened} ms) vs {vs}")),
        Some(Err(err)) => log(format_args!("shadow: stt failed ({timing}): {err} vs {vs}")),
        Some(Ok(heard)) => {
            log(format_args!("shadow: «{}» ({timing}) vs {vs}", heard.text));
            if let Some(capture) = capture {
                let name = real.map_or_else(
                    || format!("shadow-{}", jiff::Timestamp::now().as_millisecond()),
                    |r| format!("{}-shadow", r.id),
                );
                let utterance = Utterance {
                    message_id: name,
                    at: jiff::Timestamp::now().to_string(),
                    text: Some(heard.text),
                    route: Some(format!("shadow, {}", heard.route)),
                    ..Utterance::default()
                };
                capture.keep(heard.ogg, utterance);
            }
        }
    }
}

async fn transcribe(brain: &Brain, pcm: Vec<i16>) -> Result<Heard, String> {
    let serial = uuid::Uuid::new_v4().as_u128() as u32;
    let ogg = tokio::task::spawn_blocking(move || encode_ogg_opus(&pcm, mic::SAMPLE_RATE, serial))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;
    let heard = tokio::time::timeout(STT_TIMEOUT, brain.transcribe_aside(&ogg))
        .await
        .map_err(|_| "timed out".to_owned())?
        .map_err(|e| e.to_string())?;
    Ok(Heard {
        text: without_wake_word(&heard.value.text).to_owned(),
        route: heard.route,
        ogg,
    })
}
