//! One turn: from the wake word to the end of the answer.

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::FutureExt;
use stationd_cloud::{Status, TurnEvent};
use stationd_core::{Blocks, End, Mic, Phase, Phrase, ProviderError, Speaker, Spot};
use stationd_helpers::journal::log;
use stationd_helpers::lock;
use stationd_hw::{Flash, Hold, Show};
use stationd_player::{Cue, Duck, Level, Playing};
use stationd_providers::fallback::ChainError;
use tokio::sync::{mpsc, oneshot};
use tokio::time::timeout;

use crate::brain::{Brain, Ctx};
use crate::clips::{BROKE, SORRY};
use crate::config::ALICE;
use crate::corpus::Utterance;
use crate::hear::{Heard, Whole, hear, nothing_said};
use crate::live_turn;
use crate::router::only_stops;
use crate::speak::speak;
use crate::station::Station;
use crate::think::think;
use crate::tone::{REASK, Style, analyze, judge, unsure};
use crate::trace::Trace;
use crate::turns::{Answerer, Outcome};

/// A stuck `aplay` must not keep the phrase from being answered.
const CUE_MAX: Duration = Duration::from_secs(2);
/// A word nobody here could check waits this long for the cloud to confirm it:
/// over a slow network the speaker must not seem deaf.
const VALIDATION_WAIT: Duration = Duration::from_secs(1);

/// Answers the phrase of `spot`; gives whether to listen again.
pub(crate) async fn run(b: Arc<Brain>, st: Arc<Station>, mic: Mic, spot: Spot) -> bool {
    let Spot {
        word,
        before,
        audio,
        phrase,
        verdict,
        server_eou,
    } = spot;
    // The phrase is taken meanwhile: a false word shows nothing at all.
    let verdict = verdict.await;
    if verdict == Ok(false) {
        log(format_args!("dropped, the wake word was not heard"));
        return false;
    }
    let live = b.live();
    let own = !live.config.models.is_empty();
    let talks = live.config.talks_live(word.as_deref());
    server_eou.store(!own && !talks, Ordering::Relaxed);
    let by = if own || talks {
        Answerer::Model
    } else {
        Answerer::Alice
    };
    let trace = Trace::new(Some(&b.turns), by);
    let c = Ctx {
        b: &b,
        live: &live,
        trace: &trace,
    };
    let turn = Turn::new(c, &st);
    b.manner.begin();
    if talks {
        let _duck = st.volume.duck();
        live_turn::talk(&turn, &mic, audio).await;
        return false;
    }
    let whole = whole_phrase(phrase);
    let status = b.cloud.status().borrow().clone();
    if !own && status != Status::Online {
        let _duck = st.volume.duck();
        turn.unavailable(status.text()).await;
        return false;
    }
    let word_known = word.as_deref().and_then(known_to_cloud);
    if let (false, Err(_), Some(word)) = (own, verdict, word_known) {
        return turn.whole(audio, whole, Some((word, before))).await;
    }
    let _duck = st.volume.duck();
    turn.enter(Phase::Listening);
    let answer = async {
        match own {
            true => turn.own(word.as_deref(), audio, whole).await,
            false => turn.whole(audio, whole, None).await,
        }
    };
    let ((), again) = tokio::join!(turn.cue(Cue::Listening), answer);
    again
}

/// The wake words the cloud can check: it would reject one of the user's own.
fn known_to_cloud(word: &str) -> Option<&'static str> {
    match word {
        "алиса" | "alisa" => Some("алиса"),
        "яндекс" | "yandex" => Some("яндекс"),
        _ => None,
    }
}

fn whole_phrase(phrase: oneshot::Receiver<Result<Phrase, String>>) -> Whole {
    let whole = async {
        let phrase = phrase.await.unwrap_or_else(|_| Err("no phrase".into()));
        phrase.map(Arc::new)
    };
    whole.boxed().shared()
}

/// Says `text` unasked; false when no voice could.
pub(crate) async fn say(b: &Brain, st: &Station, text: &str) -> bool {
    log(format_args!("saying {text}"));
    b.manner.begin();
    let live = b.live();
    let trace = Trace::new(None, Answerer::Clip);
    let c = Ctx {
        b,
        live: &live,
        trace: &trace,
    };
    let _duck = st.volume.duck();
    Turn::new(c, st).say(text).await.is_ok()
}

/// What to do with the words of a phrase.
#[derive(Debug, PartialEq)]
enum Admit<'a> {
    Go(&'a str),
    Silent(&'static str),
    /// Noise may have garbled it.
    Reask,
}

fn admit<'a>(heard: &'a Heard, word: Option<&str>, noisy: bool, playing: bool) -> Admit<'a> {
    let text = without_word(&heard.text, word);
    if text.is_empty() {
        return Admit::Silent("nothing but the wake word");
    }
    // A ring or an answer the wake word stops itself.
    if !playing && only_stops(text) {
        return Admit::Silent("nothing to stop");
    }
    match noisy && !heard.sure && unsure(text) {
        true => Admit::Reask,
        false => Admit::Go(text),
    }
}

/// The phrase begins a little before the wake event, so the word may be in it.
/// `word` is the name of its stock model; without one «Алиса» may still be said.
fn without_word<'a>(text: &'a str, word: Option<&str>) -> &'a str {
    let word = match word {
        None | Some("alisa") => "алиса",
        Some("yandex") => "яндекс",
        Some(other) => other,
    };
    let start = text.trim_start_matches(|c: char| !c.is_alphanumeric());
    let end = start
        .find(|c: char| !c.is_alphanumeric())
        .unwrap_or(start.len());
    match start[..end].to_lowercase() == word {
        true => start[end..].trim_start_matches(|c: char| !c.is_alphanumeric()),
        false => text.trim(),
    }
}

pub(crate) struct Turn<'a> {
    pub c: Ctx<'a>,
    pub st: &'a Station,
    light: Mutex<Option<Hold>>,
}

impl<'a> Turn<'a> {
    fn new(c: Ctx<'a>, st: &'a Station) -> Self {
        Self {
            c,
            st,
            light: Mutex::default(),
        }
    }

    pub fn enter(&self, phase: Phase) {
        self.st.phase(phase);
        let show = match phase {
            Phase::Listening => Show::Listening,
            Phase::Thinking => Show::Thinking,
            _ => Show::Speaking,
        };
        let light = self.st.leds.show(show);
        *lock(&self.light) = Some(light);
    }

    pub async fn cue(&self, cue: Cue) {
        let level = self.c.b.manner.level(false);
        let playing = self.st.output.cue(cue, level);
        let _ = timeout(CUE_MAX, playing.wait()).await;
    }

    /// Nobody answers, and no clip can say so.
    pub async fn unavailable(&self, why: &str) {
        self.c.trace.over(Outcome::Failed, why);
        self.st.leds.flash(Flash::Error);
        let cue = match self.st.output.has(Cue::Unavailable) {
            true => Cue::Unavailable,
            false => Cue::NoInternet,
        };
        // Words, longer than any other cue.
        let level = self.c.b.manner.level(false);
        let playing = self.st.output.cue(cue, level);
        let _ = timeout(CUE_MAX * 3, playing.wait()).await;
    }

    pub async fn cancel(&self, why: &str) {
        self.c.trace.over(Outcome::Dropped, why);
        self.st.leds.flash(Flash::Cancel);
        self.cue(Cue::Cancel).await;
    }

    /// Turns to thinking with the end of the phrase; comes back only when
    /// nothing was said.
    async fn silence(&self, phrase: &Whole) -> String {
        match phrase.clone().await {
            Ok(phrase) if phrase.end == End::NoSpeech => "silence".into(),
            Ok(_) => {
                self.said();
                std::future::pending().await
            }
            Err(err) => err,
        }
    }

    /// The phrase is over, by whoever tells it first; the answer may be quicker
    /// than that.
    fn said(&self) {
        if self.st.sounding().borrow().phase == Phase::Listening {
            self.enter(Phase::Thinking);
        }
    }

    /// The user's own chain answers.
    async fn own(&self, word: Option<&str>, audio: Blocks, phrase: Whole) -> bool {
        let playing = self.playing();
        let hearing = async {
            let heard = hear(self.c, audio, phrase.clone());
            tokio::join!(heard, self.measure(phrase.clone()))
        };
        let (heard, style) = tokio::select! {
            why = self.silence(&phrase) => {
                self.cancel(&why).await;
                return false;
            }
            both = hearing => both,
        };
        self.enter(Phase::Thinking);
        self.keep(&phrase, heard.as_ref().ok()).await;
        let trace = self.c.trace;
        let heard = match heard {
            Ok(heard) => heard,
            Err(err) if nothing_said(&err) => {
                trace.over(Outcome::Dropped, "no words");
                return false;
            }
            Err(err) => {
                self.apologize(&err).await;
                return false;
            }
        };
        trace.heard(&heard.text);
        match admit(&heard, word, style.noisy, playing) {
            Admit::Silent(why) => trace.over(Outcome::Dropped, why),
            Admit::Reask => {
                trace.answered(Answerer::Clip, REASK);
                match self.say(REASK).await {
                    Ok(()) => trace.over(Outcome::Dropped, "too noisy"),
                    Err(err) => self.apologize(&err).await,
                }
            }
            Admit::Go(text) => self.answer(text, &style, Some(&phrase)).await,
        }
        false
    }

    fn playing(&self) -> bool {
        self.st.state().now.is_some_and(|n| n.playing)
    }

    /// How the user speaks.
    async fn measure(&self, phrase: Whole) -> Style {
        let Ok(phrase) = phrase.await else {
            return Style::default();
        };
        let features = tokio::task::spawn_blocking(move || analyze(&phrase.pcm)).await;
        let Ok(features) = features else {
            return Style::default();
        };
        let tone = &self.c.b.tone;
        let style = judge(self.c.live.config.user_voice, &features, &tone.medians());
        if let Err(err) = tone.learn(&features) {
            log(format_args!("voice baseline: {err}"));
        }
        if style != Style::default() {
            self.c.trace.note(&format!("{style:?}"));
        }
        style
    }

    /// Keeps the phrase for training, when asked to.
    async fn keep(&self, phrase: &Whole, heard: Option<&Heard>) {
        if !self.c.live.config.record_phrases {
            return;
        }
        let Ok(phrase) = phrase.clone().await else {
            return;
        };
        let utterance = Utterance {
            message_id: self.c.trace.id(),
            at: jiff::Timestamp::now().to_string(),
            text: heard.map(|h| h.text.clone()),
            route: heard.map(|h| h.route.clone()),
            local_text: heard.and_then(|h| h.local.clone()),
            local_used: heard.is_some_and(|h| h.sure),
        };
        self.c.b.corpus.keep(phrase, utterance);
    }

    /// Speaks the answer while the model is still writing it.
    async fn answer(&self, text: &str, style: &Style, phrase: Option<&Whole>) {
        let (to, sentences) = mpsc::unbounded_channel();
        let speaking = self.voice(sentences, style, phrase);
        let thinking = think(self.c, text, style, to);
        let (thought, (playing, spoken)) = tokio::join!(thinking, speaking);
        let silent = playing.is_none();
        if let Some(playing) = playing {
            playing.wait().await;
        }
        let failed = match (thought, spoken) {
            (Ok(thought), spoken) => {
                self.c.trace.answered(thought.by, &thought.text);
                spoken.err().filter(|_| silent)
            }
            (Err(err), _) => Some(err),
        };
        match failed {
            Some(err) => self.apologize(&err).await,
            None => self.c.trace.over(Outcome::Ok, ""),
        }
    }

    /// Plays `sentences` as they come; without a sound there is nothing to wait
    /// for.
    async fn voice(
        &self,
        sentences: mpsc::UnboundedReceiver<String>,
        style: &Style,
        phrase: Option<&Whole>,
    ) -> (Option<Playing>, Result<(), ChainError>) {
        let mut playing = None;
        let spoken = speak(self.c, sentences, style, |level| {
            if let Some(Ok(phrase)) = phrase.and_then(|p| p.clone().now_or_never()) {
                self.st.adapt(&phrase.pcm);
            }
            self.enter(Phase::Speaking);
            let (pcm, sound) = mpsc::unbounded_channel();
            playing = Some(self.st.output.play(sound, level));
            pcm
        });
        let spoken = spoken.await;
        (playing, spoken)
    }

    async fn say(&self, text: &str) -> Result<(), ChainError> {
        let (to, sentences) = mpsc::unbounded_channel();
        let _ = to.send(text.to_owned());
        drop(to);
        let (playing, spoken) = self.voice(sentences, &Style::default(), None).await;
        if let Some(playing) = playing {
            playing.wait().await;
        }
        spoken
    }

    /// Explains the failure, in a clip or aloud, else with a sound of the
    /// firmware: never with silence.
    async fn apologize(&self, err: &ChainError) {
        let broke = err.0.iter().any(|a| a.error == ProviderError::NoCredits);
        let text = if broke { BROKE } else { SORRY };
        if self.say(text).await.is_err() {
            return self.unavailable(&err.to_string()).await;
        }
        self.c.trace.answered(Answerer::Clip, text);
        self.c.trace.over(Outcome::Failed, &err.to_string());
    }

    /// Alice takes the phrase with its sound and does herself what it asks for.
    /// With `spotter` the speaker shows nothing until she confirms the word.
    async fn whole(
        &self,
        audio: Blocks,
        phrase: Whole,
        spotter: Option<(&'static str, Vec<i16>)>,
    ) -> bool {
        let mut state = WholeState {
            activated: spotter.is_none(),
            ended_speech: false,
            duck: None,
            listening_cue: None,
        };
        let mut events = self.c.b.cloud.voice_turn(audio, spotter);
        let mut heard = String::new();
        let mut silence = std::pin::pin!(self.silence(&phrase).fuse());
        let mut validation_deadline = std::pin::pin!(tokio::time::sleep(VALIDATION_WAIT));
        let again = loop {
            let event = tokio::select! {
                () = &mut validation_deadline, if !state.activated => {
                    self.activate_listening(&mut state);
                    continue;
                }
                why = &mut silence => {
                    // The cloud may hear a voice too low for the speaker.
                    if heard.is_empty() {
                        self.give_up(&why, &mut state).await;
                        return false;
                    }
                    continue;
                }
                event = events.recv() => event,
            };
            let lost = || ProviderError::Transport("the link was lost".into());
            let event = event.unwrap_or_else(|| TurnEvent::Failed(lost()));
            if let Some(again) = self.happened(event, &phrase, &mut heard, &mut state).await {
                break again;
            }
        };
        if let Some(cue) = state.listening_cue.take() {
            let _ = timeout(CUE_MAX, cue.wait()).await;
        }
        if !heard.is_empty() {
            let heard = Heard {
                text: heard,
                route: ALICE.into(),
                ..Heard::default()
            };
            self.keep(&phrase, Some(&heard)).await;
        }
        again
    }

    /// Nothing is shown of a word that was not believed yet.
    async fn give_up(&self, why: &str, state: &mut WholeState) {
        state.listening_cue = None;
        match state.activated {
            true => self.cancel(why).await,
            false => self.c.trace.over(Outcome::Dropped, why),
        }
    }

    fn activate_listening(&self, state: &mut WholeState) {
        if state.activated {
            return;
        }
        state.activated = true;
        state.duck = Some(self.st.volume.duck());
        if state.ended_speech {
            self.enter(Phase::Thinking);
        } else {
            self.enter(Phase::Listening);
            let level = self.c.b.manner.level(false);
            state.listening_cue = Some(self.st.output.cue(Cue::Listening, level));
        }
    }

    /// Gives whether to listen again once the turn is over.
    async fn happened(
        &self,
        event: TurnEvent,
        phrase: &Whole,
        heard: &mut String,
        state: &mut WholeState,
    ) -> Option<bool> {
        let trace = self.c.trace;
        match event {
            TurnEvent::Validated => self.activate_listening(state),
            TurnEvent::Heard { text, last } => {
                // It comes before the word is confirmed, too.
                if !text.is_empty() {
                    trace.heard(&text);
                    *heard = text;
                }
                if last {
                    state.ended_speech = true;
                    if state.activated {
                        self.said();
                    }
                }
            }
            TurnEvent::Rejected => {
                let why = "the cloud did not hear the wake word";
                self.give_up(why, state).await;
                return Some(false);
            }
            TurnEvent::Text(text) => trace.answered(Answerer::Alice, &text),
            TurnEvent::Speech {
                audio,
                level,
                played,
            } => {
                state.ended_speech = true;
                self.activate_listening(state);
                state.listening_cue = None;
                if let Ok(Ok(phrase)) = timeout(Duration::from_millis(50), phrase.clone()).await {
                    self.st.adapt(&phrase.pcm);
                }
                self.enter(Phase::Speaking);
                let usual = || self.c.b.manner.level(false);
                let level = level.map_or_else(usual, Level::Fixed);
                self.st.output.play(audio, level).wait().await;
                let _ = played.send(());
            }
            TurnEvent::Done { listen_again } => {
                trace.over(Outcome::Ok, "");
                return Some(listen_again);
            }
            // Noise, or she is told to be silent: as if nothing was said.
            TurnEvent::Failed(err @ (ProviderError::NoSpeech | ProviderError::Declined(_))) => {
                state.listening_cue = None;
                trace.over(Outcome::Dropped, &err.to_string());
                return Some(false);
            }
            TurnEvent::Failed(err) => {
                state.listening_cue = None;
                self.unavailable(&err.to_string()).await;
                return Some(false);
            }
        }
        None
    }
}

/// What a turn of Alice's has shown so far.
struct WholeState {
    /// The wake word is believed.
    activated: bool,
    ended_speech: bool,
    duck: Option<Duck>,
    listening_cue: Option<Playing>,
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;

    use super::*;
    use crate::testing::{Fakes, phrase, station};
    use serde_json::json;
    use stationd_cloud::Reply;
    use stationd_cloud::testing::Said;
    use stationd_core::{Pcm, Transcript};
    use stationd_player::{Played, Sound};
    use stationd_providers::Completion;

    /// A phrase just said, and whether the wake word was in it.
    fn spot(end: End, verdict: bool) -> Spot {
        let pcm = vec![0; 1024];
        let (tx, phrase_rx) = oneshot::channel();
        tx.send(Ok(phrase(&pcm, end))).unwrap();
        let (told, verdict_rx) = oneshot::channel();
        told.send(verdict).unwrap();
        Spot {
            word: Some("alisa".into()),
            before: Vec::new(),
            audio: crate::brain::replay(&pcm),
            phrase: phrase_rx,
            verdict: verdict_rx,
            server_eou: Arc::new(AtomicBool::new(false)),
        }
    }

    /// What was played, the turn and whether to listen again.
    async fn turn(fakes: &mut Fakes, spot: Spot) -> (Vec<Played>, Option<crate::Turn>, bool) {
        let b = fakes.brain().await;
        let (st, played, _orders) = station(&fakes.dir);
        let again = run(b.clone(), Arc::new(st), Mic::new(), spot).await;
        let turn = b.turns.page(1, None).0.pop();
        let played = lock(&played).clone();
        (played, turn, again)
    }

    fn cues(played: &[Played]) -> Vec<Cue> {
        let cue = |p: &Played| match p.sound {
            Sound::Cue(cue) => Some(cue),
            Sound::Pcm(_) => None,
        };
        played.iter().filter_map(cue).collect()
    }

    fn heard(text: &str) -> Result<Transcript, ProviderError> {
        Ok(Transcript {
            text: text.into(),
            score: None,
        })
    }

    fn own() -> Fakes {
        Fakes::new(
            "turn-own",
            json!({"models": [{"provider": "p", "model": "m"}]}),
        )
    }

    #[tokio::test]
    async fn a_model_added_alone_answers_with_alice_for_ears_and_voice() {
        let mut fakes = own();
        fakes.cloud.hear = [Ok("Алиса, привет".into())].into();
        fakes.engines.chat = [Ok(Completion {
            text: "Привет!".into(),
            ..Completion::default()
        })]
        .into();
        let (played, turn, again) = turn(&mut fakes, spot(End::Silence, true)).await;
        let turn = turn.unwrap();
        assert_eq!((turn.by, turn.outcome), (Answerer::Model, Outcome::Ok));
        assert_eq!(
            (turn.text.as_str(), turn.answer.as_str()),
            ("Алиса, привет", "Привет!")
        );
        assert!(!again);
        assert_eq!(cues(&played), [Cue::Listening]);
        assert_eq!(played[1].sound, Sound::Pcm(vec![2; 480]));
        assert!(played[1].whole);
    }

    #[tokio::test]
    async fn a_word_nobody_said_shows_nothing_and_silence_is_cancelled() {
        let (played, turned, _) = turn(&mut own(), spot(End::Silence, false)).await;
        assert!(played.is_empty() && turned.is_none());
        for mut fakes in [own(), Fakes::new("turn-silence", json!({}))] {
            let (played, turned, _) = turn(&mut fakes, spot(End::NoSpeech, true)).await;
            assert!(cues(&played).contains(&Cue::Cancel));
            assert_eq!(turned.unwrap().outcome, Outcome::Dropped);
        }
    }

    #[tokio::test]
    async fn a_failure_is_told_whoever_is_left_to_tell_it() {
        let failed = || Err(ProviderError::Timeout);
        let mut fakes = own();
        fakes.cloud.hear = [Ok("привет".into())].into();
        let (played, turned, _) = turn(&mut fakes, spot(End::Silence, true)).await;
        let turned = turned.unwrap();
        assert_eq!(
            (turned.by, turned.outcome),
            (Answerer::Clip, Outcome::Failed)
        );
        assert_eq!(turned.answer, SORRY);
        assert_eq!(played.len(), 2);

        let mut fakes = own();
        fakes.cloud.hear = [Ok("привет".into())].into();
        fakes.cloud.speak = [failed(), failed()].into();
        fakes.cloud.ask = [Ok(Reply {
            text: "Привет.".into(),
            ..Reply::default()
        })]
        .into();
        let (played, turned, _) = turn(&mut fakes, spot(End::Silence, true)).await;
        assert_eq!(cues(&played).last(), Some(&Cue::Unavailable));
        assert_eq!(turned.unwrap().outcome, Outcome::Failed);
    }

    #[tokio::test]
    async fn garbage_from_a_recognizer_is_no_silence() {
        for (answer, outcome) in [
            (Err(ProviderError::NoSpeech), Outcome::Dropped),
            (
                Err(ProviderError::BadResponse("not JSON".into())),
                Outcome::Failed,
            ),
        ] {
            let mut fakes = own();
            fakes.cloud.hear = [answer].into();
            let (_, turned, _) = turn(&mut fakes, spot(End::Silence, true)).await;
            assert_eq!(turned.unwrap().outcome, outcome);
        }
    }

    #[tokio::test]
    async fn alice_takes_the_phrase_whole_without_own_models() {
        let mut fakes = Fakes::new("turn-whole", json!({}));
        let pcm = |sample| Pcm {
            rate: 48_000,
            samples: vec![sample],
        };
        fakes.cloud.turns = [vec![
            Said::Heard("кто там".into()),
            Said::Text("Кто где?".into()),
            Said::Speech {
                pcm: pcm(1),
                level: Some(2),
            },
            Said::Speech {
                pcm: pcm(3),
                level: None,
            },
            Said::Done { listen_again: true },
        ]]
        .into();
        let (played, turned, again) = turn(&mut fakes, spot(End::Silence, true)).await;
        assert!(again);
        let turned = turned.unwrap();
        assert_eq!(
            (turned.by, turned.answer.as_str()),
            (Answerer::Alice, "Кто где?")
        );
        assert_eq!(played[1].level, Level::Fixed(2));
        assert_eq!(played[2].level, Level::User { percent: 100 });
    }

    #[tokio::test]
    async fn without_a_session_the_firmware_says_so_at_once() {
        let mut fakes = Fakes::new("turn-offline", json!({}));
        fakes.cloud.status = Status::Offline("нет сети".into());
        let (played, turned, _) = turn(&mut fakes, spot(End::Silence, true)).await;
        assert_eq!(cues(&played), [Cue::Unavailable]);
        assert_eq!(turned.unwrap().error, "нет сети");
    }

    /// In a noisy room she tells the end of the phrase before the speaker does.
    #[tokio::test]
    async fn the_cloud_may_end_the_phrase_first() {
        let mut fakes = Fakes::new("turn-ended", json!({}));
        let done = Said::Done {
            listen_again: false,
        };
        fakes.cloud.turns = [vec![Said::Heard("который час".into()), done]].into();
        let b = fakes.brain().await;
        let (st, ..) = station(&fakes.dir);
        let st = Arc::new(st);
        let (_going_on, phrase) = oneshot::channel();
        let spot = Spot {
            phrase,
            ..spot(End::Silence, true)
        };
        run(b, st.clone(), Mic::new(), spot).await;
        assert_eq!(st.state().phase, Phase::Thinking);
    }

    /// A word nobody here could check.
    fn unchecked(word: &str) -> Spot {
        Spot {
            word: Some(word.into()),
            verdict: oneshot::channel().1,
            ..spot(End::Silence, true)
        }
    }

    #[tokio::test]
    async fn a_word_nobody_checked_shows_nothing_until_the_cloud_confirms_it() {
        let told = [Said::Heard("шум".into()), Said::Rejected];
        let mut fakes = Fakes::new("turn-rejected", json!({}));
        fakes.cloud.turns = [told.to_vec()].into();
        let (played, turned, again) = turn(&mut fakes, unchecked("алиса")).await;
        assert!(played.is_empty() && !again, "{played:?}");
        assert_eq!(turned.unwrap().outcome, Outcome::Dropped);

        let done = Said::Done {
            listen_again: false,
        };
        for (spot, told) in [
            (unchecked("алиса"), vec![Said::Validated, done.clone()]),
            // Nothing to wait for.
            (unchecked("джарвис"), vec![done.clone()]),
            (spot(End::Silence, true), vec![done]),
        ] {
            let mut fakes = Fakes::new("turn-validated", json!({}));
            fakes.cloud.turns = [told].into();
            let (played, turned, _) = turn(&mut fakes, spot).await;
            assert_eq!(cues(&played), [Cue::Listening]);
            assert_eq!(turned.unwrap().outcome, Outcome::Ok);
        }
    }

    #[tokio::test]
    async fn a_cloud_slow_to_confirm_the_word_is_not_waited_for() {
        let mut fakes = Fakes::new("turn-slow", json!({}));
        fakes.cloud.turns = [vec![Said::Rejected]].into();
        let b = fakes.brain().await;
        let (st, played, _orders) = station(&fakes.dir);
        let st = Arc::new(st);
        // The fake tells everything once the phrase is over.
        let (goes_on, audio) = mpsc::unbounded_channel();
        let (_phrase, phrase) = oneshot::channel();
        let spot = Spot {
            audio,
            phrase,
            ..unchecked("алиса")
        };
        let turn = tokio::spawn(run(b, st.clone(), Mic::new(), spot));
        tokio::time::sleep(VALIDATION_WAIT / 2).await;
        assert_eq!(st.state().phase, Phase::Idle);
        tokio::time::sleep(VALIDATION_WAIT).await;
        assert_eq!(st.state().phase, Phase::Listening);
        drop(goes_on);
        assert!(!turn.await.unwrap());
        assert_eq!(cues(&lock(&played)), [Cue::Listening, Cue::Cancel]);
    }

    #[tokio::test]
    async fn noise_the_cloud_hears_no_words_in_is_no_failure() {
        for err in [
            ProviderError::NoSpeech,
            ProviderError::Declined("Alice is blocked".into()),
        ] {
            let mut fakes = Fakes::new("turn-noise", json!({}));
            fakes.cloud.turns = [vec![Said::Failed(err)]].into();
            let (played, turned, _) = turn(&mut fakes, spot(End::Silence, true)).await;
            assert_eq!(cues(&played), [Cue::Listening]);
            assert_eq!(turned.unwrap().outcome, Outcome::Dropped);
        }
    }

    #[tokio::test]
    async fn phrases_are_kept_only_when_asked_for() {
        for keep in [false, true] {
            let config = json!({"models": [{"provider": "p", "model": "m"}],
                "hearing": [{"provider": "p"}], "record_phrases": keep});
            let mut fakes = Fakes::new("turn-keep", config);
            fakes.engines.hear = [heard("привет")].into();
            turn(&mut fakes, spot(End::Silence, true)).await;
            tokio::time::sleep(Duration::from_millis(100)).await;
            assert_eq!(fakes.dir.join("recordings/manifest.jsonl").exists(), keep);
        }
    }

    #[test]
    fn a_phrase_is_let_in_only_with_something_to_do() {
        let heard = |text: &str, sure| Heard {
            text: text.into(),
            sure,
            ..Heard::default()
        };
        let word = Some("alisa");
        let silent =
            |heard: &Heard, playing| matches!(admit(heard, word, false, playing), Admit::Silent(_));
        assert!(silent(&heard("Алиса.", true), false));
        assert!(silent(&heard("Алиса, стоп", true), false));
        assert!(!silent(&heard("Алиса, стоп", true), true));
        assert_eq!(admit(&heard("а?", false), word, true, false), Admit::Reask);
        assert_eq!(
            admit(&heard("а?", true), word, true, false),
            Admit::Go("а?")
        );
        assert_eq!(
            admit(&heard("а?", false), word, false, false),
            Admit::Go("а?")
        );
    }

    #[test]
    fn the_wake_word_that_was_said_is_left_out() {
        assert_eq!(without_word("Алиса, какая погода?", None), "какая погода?");
        assert_eq!(without_word("алиса", Some("alisa")), "");
        assert_eq!(without_word("Какая погода", None), "Какая погода");
        assert_eq!(without_word("Алисам привет", None), "Алисам привет");
        assert_eq!(without_word("Яндекс, стоп", Some("yandex")), "стоп");
        assert_eq!(without_word("Яндекс такси", None), "Яндекс такси");
    }
}
