//! What starts a phrase, a wake word or the action button, and the phrase
//! after it.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::Result;
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::{broadcast, mpsc, oneshot, watch};
use tokio::task::AbortHandle;

use stationd_core::{Block, Cut, End, Heeding, Mic, Phrase, Sounding, Spot, Word};
use stationd_helpers::journal::log;

use crate::check::{self, Suspect};
use crate::eou::{self, Setting, samples};
use crate::spotter::Detector;
use crate::verify::Verifier;
use crate::{Check, Heard, model};

/// Audio before the wake event that goes into the phrase: the command
/// follows the word at once.
const PRE_ROLL: Duration = Duration::from_millis(300);
/// No block this long while a phrase is taken: the stream is gone.
const STALL: Duration = Duration::from_secs(1);
const HELPER: &str = "wake-verify/wake-verify64";
/// This model hears its word in «джарвис» and the like.
const DOUBTFUL: &str = "yandex";

pub struct Listener {
    pub mic: Mic,
    pub sounding: watch::Receiver<Sounding>,
    pub mic_off: watch::Receiver<bool>,
    pub check: Check,
    pub out: mpsc::UnboundedSender<Heard>,
}

impl Listener {
    /// Hands over the phrase that begins now, after the wake word `suspect` or
    /// without one, and returns the task that takes it. While the speaker is
    /// busy a word is checked first: its own answer, ring or player may have
    /// said it, and cutting that off is not undone.
    pub fn take(&self, suspect: Option<Suspect>) -> Option<AbortHandle> {
        let what = match &suspect {
            Some(suspect) => format!("heard «{}»", suspect.word),
            None => "asked to listen".into(),
        };
        if *self.mic_off.borrow() {
            log(format_args!("{what} ignored: microphones off"));
            return None;
        }
        let sounding = *self.sounding.borrow();
        let Cut {
            available,
            tail,
            live: [live, around],
        } = self.mic.cut();
        let eou = eou::Detector::new(&tail, setting(sounding));
        let (ms, room) = (available.as_millis(), eou.room());
        log(format_args!("{what}, pre-roll {ms} ms, room {room:.0} dB"));
        if available.is_zero() {
            return None;
        }
        let before = tail[tail.len().saturating_sub(samples(PRE_ROLL))..].to_vec();
        let word = suspect.as_ref().map(|s| s.word.clone());
        let (spot, verdict, phrase) = self.phrase(word, before, eou, live);
        let spot = Heard::Spot(spot);
        // Nobody left to hear it means stationd is going down.
        let Some(suspect) = suspect else {
            let _ = self.out.send(spot);
            return Some(phrase);
        };
        let first = suspect.doubtful || sounding.busy();
        let said = check::said(suspect, tail, around, self.check.clone());
        if first {
            let (out, phrase) = (self.out.clone(), phrase.clone());
            tokio::spawn(async move {
                if said.await {
                    let _ = verdict.send(true);
                    let _ = out.send(spot);
                } else {
                    phrase.abort();
                }
            });
        } else {
            let _ = self.out.send(spot);
            tokio::spawn(async move { verdict.send(said.await) });
        }
        Some(phrase)
    }

    /// The phrase, taken by a task of its own whether or not anybody polls it,
    /// and who tells its verdict.
    fn phrase(
        &self,
        word: Option<String>,
        before: Vec<i16>,
        eou: eou::Detector,
        live: broadcast::Receiver<Block>,
    ) -> (Spot, oneshot::Sender<bool>, AbortHandle) {
        let (audio_tx, audio) = mpsc::unbounded_channel();
        let (phrase_tx, phrase) = oneshot::channel();
        let (verdict_tx, verdict) = oneshot::channel();
        let server_eou = Arc::new(AtomicBool::new(false));
        let mic_off = self.mic_off.clone();
        let stream_eou = server_eou.clone();
        let task = tokio::spawn(async move {
            utterance(before, eou, live, audio_tx, mic_off, stream_eou, phrase_tx).await;
        });
        let spot = Spot {
            word,
            audio,
            phrase,
            verdict,
            server_eou,
        };
        (spot, verdict_tx, task.abort_handle())
    }
}

fn setting(sounding: Sounding) -> Setting {
    if sounding.heeding() == Some(Heeding::Ring) {
        Setting::AfterRing
    } else if sounding.playing {
        Setting::Ducked
    } else {
        Setting::Quiet
    }
}

/// `pcm`, the audio just before the phrase, and `live` up to the end of
/// speech, each block passed on to `audio` too. Whoever closes `audio` has
/// heard enough, and the phrase ends: command words wait for its end.
///
/// When `server_eou` is set (streaming to Alice Uniproxy), local 700 ms silence
/// hangover does not cut the user off mid-sentence: audio keeps flowing until
/// the server closes `audio` or the safety cap (`End::TooLong`) is reached.
async fn utterance(
    mut pcm: Vec<i16>,
    mut eou: eou::Detector,
    mut live: broadcast::Receiver<Block>,
    audio: mpsc::UnboundedSender<Block>,
    mic_off: watch::Receiver<bool>,
    server_eou: Arc<AtomicBool>,
    phrase_tx: oneshot::Sender<Result<Phrase, String>>,
) {
    let mut phrase_tx = Some(phrase_tx);
    let _ = audio.send(pcm.as_slice().into());
    let finish = |tx: &mut Option<oneshot::Sender<Result<Phrase, String>>>,
                  said: Result<Phrase, String>| {
        if let Ok(ref said) = said {
            let (listened, speech) = (said.listened.as_millis(), said.speech.as_millis());
            log(format_args!(
                "phrase of {listened} ms, speech {speech} ms: {:?}",
                said.end
            ));
        }
        if let Some(tx) = tx.take() {
            let _ = tx.send(said);
        }
    };
    loop {
        let block = match next(&mut live).await {
            Ok(block) => block,
            Err(err) => {
                finish(&mut phrase_tx, Err(err));
                return;
            }
        };
        if *mic_off.borrow() {
            finish(&mut phrase_tx, Err("microphones off".into()));
            return;
        }
        pcm.extend_from_slice(&block);
        let end = eou.push(&block);
        let closed = audio.send(block).is_err();
        let streaming = server_eou.load(Ordering::Relaxed);
        if closed {
            finish(
                &mut phrase_tx,
                Ok(Phrase {
                    pcm,
                    end: end.unwrap_or(End::Silence),
                    listened: eou.listened(),
                    speech: eou.speech(),
                }),
            );
            return;
        }
        let Some(end) = end else { continue };
        if streaming {
            match end {
                // Keep streaming until server EOU closes `audio` or TooLong.
                End::Silence => continue,
                // Notify turn::whole so it can cancel if server heard nothing,
                // while keeping `audio` open in case quiet speech was already heard.
                End::NoSpeech => {
                    finish(
                        &mut phrase_tx,
                        Ok(Phrase {
                            pcm: pcm.clone(),
                            end,
                            listened: eou.listened(),
                            speech: eou.speech(),
                        }),
                    );
                    continue;
                }
                End::TooLong => {}
            }
        }
        finish(
            &mut phrase_tx,
            Ok(Phrase {
                pcm,
                end,
                listened: eou.listened(),
                speech: eou.speech(),
            }),
        );
        return;
    }
}

pub async fn next(live: &mut broadcast::Receiver<Block>) -> Result<Block, String> {
    match tokio::time::timeout(STALL, live.recv()).await {
        Ok(block) => block.map_err(|err| err.to_string()),
        Err(_) => Err("stream stalled".into()),
    }
}

/// The spotters on the microphone's stream.
pub struct Ears {
    listener: Arc<Listener>,
    models: Vec<Ear>,
    /// The words heard without a wake word, run only while
    /// [`Sounding::heeding`].
    commands: Option<Detector>,
    /// The phrase after the last wake word: a command in it is no command
    /// word.
    phrase: Option<AbortHandle>,
    off: bool,
}

struct Ear {
    detector: Detector,
    verifier: Option<Arc<Verifier>>,
    doubtful: bool,
}

impl Ears {
    /// Runs until nobody hears it; blocks the thread. Needs the context of a
    /// runtime.
    pub fn run(
        listener: Arc<Listener>,
        dir: &Path,
        mut words: watch::Receiver<Vec<String>>,
        mut live: broadcast::Receiver<Block>,
        deaf: &watch::Sender<Vec<String>>,
    ) {
        let load = |names: &[String]| {
            let (models, failed) = load(dir, names);
            deaf.send_replace(failed);
            models
        };
        let mut ears = Self {
            models: load(&words.borrow_and_update()),
            commands: commands(),
            listener,
            phrase: None,
            off: false,
        };
        while !ears.listener.out.is_closed() {
            match live.blocking_recv() {
                Ok(block) => ears.hear(&block),
                Err(RecvError::Lagged(n)) => {
                    log(format_args!("wake: {n} blocks behind, starting over"));
                    ears.reset();
                }
                Err(RecvError::Closed) => return,
            }
            if words.has_changed().unwrap_or(false) {
                ears.models = load(&words.borrow_and_update());
            }
        }
    }

    fn reset(&mut self) {
        let models = self.models.iter_mut().map(|ear| &mut ear.detector);
        models.chain(&mut self.commands).for_each(Detector::reset);
    }

    fn hear(&mut self, block: &[i16]) {
        if *self.listener.mic_off.borrow() {
            self.off = true;
            return;
        }
        if std::mem::take(&mut self.off) {
            self.reset();
            // What was said with the microphones off is in no phrase.
            self.listener.mic.reset();
        }
        for ear in &mut self.models {
            for hit in ear.detector.push(block) {
                let (word, score) = (hit.word, hit.score);
                log(format_args!("wake: «{word}» heard, score {score:.2}"));
                let suspect = Suspect {
                    word,
                    verifier: ear.verifier.clone(),
                    doubtful: ear.doubtful,
                };
                self.phrase = self.listener.take(Some(suspect));
            }
        }
        self.hear_commands(block);
    }

    fn hear_commands(&mut self, block: &[i16]) {
        let Some(commands) = &mut self.commands else {
            return;
        };
        let in_phrase = self.phrase.as_ref().is_some_and(|p| !p.is_finished());
        if in_phrase || self.listener.sounding.borrow().heeding().is_none() {
            commands.reset();
            return;
        }
        for hit in commands.push(block) {
            if let Some(word) = command(&hit.word) {
                log(format_args!("wake: command «{}»", hit.word));
                let _ = self.listener.out.send(Heard::Word(word));
            }
        }
    }
}

/// The models of `names`, and the names of those that do not load.
fn load(dir: &Path, names: &[String]) -> (Vec<Ear>, Vec<String>) {
    let (mut models, mut failed) = (Vec::new(), Vec::new());
    for name in names {
        match ear(dir, name) {
            Ok(ear) => models.push(ear),
            Err(err) => {
                log(format_args!("wake: {name}: {err:#}"));
                failed.push(name.clone());
            }
        }
    }
    let words: Vec<&str> = models
        .iter()
        .flat_map(|ear| ear.detector.words.iter().map(|w| w.name.as_str()))
        .collect();
    if words.is_empty() {
        log(format_args!(
            "wake: no model, only the action button listens"
        ));
    } else {
        log(format_args!("wake: listening for {words:?}"));
    }
    (models, failed)
}

/// `name` is a stock model or the folder of one.
fn ear(dir: &Path, name: &str) -> Result<Ear> {
    let path = Path::new(name);
    let folder = if path.components().count() == 1 {
        model::folder(&format!("activation/{name}"))
    } else {
        path.to_owned()
    };
    let doubtful = path.file_name().is_some_and(|n| n == DOUBTFUL);
    let detector = Detector::load(&folder)?;
    let (helper, second) = (dir.join(HELPER), folder.join("verifier-model"));
    let verifier = if !doubtful && helper.is_file() && second.is_dir() {
        verifier(&second, &helper)
    } else {
        None
    };
    Ok(Ear {
        detector,
        verifier,
        doubtful,
    })
}

fn verifier(dir: &Path, helper: &Path) -> Option<Arc<Verifier>> {
    match Verifier::load(dir, helper) {
        Ok(verifier) => Some(Arc::new(verifier)),
        Err(err) => {
            log(format_args!("wake: {}: {err:#}", dir.display()));
            None
        }
    }
}

fn commands() -> Option<Detector> {
    match Detector::load(&model::folder("command")) {
        Ok(mut detector) => {
            detector.words.retain(|w| command(&w.name).is_some());
            Some(detector)
        }
        Err(err) => {
            log(format_args!("wake: no command words: {err:#}"));
            None
        }
    }
}

fn command(word: &str) -> Option<Word> {
    Some(match word {
        "стоп" | "хватит" => Word::Stop,
        "пауза" => Word::Pause,
        "продолжи" | "играй" => Word::Resume,
        "тише" => Word::Quieter,
        "громче" => Word::Louder,
        "дальше" | "следующий" => Word::Next,
        "назад" | "предыдущий" => Word::Previous,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use stationd_core::{KEEP, Phase};
    use tokio::sync::mpsc::error::TryRecvError;

    use super::*;
    use crate::testing::{hears, recording};

    const MUSIC: Sounding = Sounding {
        phase: Phase::Idle,
        playing: true,
    };

    struct Room {
        mic: Mic,
        ears: Ears,
        sounding: watch::Sender<Sounding>,
        mic_off: watch::Sender<bool>,
        heard: mpsc::UnboundedReceiver<Heard>,
    }

    /// A speaker whose only wake word is «алиса» and whose only command is
    /// `command`, both heard in any audio.
    fn room(sounding: Sounding, command: Option<&str>, check: Check) -> Room {
        let mic = Mic::new();
        let (sounding, s) = watch::channel(sounding);
        let (mic_off, off) = watch::channel(false);
        let (out, heard) = mpsc::unbounded_channel();
        let ears = Ears {
            listener: Arc::new(Listener {
                mic: mic.clone(),
                sounding: s,
                mic_off: off,
                check,
                out,
            }),
            models: vec![Ear {
                detector: Detector::hears_all("алиса"),
                verifier: None,
                doubtful: false,
            }],
            commands: command.map(Detector::hears_all),
            phrase: None,
            off: false,
        };
        Room {
            mic,
            ears,
            sounding,
            mic_off,
            heard,
        }
    }

    impl Room {
        async fn sound(&mut self, level: i16, blocks: usize) {
            for _ in 0..blocks {
                let block = [level; 512];
                self.mic.push(&block);
                self.ears.hear(&block);
                tokio::task::yield_now().await;
            }
        }

        fn spot(&mut self) -> Spot {
            match self.heard.try_recv() {
                Ok(Heard::Spot(spot)) => spot,
                other => panic!("{other:?}"),
            }
        }

        fn nothing(&mut self) -> bool {
            matches!(self.heard.try_recv(), Err(TryRecvError::Empty))
        }
    }

    #[tokio::test]
    async fn in_silence_the_verdict_comes_while_the_phrase_is_heard() {
        for (hears_it, said) in [("алиса", true), ("радио", false)] {
            let mut room = room(Sounding::default(), None, hears(Ok(hears_it)));
            room.sound(1000, 2).await;
            let mut spot = room.spot();
            assert_eq!(spot.word.as_deref(), Some("алиса"));
            assert!(spot.verdict.try_recv().is_err(), "not told yet");
            assert!(spot.audio.try_recv().is_ok());
            room.sound(1000, 12).await;
            assert_eq!(spot.verdict.await, Ok(said));
        }
    }

    #[tokio::test]
    async fn while_busy_the_verdict_comes_first() {
        for phase in [Phase::Speaking, Phase::Thinking] {
            let busy = Sounding {
                phase,
                playing: false,
            };
            let mut room = room(busy, None, hears(Ok("алиса")));
            room.sound(1000, 2).await;
            assert!(room.nothing(), "held until the verdict");
            room.sound(1000, 12).await;
            assert_eq!(room.spot().verdict.await, Ok(true));
        }
    }

    #[tokio::test]
    async fn a_false_word_over_music_sends_nothing() {
        let mut room = room(MUSIC, Some("тише"), hears(Ok("радио")));
        room.sound(1000, 14).await;
        assert!(room.ears.phrase.as_ref().unwrap().is_finished());
        let heard = room.heard.try_recv();
        assert!(matches!(heard, Ok(Heard::Word(Word::Quieter))), "{heard:?}");
        assert!(room.nothing());
    }

    #[tokio::test]
    async fn a_word_over_music_is_accepted_when_nobody_can_check_it() {
        let mut room = room(MUSIC, None, hears(Err("nobody runs")));
        room.sound(1000, 14).await;
        assert_eq!(room.spot().word.as_deref(), Some("алиса"));
    }

    #[tokio::test]
    async fn a_doubtful_word_is_checked_first_in_silence_too() {
        let mut room = room(Sounding::default(), None, hears(Ok("джарвис")));
        room.ears.models[0].doubtful = true;
        room.sound(1000, 14).await;
        assert!(room.nothing());
    }

    #[tokio::test]
    async fn command_words_need_something_to_act_on() {
        let mut room = room(MUSIC, Some("дальше"), hears(Err("")));
        room.ears.models.clear();
        room.sound(1000, 4).await;
        let heard = room.heard.try_recv();
        assert!(matches!(heard, Ok(Heard::Word(Word::Next))), "{heard:?}");
        let mut quiet = self::room(Sounding::default(), Some("дальше"), hears(Err("")));
        quiet.ears.models.clear();
        quiet.sound(1000, 4).await;
        assert!(quiet.nothing());
    }

    /// «Алиса, следующий трек» must not skip two of them.
    #[tokio::test]
    async fn a_command_in_a_phrase_is_not_a_command_word() {
        let mut room = room(MUSIC, Some("следующий"), hears(Ok("алиса")));
        room.sound(1000, 14).await;
        room.spot();
        assert!(room.nothing());
    }

    #[tokio::test]
    async fn nothing_is_heard_with_the_microphones_off() {
        let mut room = room(MUSIC, Some("стоп"), hears(Err("")));
        room.mic_off.send_replace(true);
        room.sound(1000, 14).await;
        assert!(room.ears.listener.take(None).is_none());
        assert!(room.nothing());
        room.mic_off.send_replace(false);
        room.sounding.send_replace(Sounding::default());
        room.ears.models.clear();
        room.sound(5, 1).await;
        assert!(room.mic.cut().tail.is_empty(), "nor kept for a phrase");
    }

    #[tokio::test]
    async fn switching_the_microphones_off_ends_the_phrase() {
        let mut room = room(Sounding::default(), None, hears(Err("")));
        room.sound(1000, 4).await;
        let spot = room.spot();
        room.mic_off.send_replace(true);
        room.sound(1000, 1).await;
        assert_eq!(spot.phrase.await.unwrap().unwrap_err(), "microphones off");
    }

    #[tokio::test]
    async fn a_phrase_nobody_hears_ends() {
        let mut room = room(MUSIC, Some("стоп"), hears(Ok("алиса")));
        room.mic.push(&[1000; 512]);
        room.ears.listener.take(None).unwrap();
        let Spot { audio, phrase, .. } = room.spot();
        drop(audio);
        room.sound(1000, 1).await;
        assert_eq!(phrase.await.unwrap().unwrap().end, End::Silence);
    }

    #[tokio::test]
    async fn the_button_starts_a_phrase_but_not_without_audio() {
        let mut room = room(Sounding::default(), None, hears(Ok("радио")));
        let listener = room.ears.listener.clone();
        assert!(listener.take(None).is_none(), "the microphones are silent");
        room.mic.push(&[1000; 512]);
        listener.take(None).unwrap();
        let spot = room.spot();
        assert_eq!(spot.word, None);
        assert!(spot.verdict.await.is_err(), "nobody doubts the button");
    }

    fn quiet(before: &[i16]) -> eou::Detector {
        eou::Detector::new(before, Setting::Quiet)
    }

    #[tokio::test]
    async fn takes_the_phrase_from_the_stream() {
        let pcm = recording(include_bytes!("eou/fixtures/quiet_command.ogg"));
        let (before, after) = pcm.split_at(samples(KEEP));
        let before = &before[before.len() - samples(PRE_ROLL)..];
        let (tx, live) = broadcast::channel(64);
        let (audio, mut heard) = mpsc::unbounded_channel();
        let (phrase_tx, phrase) = oneshot::channel();
        let eou = quiet(&pcm[..samples(KEEP)]);
        let on = watch::channel(false).1;
        let server_eou = Arc::new(AtomicBool::new(false));
        tokio::spawn(utterance(
            before.to_vec(),
            eou,
            live,
            audio,
            on,
            server_eou,
            phrase_tx,
        ));
        for block in after.chunks(512) {
            let _ = tx.send(Arc::from(block));
            tokio::task::yield_now().await;
        }
        let phrase = phrase.await.unwrap().unwrap();
        assert_eq!(phrase.end, End::Silence);
        let taken = samples(PRE_ROLL + phrase.listened);
        assert!(phrase.pcm.len().abs_diff(taken) < 512);
        assert!(phrase.pcm.starts_with(before));
        let mut blocks = Vec::new();
        while let Some(block) = heard.recv().await {
            blocks.extend_from_slice(&block);
        }
        assert_eq!(blocks, phrase.pcm);
    }

    #[tokio::test(start_paused = true)]
    async fn a_stalled_stream_ends_the_phrase() {
        let (_tx, live) = broadcast::channel(64);
        let audio = mpsc::unbounded_channel().0;
        let (phrase_tx, phrase) = oneshot::channel();
        let on = watch::channel(false).1;
        utterance(
            Vec::new(),
            quiet(&[]),
            live,
            audio,
            on,
            Arc::new(AtomicBool::new(false)),
            phrase_tx,
        )
        .await;
        assert_eq!(phrase.await.unwrap().unwrap_err(), "stream stalled");
    }

    #[tokio::test]
    async fn server_eou_keeps_streaming_past_local_hangover_until_audio_closes() {
        let (tx, live) = broadcast::channel(128);
        let (audio, mut heard) = mpsc::unbounded_channel();
        let (phrase_tx, mut phrase) = oneshot::channel();
        let on = watch::channel(false).1;
        let server_eou = Arc::new(AtomicBool::new(true));
        let task = tokio::spawn(utterance(
            Vec::new(),
            quiet(&[0; 32_000]),
            live,
            audio,
            on,
            server_eou,
            phrase_tx,
        ));
        // 300 ms of speech, then 1 s of pause (> 700 ms local hangover), then more speech.
        for _ in 0..10 {
            tx.send(Arc::from([8_000i16; 512])).unwrap();
            tokio::task::yield_now().await;
        }
        for _ in 0..32 {
            tx.send(Arc::from([0i16; 512])).unwrap();
            tokio::task::yield_now().await;
        }
        assert!(
            phrase.try_recv().is_err(),
            "local hangover must not end streaming turn"
        );
        tx.send(Arc::from([8_000i16; 512])).unwrap();
        tokio::task::yield_now().await;
        // Drain what arrived and close `heard` (simulating server EOU).
        let mut received = 0;
        while let Ok(block) = heard.try_recv() {
            received += block.len();
        }
        assert!(received >= 43 * 512);
        drop(heard);
        tx.send(Arc::from([0i16; 512])).unwrap();
        task.await.unwrap();
        assert_eq!(phrase.await.unwrap().unwrap().end, End::Silence);
    }

    #[test]
    fn a_ring_sets_the_room_even_over_music() {
        let ringing = Sounding {
            phase: Phase::Ringing { alarm: true },
            playing: true,
        };
        assert_eq!(setting(ringing), Setting::AfterRing);
        assert_eq!(setting(MUSIC), Setting::Ducked);
        assert_eq!(setting(Sounding::default()), Setting::Quiet);
    }
}
