//! What Alice is asked, and what is done with her answers.

use std::sync::Arc;
use std::time::Duration;

use stationd_core::{Blocks, Command, MIC_RATE, Pcm, PcmTx, Phase, ProviderError, Speaker, Stream};
use stationd_helpers::audio::{OPUS_RATE, OggReader, OggWriter, encode_ogg_opus};
use stationd_helpers::journal::log;
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;

use crate::actions::{Act, parse};
use crate::live::{Asked, Live};
use crate::proto::server::{AliceResponse, Event};
use crate::request::{self, Query};
use crate::session::{Msg, Request};
use crate::{Reply, TurnEvent};

/// For each message once the phrase is over.
const ANSWER_WAIT: Duration = Duration::from_secs(20);
/// The cloud may send no answer to a phrase it heard no words in.
const EMPTY_ANSWER_WAIT: Duration = Duration::from_secs(2);
/// With neither a sound of the phrase nor a word of the cloud.
const PHRASE_WAIT: Duration = Duration::from_secs(60);
/// Weather and news come after an answer without words.
const DEFERRED_WAIT: Duration = Duration::from_secs(3);
const SPEECH_WAIT: Duration = Duration::from_secs(10);
/// After it the alarm rings with the stock sound.
const MELODY_WAIT: Duration = Duration::from_secs(8);
const SAY_STARTS: Duration = Duration::from_secs(3);
const SAY_ENDS: Duration = Duration::from_secs(60);

/// Alice could not do it, or did something else: another model may do better.
const DECLINES: [&str; 8] = [
    "не умею",
    "не могу",
    "не знаю как",
    "не знаю, как",
    "у вас нет",
    "не нашла",
    "не получилось",
    "пока не",
];

type HearTx = mpsc::UnboundedSender<Result<(String, bool), ProviderError>>;

#[derive(Default)]
struct Answer {
    text: String,
    /// The text is meant for the ear, not only for a screen.
    aloud: bool,
    listen: bool,
    /// By the names of the directives; `None` for one stationd does not know.
    acts: Vec<(String, Option<Act>)>,
}

impl Answer {
    fn of(response: AliceResponse) -> Self {
        let directives = response.response.iter().flat_map(|r| &r.directives);
        let voice = response.voice_response.as_ref();
        let words = voice.and_then(|v| v.output_speech.as_ref());
        let mut acts: Vec<_> = directives.map(|d| (d.name.clone(), parse(d))).collect();
        // A new stream drops the queue of the one before it, not its own.
        acts.sort_by_key(|(_, act)| matches!(act, Some(Act::Queue(_))));
        Self {
            text: response.text(),
            aloud: has_speech(&response) || words.is_some_and(|w| !w.text.is_empty()),
            listen: voice.is_some_and(|v| v.should_listen),
            acts,
        }
    }

    fn level(&self) -> Option<u8> {
        self.acts.iter().find_map(|(_, act)| match act {
            Some(Act::Speech { level }) => *level,
            _ => None,
        })
    }
}

/// The stock recognizer starts 80 ms before the hit
/// (`spotterSubscribePointShiftMs`).
const AFTER_WORD: usize = MIC_RATE as usize * 80 / 1000;

/// A phrase on its way to the cloud; `None` once it is over. Whoever records
/// it listens on for as long as its blocks are held.
struct Phrase(Option<(Blocks, OggWriter)>);

impl Phrase {
    fn new(audio: Blocks, request: &Request) -> Result<Self, ProviderError> {
        Ok(Self(Some((audio, OggWriter::new(request.stream())?))))
    }

    /// Sends the wake word by itself, `before` and what the phrase has of it,
    /// for the cloud to judge: a whole Ogg stream and the mark of its end. What
    /// follows is a stream of its own.
    async fn word(&mut self, mut before: Vec<i16>, request: &Request) -> Result<(), ProviderError> {
        let Some((audio, ogg)) = &mut self.0 else {
            return Ok(());
        };
        let pre_roll = audio.recv().await.unwrap_or_default();
        let (word, rest) = pre_roll.split_at(pre_roll.len().saturating_sub(AFTER_WORD));
        before.extend_from_slice(word);
        request.sound(&encode_ogg_opus(&before, MIC_RATE, request.stream())?);
        request.spotter_end();
        request.sound(&ogg.push(rest, MIC_RATE)?);
        Ok(())
    }

    /// Sends the phrase as it is spoken until a message comes.
    async fn next(
        &mut self,
        request: &mut Request,
        answer_wait: Duration,
    ) -> Result<Msg, ProviderError> {
        while let Some((audio, ogg)) = &mut self.0 {
            tokio::select! {
                block = audio.recv() => match block {
                    Some(pcm) => request.sound(&ogg.push(&pcm, MIC_RATE)?),
                    None => self.end(request)?,
                },
                msg = request.next(Instant::now() + PHRASE_WAIT) => return msg,
            }
        }
        request.next(Instant::now() + answer_wait).await
    }

    /// The rest of the sound is not needed.
    fn end(&mut self, request: &Request) -> Result<(), ProviderError> {
        if let Some((_, ogg)) = self.0.take() {
            request.sound(&ogg.finish()?);
            request.end_sound();
        }
        Ok(())
    }
}

/// The speech of a turn, given on as it comes.
struct Speech {
    ogg: OggReader,
    pcm: PcmTx,
    played: oneshot::Receiver<()>,
}

/// What has come of a turn.
struct Turn<'a> {
    live: &'a Arc<Live>,
    events: &'a mpsc::UnboundedSender<TurnEvent>,
    heard: String,
    /// The phrase was recognized to its end, and no answer has begun since.
    wordless: bool,
    answer: Option<Answer>,
    speech: Option<Speech>,
    /// The speech may be over before the answer is here.
    speech_closed: bool,
    /// A stream was started before the speech.
    media: bool,
}

enum After {
    More,
    /// All of the answer is here.
    Whole,
    Rejected,
}

impl Turn<'_> {
    fn tell(&self, event: TurnEvent) {
        let _ = self.events.send(event);
    }

    fn take(
        &mut self,
        msg: Msg,
        phrase: &mut Phrase,
        request: &Request,
    ) -> Result<After, ProviderError> {
        match msg {
            Msg::Event(Event::SpotterValidation(v)) if self.answer.is_none() => {
                if v.result == 0 || v.canceled_cause_of_multiactivation {
                    return Ok(After::Rejected);
                }
                self.tell(TurnEvent::Validated);
            }
            Msg::Event(Event::AsrResult(result)) => {
                self.heard = result.text();
                let (text, last) = (self.heard.clone(), result.end_of_utt);
                self.wordless = last && text.is_empty();
                if !text.is_empty() || last {
                    self.tell(TurnEvent::Heard { text, last });
                }
                if last {
                    phrase.end(request)?;
                }
            }
            Msg::Event(Event::AliceResponse(response)) => {
                self.wordless = false;
                phrase.end(request)?;
                let speaks = has_speech(&response);
                let mut answer = Answer::of(*response);
                if !answer.text.is_empty() {
                    self.tell(TurnEvent::Text(answer.text.clone()));
                }
                // What comes before the speech, a volume say, is for it too.
                let speech = |(_, act): &(_, _)| matches!(act, Some(Act::Speech { .. }));
                if let Some(at) = answer.acts.iter().position(speech) {
                    for (name, act) in answer.acts.drain(..at) {
                        self.media |= matches!(act, Some(Act::Play(..)));
                        self.live.obey(&name, act);
                    }
                }
                self.answer = Some(answer);
                if (!speaks && self.speech.is_none()) || self.speech_closed {
                    return Ok(After::Whole);
                }
            }
            Msg::Event(Event::Deferred(deferred)) => {
                self.wordless = false;
                let text = deferred.answer.unwrap_or_default().text;
                if let Some(answer) = &mut self.answer
                    && !text.is_empty()
                {
                    answer.text.clone_from(&text);
                }
                self.tell(TurnEvent::Text(text));
            }
            Msg::Event(Event::TtsSpeak(_)) => {
                self.wordless = false;
                let level = self.answer.as_ref().and_then(Answer::level);
                self.speech = Some(begin_speech(self.events, level));
            }
            Msg::Audio(ogg) => {
                if let Some(speech) = &mut self.speech {
                    let samples = speech.ogg.push(&ogg)?;
                    let _ = speech.pcm.send(pcm(samples));
                }
            }
            Msg::Closed => {
                self.speech_closed = true;
                if self.answer.is_some() {
                    return Ok(After::Whole);
                }
            }
            Msg::Event(_) => {}
        }
        Ok(After::More)
    }
}

impl Live {
    pub fn voice_turn(
        self: &Arc<Self>,
        audio: Blocks,
        spotter: Option<(&'static str, Vec<i16>)>,
    ) -> mpsc::UnboundedReceiver<TurnEvent> {
        let (events, rx) = mpsc::unbounded_channel();
        let live = self.clone();
        self.runtime.spawn(async move {
            let last = tokio::select! {
                () = events.closed() => return,
                ended = live.whole_turn(audio, spotter, &events) => match ended {
                    Ok(listen_again) => TurnEvent::Done { listen_again },
                    Err(err) => TurnEvent::Failed(err),
                },
            };
            let _ = events.send(last);
        });
        rx
    }

    /// Whether to listen again.
    async fn whole_turn(
        self: &Arc<Self>,
        audio: Blocks,
        spotter: Option<(&str, Vec<i16>)>,
        events: &mpsc::UnboundedSender<TurnEvent>,
    ) -> Result<bool, ProviderError> {
        self.allowed()?;
        self.memory().no_follow_up = false;
        let word = spotter.as_ref().map(|(word, _)| *word);
        let mut request = self.open(&Query::Voice { spotter: word })?;
        let mut phrase = Phrase::new(audio, &request)?;
        if let Some((_, before)) = spotter {
            phrase.word(before, &request).await?;
        }
        let mut turn = Turn {
            live: self,
            events,
            heard: String::new(),
            wordless: false,
            answer: None,
            speech: None,
            speech_closed: false,
            media: false,
        };
        loop {
            let answer_wait = match turn.wordless {
                true => EMPTY_ANSWER_WAIT,
                false => ANSWER_WAIT,
            };
            let msg = match phrase.next(&mut request, answer_wait).await {
                Err(err) if turn.answer.is_some() => {
                    log(format_args!("alice: the answer broke off: {err}"));
                    break;
                }
                Err(ProviderError::Timeout) if turn.wordless => {
                    return Err(ProviderError::NoSpeech);
                }
                msg => msg?,
            };
            match turn.take(msg, &mut phrase, &request)? {
                After::More => {}
                After::Whole => break,
                After::Rejected => {
                    turn.tell(TurnEvent::Rejected);
                    return Ok(false);
                }
            }
        }
        let answer = turn.answer.unwrap_or_default();
        if turn.speech.is_none() && answer.text.is_empty() && answer.acts.is_empty() {
            return Err(match turn.heard.is_empty() {
                true => ProviderError::NoSpeech,
                false => no_answer(),
            });
        }
        // The sender of the sound goes here, which tells its end.
        let played = turn.speech.map(|speech| speech.played);
        Ok(self.finish(answer, played, turn.media).await)
    }

    /// Carries the directives out around the speech.
    async fn finish(
        self: &Arc<Self>,
        answer: Answer,
        mut played: Option<oneshot::Receiver<()>>,
        mut media: bool,
    ) -> bool {
        for (name, act) in answer.acts {
            media |= matches!(act, Some(Act::Play(..)));
            match act {
                Some(Act::Speech { .. }) => wait(&mut played).await,
                act => self.obey(&name, act),
            }
        }
        wait(&mut played).await;
        answer.listen && !media && !self.memory().no_follow_up && !self.speaker.state().mic_off
    }

    pub fn hear(
        self: &Arc<Self>,
        audio: Blocks,
    ) -> mpsc::UnboundedReceiver<Result<(String, bool), ProviderError>> {
        let (texts, rx) = mpsc::unbounded_channel();
        let live = self.clone();
        self.runtime.spawn(async move {
            tokio::select! {
                () = texts.closed() => {}
                heard = live.recognize(audio, &texts) => {
                    if let Err(err) = heard {
                        let _ = texts.send(Err(err));
                    }
                }
            }
        });
        rx
    }

    async fn recognize(&self, audio: Blocks, texts: &HearTx) -> Result<(), ProviderError> {
        let mut request = self.session()?.request(true, |_| request::recognize());
        let mut phrase = Phrase::new(audio, &request)?;
        loop {
            let Msg::Event(Event::AsrResult(result)) =
                phrase.next(&mut request, ANSWER_WAIT).await?
            else {
                continue;
            };
            let text = result.text();
            if result.end_of_utt {
                request.settle();
                phrase.end(&request)?;
                if text.is_empty() {
                    return Err(ProviderError::NoSpeech);
                }
            }
            let _ = texts.send(Ok((text, result.end_of_utt)));
            if result.end_of_utt {
                return Ok(());
            }
        }
    }

    pub async fn speak(
        &self,
        text: &str,
        voice: &str,
        speed: f64,
        out: &PcmTx,
    ) -> Result<(), ProviderError> {
        let session = self.session()?;
        let mut request = session.request(false, |_| request::synthesize(text, voice, speed));
        let mut ogg = OggReader::new();
        let mut sounded = false;
        loop {
            match request.next(Instant::now() + SPEECH_WAIT).await? {
                Msg::Audio(bytes) => {
                    let samples = ogg.push(&bytes)?;
                    if samples.is_empty() {
                        continue;
                    }
                    sounded = true;
                    if out.send(pcm(samples)).is_err() {
                        return Ok(());
                    }
                }
                Msg::Closed if sounded => return Ok(()),
                Msg::Closed => return Err(ProviderError::BadResponse("alice: no sound".into())),
                Msg::Event(_) => {}
            }
        }
    }

    pub async fn ask(
        self: &Arc<Self>,
        text: &str,
        act: bool,
        within: Duration,
    ) -> Result<Reply, ProviderError> {
        self.allowed()?;
        let answer = self
            .answer(&Query::Text(text), Instant::now() + within)
            .await?;
        if act {
            return self.act_on(answer);
        }
        if answer.text.is_empty() {
            return Err(no_answer());
        }
        Ok(Reply {
            text: answer.text,
            ..Reply::default()
        })
    }

    /// Whether an answer is taken at all is settled before its first act.
    fn act_on(self: &Arc<Self>, answer: Answer) -> Result<Reply, ProviderError> {
        let declined = |why: String| Err(ProviderError::Declined(why));
        let state = self.speaker.state();
        let mut acts = Vec::new();
        for (name, act) in answer.acts {
            match act {
                Some(Act::Speech { .. } | Act::Nothing) => {}
                Some(act) if self.can(&act, &state) => acts.push(act),
                _ => return declined(format!("the speaker cannot do {name}")),
            }
        }
        if answer.text.is_empty() && acts.is_empty() {
            return declined("no text".into());
        }
        let lower = answer.text.to_lowercase();
        if let Some(phrase) = DECLINES.iter().find(|phrase| lower.contains(**phrase)) {
            return declined(format!("she says «{phrase}»"));
        }
        let mut reply = Reply {
            text: answer.text,
            ..Reply::default()
        };
        let mut done = false;
        for act in acts {
            let plays = matches!(act, Act::Play(..) | Act::Do(Command::Resume));
            match self.carry_out(act) {
                Ok(()) => {
                    done = true;
                    reply.played |= plays;
                }
                Err(why) if !done => return declined(why),
                Err(why) => reply.failed = reply.failed.or(Some(why)),
            }
        }
        Ok(reply)
    }

    async fn answer(&self, query: &Query<'_>, by: Instant) -> Result<Answer, ProviderError> {
        let mut request = self.open(query)?;
        let mut answer: Option<Answer> = None;
        let mut until = by;
        loop {
            let msg = match request.next(until).await {
                Ok(msg) => msg,
                Err(err) => return answer.ok_or(err),
            };
            match (msg, &mut answer) {
                (Msg::Event(Event::AliceResponse(response)), _) => {
                    let speaks = has_speech(&response);
                    let found = Answer::of(*response);
                    // Of an act done in silence no words are to come.
                    let silent = !speaks && !found.acts.is_empty();
                    if !found.text.is_empty() || silent || matches!(query, Query::Action(_)) {
                        return Ok(found);
                    }
                    answer = Some(found);
                    until = by.min(Instant::now() + DEFERRED_WAIT);
                }
                (Msg::Event(Event::Deferred(deferred)), Some(answer)) => {
                    let whole = deferred.last || deferred.part == 0;
                    let text = deferred.answer.unwrap_or_default().text;
                    text.trim().clone_into(&mut answer.text);
                    if whole {
                        return Ok(std::mem::take(answer));
                    }
                }
                _ => {}
            }
        }
    }

    /// Asks beside the phrases; the speaker says the answer in its own voice.
    pub async fn settle(self: &Arc<Self>, asked: Asked) {
        let _turn = self.turn.lock().await;
        let (query, name) = match &asked {
            Asked::Text(text) => (Query::Text(text), text.as_str()),
            Asked::Action(action) => (Query::Action(action), action.name.as_str()),
        };
        if matches!(asked, Asked::Text(_)) && self.allowed().is_err() {
            return;
        }
        log(format_args!("alice: asked beside the phrases: {name}"));
        let mut answer = match self.answer(&query, Instant::now() + ANSWER_WAIT).await {
            Ok(answer) => answer,
            Err(err) => return log(format_args!("alice: {name}: {err}")),
        };
        if !answer.aloud {
            answer.text.clear();
        }
        for (name, act) in std::mem::take(&mut answer.acts) {
            match act {
                Some(Act::Speech { .. }) => self.say(&mut answer.text).await,
                act => self.obey(&name, act),
            }
        }
        self.say(&mut answer.text).await;
    }

    /// Until it is said: the music comes after «Включаю».
    async fn say(&self, text: &mut String) {
        if text.is_empty() {
            return;
        }
        if let Err(why) = self.run(Command::Say(std::mem::take(text))) {
            return log(format_args!("alice: say: {why}"));
        }
        let speaker = self.speaker.as_ref();
        if speaking(speaker, true, SAY_STARTS).await {
            speaking(speaker, false, SAY_ENDS).await;
        }
    }

    pub async fn alarm_melody(&self) -> Option<Stream> {
        let melody = self.memory().melody().cloned()?;
        let by = Instant::now() + MELODY_WAIT;
        let answer = self.answer(&Query::Action(&melody), by).await;
        let answer = answer
            .inspect_err(|err| log(format_args!("alice: the melody of the alarm: {err}")))
            .ok()?;
        let mut found = None;
        for (_, act) in answer.acts {
            match act {
                Some(Act::Play(stream, on)) => {
                    self.expect((*stream).clone(), *on);
                    found = Some(*stream);
                }
                Some(Act::Queue(next)) => self.memory().next = next,
                _ => {}
            }
        }
        found
    }

    fn allowed(&self) -> Result<(), ProviderError> {
        if self.memory().blocked {
            return Err(ProviderError::Declined("Alice is blocked".into()));
        }
        Ok(())
    }
}

fn begin_speech(events: &mpsc::UnboundedSender<TurnEvent>, level: Option<u8>) -> Speech {
    let (pcm, audio) = mpsc::unbounded_channel();
    let (told, played) = oneshot::channel();
    let _ = events.send(TurnEvent::Speech {
        audio,
        level,
        played: told,
    });
    Speech {
        ogg: OggReader::new(),
        pcm,
        played,
    }
}

/// Whoever plays the speech may also give it up.
async fn wait(played: &mut Option<oneshot::Receiver<()>>) {
    if let Some(played) = played.take() {
        let _ = played.await;
    }
}

/// Waits until the speaker speaks, or no longer does; whether it came to
/// that.
async fn speaking(speaker: &dyn Speaker, on: bool, within: Duration) -> bool {
    let mut changed = speaker.changed();
    let wait = async {
        while (speaker.state().phase == Phase::Speaking) != on {
            if changed.changed().await.is_err() {
                return;
            }
        }
    };
    tokio::time::timeout(within, wait).await.is_ok()
}

fn has_speech(response: &AliceResponse) -> bool {
    let voice = response.voice_response.as_ref();
    voice.is_some_and(|v| v.has_voice_response)
}

fn no_answer() -> ProviderError {
    ProviderError::BadResponse("alice: no answer".into())
}

fn pcm(samples: Vec<i16>) -> Pcm {
    Pcm {
        rate: OPUS_RATE,
        samples,
    }
}
