//! A conversation with Gemini Live: the microphone goes to the model and its
//! voice comes back until the user has had enough.

use std::collections::{HashSet, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use futures_util::future::BoxFuture;
use futures_util::stream::FuturesUnordered;
use futures_util::{FutureExt, StreamExt};
use serde_json::{Value, json};
use stationd_core::{Block, Blocks, MIC_RATE, Mic, Pcm, PcmRx, PcmTx, Phase, ProviderError};
use stationd_player::{Cue, Playing};
use stationd_providers::gemini_live::{self, LiveCall, LiveEvent, LiveSetup, LiveSink, LiveStream};
use stationd_skills::ToolSet;
use tokio::sync::broadcast::{Receiver, error::RecvError};
use tokio::sync::mpsc;
use tokio::time::{Instant, interval, sleep, sleep_until, timeout_at};

use crate::brain::Ctx;
use crate::dialog::system_prompt;
use crate::turn::Turn;
use crate::turns::{Answerer, Outcome, StepStage};

/// 0.1 s.
const FRAME_SAMPLES: usize = MIC_RATE as usize / 10;
/// The end of the wake word, 80 ms.
const WORD_SAMPLES: usize = MIC_RATE as usize * 8 / 100;
/// Of what is said before the session is ready, the last 4 s.
const KEPT_SAMPLES: usize = MIC_RATE as usize * 4;
/// Alarms wait for the end, and it all costs money.
const LONGEST: Duration = Duration::from_secs(10 * 60);
/// A phrase or a tool without an end.
const STUCK_AFTER: Duration = Duration::from_secs(60);
/// The model has this long to begin its goodbye.
const GOODBYE_WITHIN: Duration = Duration::from_secs(3);
/// The room goes on sounding after an answer.
const ECHO_TAIL: Duration = Duration::from_millis(400);
const PING_EVERY: Duration = Duration::from_secs(5);
const END: &str = "end_conversation";

const HINT: &str = "Это живой голосовой разговор через умную колонку. Отвечай кратко и \
                    естественно, как по телефону, без списков и разметки. Если пользователь \
                    прощается или просит закончить разговор, вызови end_conversation.";

/// Ends with the lights, the sounds and the microphone let go, also when it is
/// dropped.
pub(crate) async fn talk(turn: &Turn<'_>, mic: &Mic, audio: Blocks) {
    let (c, began) = (turn.c, Instant::now());
    let config = &c.live.config.live;
    let (mut off, mut due) = (turn.st.mics(), turn.st.due.subscribe());
    let mut blocks = mic.live();
    let mut kept = said_already(audio);
    let set = c.b.skills.set();
    turn.enter(Phase::Listening);
    let connected = async {
        let engines = &c.live.engines;
        let endpoint = engines.live_endpoint(&config.provider, config.url.as_deref())?;
        gemini_live::connect(&endpoint, &setup(c, &set)).await
    };
    let connected = keeping(&mut blocks, &mut kept, connected);
    let (connected, ()) = tokio::join!(connected, turn.cue(Cue::Listening));
    let (sink, stream) = match connected {
        Ok(connected) => connected,
        Err(err) => return turn.unavailable(&err.to_string()).await,
    };
    let title = format!("{}/{}", config.provider, config.model);
    c.trace.step(StepStage::Model, &title, began, "connected");

    let idle = Duration::from_secs(config.idle_timeout_s);
    let mut talk = Talk {
        turn,
        set,
        idle,
        sink,
        stream,
        blocks,
        mic: kept,
        open: None,
        answers: VecDeque::new(),
        playing: None,
        heard_out: Instant::now(),
        echo_until: Instant::now(),
        until: Instant::now() + idle,
        ending: false,
        leaving: false,
        owed: false,
        tools: FuturesUnordered::new(),
        cancelled: HashSet::new(),
        heard: String::new(),
        said: String::new(),
    };
    let over = tokio::select! {
        over = talk.run() => over,
        Ok(_) = off.wait_for(|off| *off) => Ok(None),
        Ok(_) = due.wait_for(|due| *due) => Ok(None),
        () = sleep(LONGEST) => Ok(Some("it lasted too long")),
    };
    let Talk {
        sink, heard, said, ..
    } = talk;
    match over {
        Err(err) => turn.unavailable(&err.to_string()).await,
        Ok(why) => {
            sink.close().await;
            if heard.is_empty() && said.is_empty() {
                return turn.cancel(why.unwrap_or("nothing was said")).await;
            }
            c.trace.over(Outcome::Ok, "");
            if let Some(why) = why {
                c.trace.note(why);
                turn.cue(Cue::Cancel).await;
            }
        }
    }
}

/// What followed the wake word before anybody listened.
fn said_already(mut audio: Blocks) -> Vec<i16> {
    let mut pcm = Vec::new();
    while let Ok(block) = audio.try_recv() {
        pcm.extend_from_slice(&block);
    }
    pcm.drain(..WORD_SAMPLES.min(pcm.len()));
    pcm
}

/// Runs `work`, and keeps what is said meanwhile.
async fn keeping<T>(
    blocks: &mut Receiver<Block>,
    kept: &mut Vec<i16>,
    work: impl Future<Output = T>,
) -> T {
    let mut work = std::pin::pin!(work);
    loop {
        tokio::select! {
            done = &mut work => return done,
            Ok(block) = blocks.recv() => {
                kept.extend_from_slice(&block);
                kept.drain(..kept.len().saturating_sub(KEPT_SAMPLES));
            }
        }
    }
}

fn setup(c: Ctx<'_>, set: &ToolSet) -> LiveSetup {
    let config = &c.live.config;
    let own = config.live.prompt.as_deref().map(str::trim);
    let prompt = own.filter(|p| !p.is_empty()).unwrap_or(&config.prompt);
    let now = c.live.now();
    let mut tools = vec![json!({"type": "function", "function": {
        "name": END,
        "description": "Закончить разговор, когда пользователь прощается или просит об этом",
        "parameters": {"type": "object", "properties": {}},
    }})];
    if config.live.tools {
        tools.extend(set.definitions(None));
    }
    LiveSetup {
        model: config.live.model.clone(),
        prompt: format!(
            "{}\n\n{HINT} Сейчас {}.",
            system_prompt(prompt, &now),
            now.strftime("%H:%M")
        ),
        voice: config.live.voice.clone(),
        search: config.live.search,
        tools,
    }
}

struct Done {
    call: LiveCall,
    began: Instant,
    result: Result<String, String>,
}

struct Talk<'a> {
    turn: &'a Turn<'a>,
    set: Arc<ToolSet>,
    /// How long a silence ends the conversation.
    idle: Duration,
    sink: LiveSink,
    stream: LiveStream,
    blocks: Receiver<Block>,
    /// Not sent yet.
    mic: Vec<i16>,
    /// The answer that still comes.
    open: Option<PcmTx>,
    /// The answers after the one that plays.
    answers: VecDeque<PcmRx>,
    playing: Option<Playing>,
    /// When all the sound that has come is over.
    heard_out: Instant,
    echo_until: Instant,
    /// When it ends unless something happens.
    until: Instant,
    /// The user said goodbye.
    ending: bool,
    /// The server will close the session.
    leaving: bool,
    /// Some models end their turn with a call, and answer in another.
    owed: bool,
    tools: FuturesUnordered<BoxFuture<'static, Done>>,
    cancelled: HashSet<String>,
    heard: String,
    said: String,
}

impl Talk<'_> {
    /// Until it is over; tells why if nobody said goodbye.
    async fn run(&mut self) -> Result<Option<&'static str>, ProviderError> {
        let mut ping = interval(PING_EVERY);
        loop {
            tokio::select! {
                event = self.stream.next() => match event {
                    Some(event) => self.happened(event?),
                    None => {
                        self.hear_out().await;
                        return Ok((!self.ending).then_some("the server closed it"));
                    }
                },
                block = self.blocks.recv() => match block {
                    Ok(block) => self.hear(&block).await?,
                    Err(RecvError::Lagged(_)) => {}
                    Err(RecvError::Closed) => return Ok(Some("the microphone is gone")),
                },
                Some(done) = self.tools.next() => self.tell(done).await?,
                () = sounded(&mut self.playing) => self.played(),
                () = sleep_until(self.until) => return Ok(match (self.ending, self.leaving) {
                    (true, _) => None,
                    (_, true) => Some("the server is leaving"),
                    _ => Some("silence"),
                }),
                _ = ping.tick() => self.sink.ping().await?,
            }
        }
    }

    fn happened(&mut self, event: LiveEvent) {
        let now = Instant::now();
        match event {
            LiveEvent::Audio(pcm) => self.play(pcm, now),
            LiveEvent::Speaks(true) => self.wait(now + STUCK_AFTER),
            LiveEvent::Speaks(false) => self.wait(now + self.idle),
            LiveEvent::Heard(text) => {
                self.heard.push_str(&text);
                self.turn.c.trace.heard(self.heard.trim());
                self.wait(now + self.idle);
            }
            LiveEvent::Said(text) => {
                self.said.push_str(&text);
                let trace = self.turn.c.trace;
                trace.answered(Answerer::Model, self.said.trim());
            }
            LiveEvent::Interrupted => {
                (self.open, self.playing) = (None, None);
                self.answers.clear();
                self.silent();
            }
            LiveEvent::TurnComplete => {
                self.open = None;
                for text in [&mut self.heard, &mut self.said] {
                    if !text.is_empty() && !text.ends_with(' ') {
                        text.push(' ');
                    }
                }
                let owed = std::mem::take(&mut self.owed);
                if self.playing.is_none() && !owed && !self.ending {
                    self.silent();
                }
            }
            LiveEvent::Calls(calls) => {
                self.owed = true;
                if self.playing.is_none() {
                    self.turn.enter(Phase::Thinking);
                }
                self.wait(now + STUCK_AFTER);
                for call in calls {
                    self.call(call, now);
                }
            }
            LiveEvent::Cancelled(ids) => self.cancelled.extend(ids),
            LiveEvent::Leaving => {
                self.leaving = true;
                if self.playing.is_none() {
                    self.until = now;
                }
            }
        }
    }

    /// Lets the conversation go on until `by`, and until the answer is heard.
    fn wait(&mut self, by: Instant) {
        if !self.ending && !self.leaving {
            self.until = by.max(self.heard_out + self.idle);
        }
    }

    fn play(&mut self, pcm: Pcm, now: Instant) {
        let length = pcm.samples.len() as f64 / f64::from(pcm.rate);
        self.heard_out = self.heard_out.max(now) + Duration::from_secs_f64(length);
        self.until = self.heard_out + self.idle;
        self.owed = false;
        let open = self.open.get_or_insert_with(|| {
            let (open, answer) = mpsc::unbounded_channel();
            self.answers.push_back(answer);
            open
        });
        let _ = open.send(pcm);
        if self.playing.is_none() {
            self.played();
        }
    }

    /// Goes on to the next answer, if there is one.
    fn played(&mut self) {
        self.playing = None;
        let Some(answer) = self.answers.pop_front() else {
            return self.silent();
        };
        self.turn.enter(Phase::Speaking);
        let level = self.turn.c.b.manner.level(false);
        self.playing = Some(self.turn.st.output.play(answer, level));
    }

    /// Nothing plays any more.
    fn silent(&mut self) {
        let now = Instant::now();
        self.heard_out = now;
        self.echo_until = now + ECHO_TAIL;
        if self.ending || self.leaving {
            self.until = now;
            return;
        }
        let working = !self.tools.is_empty();
        self.until = now + if working { STUCK_AFTER } else { self.idle };
        self.turn.enter(match working {
            true => Phase::Thinking,
            false => Phase::Listening,
        });
    }

    /// The last of what came before the server closed.
    async fn hear_out(&mut self) {
        self.open = None;
        while self.playing.is_some() {
            if timeout_at(self.until, sounded(&mut self.playing))
                .await
                .is_err()
            {
                return;
            }
            self.playing = None;
            if !self.answers.is_empty() {
                self.played();
            }
        }
    }

    async fn hear(&mut self, block: &[i16]) -> Result<(), ProviderError> {
        let echoes = self.playing.is_some() || Instant::now() < self.echo_until;
        if echoes && !self.turn.c.live.config.live.barge_in {
            self.mic.clear();
            return Ok(());
        }
        self.mic.extend_from_slice(block);
        while self.mic.len() >= FRAME_SAMPLES {
            let frame: Vec<i16> = self.mic.drain(..FRAME_SAMPLES).collect();
            self.sink.sound(&frame).await?;
        }
        Ok(())
    }

    fn call(&mut self, call: LiveCall, began: Instant) {
        if call.name == END {
            self.ending = true;
            self.until = self.heard_out.max(began) + GOODBYE_WITHIN;
        }
        let set = self.set.clone();
        let run = async move {
            let result = match call.name.as_str() {
                END => Ok("Попрощайся одной короткой фразой.".into()),
                name => set.run(name, call.args.clone()).await,
            };
            Done {
                call,
                began,
                result,
            }
        };
        self.tools.push(run.boxed());
    }

    async fn tell(&mut self, done: Done) -> Result<(), ProviderError> {
        let Done {
            call: LiveCall { id, name, .. },
            began,
            result,
        } = done;
        let (Ok(text) | Err(text)) = &result;
        self.turn.c.trace.step(StepStage::Tool, &name, began, text);
        if self.cancelled.remove(&id) {
            return Ok(());
        }
        self.wait(Instant::now() + self.idle);
        let response: Value = match &result {
            Ok(text) => json!({"result": text}),
            Err(err) => json!({"error": err}),
        };
        self.sink.answer(&id, &name, response).await
    }
}

/// Until the last of an answer is heard; for ever without one.
async fn sounded(playing: &mut Option<Playing>) {
    match playing {
        Some(playing) => playing.finished().await,
        None => std::future::pending().await,
    }
}

#[cfg(test)]
mod tests {
    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD as BASE64;
    use futures_util::SinkExt;
    use stationd_core::{End, Spot};
    use stationd_helpers::lock;
    use stationd_player::{Played, Sound};
    use stationd_skills::testing::Fake;
    use tokio::net::{TcpListener, TcpStream};
    use tokio::sync::oneshot;
    use tokio::time::timeout;
    use tokio_tungstenite::tungstenite::Message;
    use tokio_tungstenite::{WebSocketStream, accept_async};

    use super::*;
    use crate::brain::{Brain, Live};
    use crate::station::Station;
    use crate::testing::{Fakes, config, phrase, station};

    struct Server(WebSocketStream<TcpStream>);

    impl Server {
        async fn tell(&mut self, frame: Value) {
            let frame = Message::text(frame.to_string());
            self.0.send(frame).await.unwrap();
        }

        async fn say(&mut self, samples: &[u8], text: &str) {
            let data = BASE64.encode(samples);
            let sound = json!({"inlineData": {"mimeType": "audio/pcm;rate=24000", "data": data}});
            let said = json!({
                "modelTurn": {"parts": [sound]},
                "outputTranscription": {"text": text},
            });
            self.tell(json!({"serverContent": said})).await;
        }

        async fn over(&mut self) {
            self.tell(json!({"serverContent": {"turnComplete": true}}))
                .await;
        }

        async fn call(&mut self, name: &str) {
            let call = json!({"id": name, "name": name, "args": {}});
            self.tell(json!({"toolCall": {"functionCalls": [call]}}))
                .await;
        }

        /// The next message with `key`; `None` once the speaker is gone.
        async fn next(&mut self, key: &str) -> Option<Value> {
            while let Some(Ok(message)) = self.0.next().await {
                let text = message.into_data();
                let message: Value = serde_json::from_slice(&text).unwrap_or_default();
                if let Some(found) = message.get(key) {
                    return Some(found.clone());
                }
            }
            None
        }
    }

    struct Room {
        fakes: Fakes,
        brain: Arc<Brain>,
        station: Arc<Station>,
        played: Arc<std::sync::Mutex<Vec<Played>>>,
    }

    /// A speaker in a talking room, and a server that `serve`s one session.
    async fn room<F>(name: &str, serve: impl FnOnce(Server) -> F + Send + 'static) -> Room
    where
        F: Future<Output = ()> + Send + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}/", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut server = Server(accept_async(tcp).await.unwrap());
            server.next("setup").await.unwrap();
            server.tell(json!({"setupComplete": {}})).await;
            serve(server).await;
        });
        let mut fakes = Fakes::new(name, json!({}));
        fakes.tools = vec![Fake::new("light", Ok("горит"))];
        let brain = fakes.brain().await;
        let config = config(json!({
            "providers": {"p": {"preset": "openai-compatible", "url": "http://127.0.0.1:9/v1"}},
            "live": {"wake": "yandex", "provider": "p", "url": url, "idle_timeout_s": 1},
        }));
        brain.set_live(Live::new(config, &fakes.dir, None));
        let (station, played, _) = station(&fakes.dir);
        Room {
            fakes,
            brain,
            station: Arc::new(station),
            played,
        }
    }

    impl Room {
        /// Until the conversation is over.
        async fn talk(&self) -> crate::Turn {
            let (tx, said) = oneshot::channel();
            tx.send(Ok(phrase(&[], End::Silence))).unwrap();
            let (tx, verdict) = oneshot::channel();
            tx.send(true).unwrap();
            let spot = Spot {
                word: Some("яндекс".into()),
                before: Vec::new(),
                audio: mpsc::unbounded_channel().1,
                phrase: said,
                verdict,
                server_eou: Arc::default(),
            };
            let mic = Mic::new();
            let speaking = async {
                loop {
                    mic.push(&[42; 512]);
                    sleep(Duration::from_millis(10)).await;
                }
            };
            let (brain, station) = (self.brain.clone(), self.station.clone());
            let turn = crate::turn::run(brain, station, mic.clone(), spot);
            let over = tokio::select! {
                over = timeout(Duration::from_secs(10), turn) => over,
                () = speaking => unreachable!(),
            };
            assert_eq!(over, Ok(false));
            self.brain.turns.page(1, None).0.pop().unwrap()
        }

        fn sounds(&self) -> Vec<(Sound, bool)> {
            let played = lock(&self.played);
            played.iter().map(|p| (p.sound.clone(), p.whole)).collect()
        }
    }

    #[tokio::test]
    async fn an_answer_is_cut_by_the_user_and_the_goodbye_is_heard_out() {
        let room = room("live-talk", |mut server| async move {
            let sound = server.next("realtimeInput").await.unwrap();
            assert_eq!(sound["audio"]["mimeType"], "audio/pcm;rate=16000");
            let heard = json!({"inputTranscription": {"text": "Расскажи"}});
            server.tell(json!({"serverContent": heard})).await;
            server.say(&[1, 0], "Жил-").await;
            server.say(&[2, 0], "был").await;
            sleep(Duration::from_millis(50)).await;
            let cut = json!({"interrupted": true});
            server.tell(json!({"serverContent": cut})).await;
            server.over().await;

            server.call("light").await;
            let answer = server.next("toolResponse").await.unwrap();
            let answer = &answer["functionResponses"][0];
            assert_eq!(answer["response"], json!({"result": "горит"}));
            server.over().await;

            // The turn of the call ends before the goodbye begins.
            server.call(END).await;
            server.over().await;
            server.next("toolResponse").await.unwrap();
            server.say(&[3, 0], "Пока!").await;
            server.over().await;
            assert!(server.next("toolResponse").await.is_none());
        })
        .await;
        let turn = room.talk().await;
        assert_eq!(turn.outcome, Outcome::Ok);
        assert_eq!(
            (turn.text.as_str(), turn.answer.as_str()),
            ("Расскажи", "Жил-был Пока!")
        );
        assert_eq!(
            room.sounds(),
            [
                (Sound::Cue(Cue::Listening), true),
                (Sound::Pcm(vec![1, 2]), false),
                (Sound::Pcm(vec![3]), true),
            ]
        );
    }

    #[tokio::test]
    async fn two_answers_in_a_row_are_both_heard() {
        let room = room("live-two", |mut server| async move {
            server.say(&[1, 0], "Раз.").await;
            server.over().await;
            server.say(&[2, 0], "Два.").await;
            server.over().await;
            while server.next("realtimeInput").await.is_some() {}
        })
        .await;
        let turn = room.talk().await;
        assert_eq!(
            (turn.outcome, turn.answer.as_str()),
            (Outcome::Ok, "Раз. Два.")
        );
        let said = |n| (Sound::Pcm(vec![n]), true);
        assert_eq!(room.sounds()[1..3], [said(1), said(2)]);
        // Silence ended it.
        assert_eq!(room.sounds()[3].0, Sound::Cue(Cue::Cancel));
    }

    #[tokio::test]
    async fn an_alarm_does_not_wait_for_the_end_of_a_long_talk() {
        let (speaks, spoke) = oneshot::channel();
        let room = room("live-due", |mut server| async move {
            server.say(&[1, 0], "Долгая история").await;
            speaks.send(()).unwrap();
            while server.next("realtimeInput").await.is_some() {}
        })
        .await;
        let alarm = async {
            spoke.await.unwrap();
            sleep(Duration::from_millis(50)).await;
            room.station.due.send_replace(true);
        };
        let (turn, ()) = tokio::join!(room.talk(), alarm);
        assert_eq!(turn.outcome, Outcome::Ok);
        assert_eq!(room.sounds().last(), Some(&(Sound::Pcm(vec![1]), false)));
    }

    #[tokio::test]
    async fn a_lost_session_is_told_of() {
        let room = room("live-lost", |server| async move { drop(server) }).await;
        let turn = room.talk().await;
        assert_eq!(turn.outcome, Outcome::Failed);
        assert_eq!(
            room.sounds().last().unwrap().0,
            Sound::Cue(Cue::Unavailable)
        );
        assert!(!turn.error.is_empty() && room.fakes.dir.exists());
    }
}
