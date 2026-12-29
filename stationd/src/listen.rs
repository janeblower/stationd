//! What starts a phrase, a wake word or the action button, and the phrase
//! after it.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use futures_util::future::BoxFuture;
use tokio::sync::{broadcast, mpsc};

use crate::eou;
use crate::journal::log;
use crate::voice::{Heeding, Sounding};
use crate::wake;

mod mic;

pub use mic::{Mic, SAMPLE_RATE};

/// Audio before the wake event that goes into the phrase: the command
/// follows the word at once.
const PRE_ROLL: Duration = Duration::from_millis(300);
/// No block this long while a phrase is taken: the stream is gone.
const STALL: Duration = Duration::from_secs(1);
/// The audio around a wake word that asr-golos must find it in: the
/// hit comes about as the word ends. Measured best on Golos farfield
/// (75/76 hits kept, none of 34 false ones) over [-2 s, +0.5 s] (71/76).
pub const CONFIRM_BEFORE: Duration = Duration::from_millis(1200);
const CONFIRM_AFTER: Duration = Duration::from_millis(300);

/// The phrase after a wake word, still being said.
pub struct Spot {
    pub phrase: BoxFuture<'static, Result<Phrase, String>>,
    /// The audio of [`Phrase::pcm`] as it comes.
    pub audio: mpsc::UnboundedReceiver<Arc<[i16]>>,
    /// The word asr-golos must find around the hit.
    pub confirm: Option<Confirm>,
    /// Whether that word was found, told while the phrase is heard: a
    /// false one is dropped before anything is answered.
    pub verdict: Option<BoxFuture<'static, bool>>,
    /// Started by the action button: while busy, it stops instead.
    pub button: bool,
}

/// The wake word asr-golos must hear in `clip`, the audio around it.
pub struct Confirm {
    pub word: String,
    /// All the ring holds before the hit in its first block, then
    /// [`CONFIRM_AFTER`]; asr-golos hears [`CONFIRM_BEFORE`] of it.
    pub clip: mpsc::UnboundedReceiver<Arc<[i16]>>,
    pub verifier: Option<Arc<wake::Verifier>>,
    /// Held until confirmed, as when stationd sounds and its own answer
    /// may say the word: cutting it off is not undone.
    pub first: bool,
}

/// What stationd listens for.
pub struct Ears {
    /// Each model with whether its word needs confirming.
    pub models: Vec<(wake::Model, bool)>,
    pub mute: Arc<crate::platform::MicMute>,
    pub button: mpsc::UnboundedReceiver<()>,
    /// The command model, run only while [`Sounding::heeding`],
    /// and where its words go.
    pub commands: Option<(wake::Model, mpsc::UnboundedSender<String>)>,
}

/// What started a spot.
enum Cause {
    Word(wake::Heard),
    Button,
}

/// What was said after the wake word.
pub struct Phrase {
    /// 16 kHz mono, from [`PRE_ROLL`] before the wake event.
    pub pcm: Vec<i16>,
    pub end: eou::End,
    /// Audio taken after the wake event.
    pub listened: Duration,
    pub speech: Duration,
}

/// Hands each wake word and press of the action button over as a spot, for
/// good. While stationd sounds, a wake word needs confirming.
pub async fn run(
    ears: Ears,
    mic: Mic,
    spots: mpsc::UnboundedSender<Spot>,
    sounding: Arc<Sounding>,
) {
    let Ears {
        models,
        mute,
        mut button,
        commands,
    } = ears;
    if let Some((model, words)) = commands {
        let (mute, sounding) = (mute.clone(), sounding.clone());
        let off = move || mute.muted() || sounding.heeding().is_none();
        let mut heard = wake::listen(vec![(model, false)], mic.live(), off);
        tokio::spawn(async move {
            while let Some(heard) = heard.recv().await {
                if words.send(heard.word).is_err() {
                    return;
                }
            }
        });
    }
    let mut heard = wake::listen(models, mic.live(), move || mute.muted());
    loop {
        let cause = tokio::select! {
            Some(word) = heard.recv() => Cause::Word(word),
            Some(()) = button.recv() => Cause::Button,
            else => return,
        };
        if let Some(spot) = take(cause, &mic, &sounding) {
            // Closed only when stationd is going down.
            let _ = spots.send(spot);
        }
    }
}

fn take(cause: Cause, mic: &Mic, sounding: &Sounding) -> Option<Spot> {
    let mic::Cut {
        available,
        tail: before,
        live: [live, after],
    } = mic.cut();
    let mut eou = eou::Detector::new(&before);
    if sounding.playing.load(Ordering::Relaxed) {
        eou = eou.ducked();
    }
    if sounding.heeding() == Some(Heeding::Ring) {
        eou = eou.after_ring();
    }
    let ms = available.as_millis();
    let room = eou.room();
    let what = match &cause {
        Cause::Word(heard) => format!("heard «{}»", heard.word),
        Cause::Button => "action button".into(),
    };
    log(format_args!("{what}, pre-roll {ms} ms, room {room:.0} dB"));
    if available.is_zero() {
        return None;
    }
    let button = matches!(cause, Cause::Button);
    let confirm = match cause {
        Cause::Word(heard) => Some(Confirm {
            word: heard.word,
            clip: clip(before.clone(), after),
            verifier: heard.verifier,
            // stationd's answer, ring or player may say the wake word itself:
            // the echo canceller does not always take it out. A phrase still
            // being answered would be lost to a false word too.
            first: heard.confirm || sounding.busy(),
        }),
        Cause::Button => None,
    };
    let (tap, audio) = mpsc::unbounded_channel();
    Some(Spot {
        phrase: Box::pin(utterance(before, eou, live, tap)),
        audio,
        confirm,
        verdict: None,
        button,
    })
}

/// `before`, then [`CONFIRM_AFTER`] of `live`.
fn clip(
    before: Vec<i16>,
    mut live: broadcast::Receiver<Arc<[i16]>>,
) -> mpsc::UnboundedReceiver<Arc<[i16]>> {
    let (tx, clip) = mpsc::unbounded_channel();
    let _ = tx.send(before.into());
    tokio::spawn(async move {
        let mut left = eou::samples(CONFIRM_AFTER);
        while left > 0 {
            let Ok(Ok(block)) = tokio::time::timeout(STALL, live.recv()).await else {
                return;
            };
            left = left.saturating_sub(block.len());
            if tx.send(block).is_err() {
                return;
            }
        }
    });
    clip
}

/// The phrase after the wake word: the end of `before`, the audio up to
/// the word, and `live` up to the end of speech.
async fn utterance(
    before: Vec<i16>,
    mut eou: eou::Detector,
    mut live: broadcast::Receiver<Arc<[i16]>>,
    tap: mpsc::UnboundedSender<Arc<[i16]>>,
) -> Result<Phrase, String> {
    let start = before.len().saturating_sub(eou::samples(PRE_ROLL));
    let mut pcm = before[start..].to_vec();
    // Nobody listening is no error.
    let _ = tap.send(pcm.as_slice().into());
    loop {
        let block = match tokio::time::timeout(STALL, live.recv()).await {
            Ok(Ok(block)) => block,
            Ok(Err(err)) => return Err(err.to_string()),
            Err(_) => return Err("stream stalled".into()),
        };
        pcm.extend_from_slice(&block);
        let _ = tap.send(block.clone());
        if let Some(end) = eou.push(&block) {
            return Ok(Phrase {
                pcm,
                end,
                listened: eou.listened(),
                speech: eou.speech(),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::speech::convert::ogg_to_pcm;

    #[tokio::test]
    async fn takes_the_phrase_from_the_stream() {
        let ogg = include_bytes!("eou/fixtures/quiet_command.ogg");
        let pcm = ogg_to_pcm(ogg, SAMPLE_RATE).unwrap();
        let (before, after) = pcm.split_at(eou::samples(mic::KEEP));
        let (tx, rx) = broadcast::channel(64);
        let eou = eou::Detector::new(before);
        let (tap, mut audio) = mpsc::unbounded_channel();
        let phrase = tokio::spawn(utterance(before.to_vec(), eou, rx, tap));
        for block in after.chunks(512) {
            let _ = tx.send(Arc::from(block));
            tokio::task::yield_now().await;
        }
        let phrase = phrase.await.unwrap().unwrap();
        assert_eq!(phrase.end, eou::End::Spoken);
        let taken = eou::samples(PRE_ROLL + phrase.listened);
        assert!(
            phrase.pcm.len().abs_diff(taken) < 512,
            "{}",
            phrase.pcm.len()
        );
        assert_eq!(&phrase.pcm[..100], &before[before.len() - 4_800..][..100]);
        let mut tapped = Vec::new();
        while let Some(block) = audio.recv().await {
            tapped.extend_from_slice(&block);
        }
        assert_eq!(tapped, phrase.pcm);
    }

    fn spot(sounding: &Sounding) -> Spot {
        let mic = Mic::default();
        mic.push(&[0; 512]);
        let word = wake::Heard {
            word: "алиса".into(),
            confirm: false,
            verifier: None,
        };
        take(Cause::Word(word), &mic, sounding).unwrap()
    }

    #[tokio::test]
    async fn confirms_every_word_first_while_stationd_sounds() {
        let idle = spot(&Sounding::default()).confirm.unwrap();
        assert_eq!((idle.word.as_str(), idle.first), ("алиса", false));
        let playing = Sounding::default();
        playing.playing.store(true, Ordering::Relaxed);
        let mut busy = spot(&playing).confirm.unwrap();
        assert!(busy.first);
        let before = busy.clip.recv().await.unwrap();
        assert_eq!(before.len(), 512, "all the ring holds");
    }

    /// The command words heard while the player plays or not.
    async fn commands_heard(playing: bool) -> Vec<String> {
        let mic = Mic::default();
        let sounding = Arc::new(Sounding::default());
        sounding.playing.store(playing, Ordering::Relaxed);
        let (spots, _spotted) = mpsc::unbounded_channel();
        let (words, mut heard) = mpsc::unbounded_channel();
        let (_button, button) = mpsc::unbounded_channel();
        let ears = Ears {
            models: Vec::new(),
            mute: Arc::default(),
            button,
            commands: Some((wake::Model::hears_all(), words)),
        };
        let task = tokio::spawn(run(ears, mic.clone(), spots, sounding));
        tokio::time::sleep(Duration::from_millis(50)).await;
        for _ in 0..20 {
            mic.push(&[1000; 512]);
        }
        let mut got = Vec::new();
        while let Ok(Some(word)) =
            tokio::time::timeout(Duration::from_millis(300), heard.recv()).await
        {
            got.push(word);
        }
        task.abort();
        got
    }

    #[tokio::test]
    async fn hears_commands_only_while_stationd_plays() {
        assert_eq!(commands_heard(true).await, ["алиса"]);
        assert!(commands_heard(false).await.is_empty());
    }

    #[tokio::test]
    async fn hands_over_words_and_the_button_but_not_without_audio() {
        let mic = Mic::default();
        let (spots, mut spotted) = mpsc::unbounded_channel();
        let (button, pressed) = mpsc::unbounded_channel();
        let ears = Ears {
            models: vec![(wake::Model::hears_all(), true)],
            mute: Arc::default(),
            button: pressed,
            commands: None,
        };
        let task = tokio::spawn(run(ears, mic.clone(), spots, Arc::default()));
        button.send(()).unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(spotted.try_recv().is_err(), "the microphones are silent");
        for _ in 0..20 {
            mic.push(&[1000; 512]);
        }
        let word = spotted.recv().await.unwrap();
        assert!(word.confirm.is_some() && !word.button);
        button.send(()).unwrap();
        let pressed = spotted.recv().await.unwrap();
        assert!(pressed.confirm.is_none() && pressed.button);
        task.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn a_stalled_stream_ends_the_phrase() {
        let (tx, rx) = broadcast::channel(64);
        let tap = mpsc::unbounded_channel().0;
        let phrase = utterance(vec![0; 32_000], eou::Detector::new(&[]), rx, tap).await;
        assert_eq!(phrase.err().as_deref(), Some("stream stalled"));
        drop(tx);
    }
}
