//! Alice at a Uniproxy on localhost.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use prost::Message as _;
use serde_json::{Value, json};
use stationd_core::testing::{Recorder, profile};
use stationd_core::{
    Block, By, Command, Kind, Now, Pcm, Phase, PlayerEvent, ProviderError, Source, Speaker, Stream,
    What,
};
use stationd_helpers::audio::{OggReader, OggWriter};
use stationd_helpers::gate::Gate;
use stationd_helpers::testing::temp_dir;
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

use crate::actions::tests::directive;
use crate::actions::{Act, Change};
use crate::auth::{Account, Storage};
use crate::identity::{Identity, Net};
use crate::live::{Live, Parts};
use crate::proto::client::{ClientEvent, ClientMessage, Event as C, SERVER_ACTION, client_message};
use crate::proto::directive::Directive;
use crate::proto::server::{
    AliceResponse, AsrRecognition, AsrResult, Card, Deferred, DeferredAnswer, Event as S, Push,
    Response, ServerEvent, ServerMessage, SpotterValidation, Unit, VoiceResponse, server_message,
};
use crate::proto::{EventHeader, Frame, StreamControl, audio, decode, encode};
use crate::remote::Remote;
use crate::{Cloud, Inner, Status, TurnEvent};

const SOON: Duration = Duration::from_secs(5);

/// What the client sent.
enum In {
    Event(EventHeader, C),
    Sound(Vec<u8>),
    SpotterEnd(i64),
    EndOfSound(i64),
}

struct Fixture {
    dir: PathBuf,
    speaker: Arc<Recorder>,
    live: Arc<Live>,
    alice: Cloud,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Answers the hello, and everything after it with the frames of `answer`.
/// No frames at all are a farewell.
async fn uniproxy(mut answer: impl FnMut(In) -> Option<Vec<Vec<u8>>> + Send + 'static) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/uni.ws", listener.local_addr().unwrap());
    tokio::spawn(async move {
        while let Ok((tcp, _)) = listener.accept().await {
            let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
            while let Some(Ok(message)) = ws.next().await {
                let Message::Binary(frame) = message else {
                    continue;
                };
                let answers = match read(&frame) {
                    In::Event(_, C::SynchronizeState(hello)) => {
                        assert_eq!(hello.oauth_token, "y0_test");
                        let hello = S::SynchronizeStateResponse(Unit {});
                        Some(vec![event("", None, hello)])
                    }
                    other => answer(other),
                };
                let Some(answers) = answers else { break };
                for frame in answers {
                    ws.send(Message::binary(frame)).await.unwrap();
                }
            }
        }
    });
    url
}

fn read(frame: &[u8]) -> In {
    match decode::<ClientMessage>(frame).unwrap() {
        Frame::Audio(_, ogg) => {
            assert!(ogg.starts_with(b"OggS"));
            In::Sound(ogg)
        }
        Frame::Message(message) => match message.message.unwrap() {
            client_message::Message::Event(ClientEvent { header, event }) => {
                In::Event(header.unwrap(), event.unwrap())
            }
            client_message::Message::StreamControl(end) => {
                if end.spotter_end.is_some() {
                    assert!(end.close.is_none());
                    In::SpotterEnd(end.stream_id)
                } else {
                    assert_eq!(end.close.unwrap().reason, 0);
                    In::EndOfSound(end.stream_id)
                }
            }
        },
    }
}

fn parts(dir: PathBuf, uniproxy: String, speaker: Arc<Recorder>) -> Parts {
    let storage = Storage {
        accounts: vec![Account {
            id: 42,
            auth_token: "y0_test".into(),
            ..Account::default()
        }],
        current: 42,
        active: None,
    };
    let account = dir.join("account_storage.dat");
    std::fs::write(&account, storage.encode_to_vec()).unwrap();
    Parts {
        dir,
        identity: Identity::new(profile("yandexmicro"), "L00TEST".into()),
        broken: None,
        net: Net {
            uniproxy: uniproxy.into(),
            // No way to renew a token.
            oauth: "http://127.0.0.1:1".into(),
            ..Net::new(Gate::new())
        },
        account,
        speaker,
        tz: "Europe/Moscow".into(),
    }
}

fn fixture(uniproxy: String) -> Fixture {
    let dir = temp_dir("alice");
    let speaker = Recorder::new();
    let live = Live::start(parts(dir.clone(), uniproxy, speaker.clone()));
    live.enable(true);
    let alice = Cloud(Inner::Live(live.clone()));
    Fixture {
        dir,
        speaker,
        live,
        alice,
    }
}

async fn alice(answer: impl FnMut(In) -> Option<Vec<Vec<u8>>> + Send + 'static) -> Fixture {
    let fixture = fixture(uniproxy(answer).await);
    until(&fixture.alice, &Status::Online).await;
    fixture
}

async fn until(alice: &Cloud, status: &Status) {
    let mut told = alice.status();
    let waited = tokio::time::timeout(SOON, told.wait_for(|s| s == status)).await;
    drop(waited.unwrap().unwrap());
}

fn event(answers: &str, stream: Option<i64>, event: S) -> Vec<u8> {
    let header = EventHeader {
        message_id: "server".into(),
        ref_message_id: answers.into(),
        stream_id: stream,
        rt_log_id: None,
    };
    encode(&ServerMessage {
        message: Some(server_message::Message::Event(ServerEvent {
            header: Some(header),
            event: Some(event),
        })),
    })
}

fn response(id: &str, text: &str, voice: VoiceResponse, directives: Vec<Directive>) -> Vec<u8> {
    let card = Some(text).filter(|t| !t.is_empty());
    let response = AliceResponse {
        voice_response: Some(voice),
        response: Some(Response {
            cards: card.map(|t| Card { text: t.into() }).into_iter().collect(),
            directives,
        }),
    };
    event(id, None, S::AliceResponse(Box::new(response)))
}

/// An answer in text only.
fn silent(id: &str, text: &str, directives: Vec<Directive>) -> Vec<u8> {
    response(id, text, VoiceResponse::default(), directives)
}

fn spoken(id: &str, text: &str, directives: Vec<Directive>) -> Vec<u8> {
    let voice = VoiceResponse {
        should_listen: true,
        has_voice_response: true,
        output_speech: None,
    };
    response(id, text, voice, directives)
}

fn recognized(id: &str, text: &str, last: bool) -> Vec<u8> {
    let result = AsrResult {
        end_of_utt: last,
        recognition: vec![AsrRecognition {
            normalized: text.into(),
            words: vec![],
        }],
    };
    event(id, None, S::AsrResult(result))
}

fn end_of_stream(stream: i64) -> Vec<u8> {
    encode(&ServerMessage {
        message: Some(server_message::Message::StreamControl(StreamControl {
            stream_id: stream,
            ..StreamControl::default()
        })),
    })
}

/// A second of sound in two pieces.
fn ogg() -> [Vec<u8>; 2] {
    let mut ogg = OggWriter::new(2).unwrap();
    let first = ogg.push(&[500; 24_000], 48_000).unwrap();
    let mut rest = ogg.push(&[500; 24_000], 48_000).unwrap();
    rest.extend(ogg.finish().unwrap());
    [first, rest]
}

/// Without what the encoder puts before the sound.
const SECOND: std::ops::RangeInclusive<usize> = 47_000..=48_000;

/// Stream 2 with a second of sound.
fn speech(id: &str) -> Vec<Vec<u8>> {
    let [first, rest] = ogg();
    vec![
        event(id, Some(2), S::TtsSpeak(Unit {})),
        audio(2, &first),
        audio(2, &rest),
        end_of_stream(2),
    ]
}

fn placeholder(level: Value) -> Directive {
    directive("tts_play_placeholder", json!({"sound_level": level}))
}

fn volume(level: u8) -> Directive {
    directive("sound_set_level", json!({"new_level": level}))
}

fn track(id: &str) -> Directive {
    let url = format!("https://music/{id}");
    let on = |name: &str| json!({"name": format!("{id} {name}"), "payload": {}});
    directive(
        "audio_play",
        json!({
            "stream": {"id": id, "url": url},
            "callbacks": {"on_started": on("started"), "on_stopped": on("stopped")},
        }),
    )
}

fn stream(id: &str) -> Stream {
    let source = Source::Url {
        url: format!("https://music/{id}"),
        hls: false,
    };
    Stream::new(id, source, "")
}

fn block() -> Block {
    vec![100; 1600].into()
}

/// A phrase that is over, or that goes on until the sender is dropped.
fn phrase() -> (mpsc::UnboundedSender<Block>, mpsc::UnboundedReceiver<Block>) {
    let (tx, rx) = mpsc::unbounded_channel();
    tx.send(block()).unwrap();
    (tx, rx)
}

async fn next<T>(rx: &mut mpsc::UnboundedReceiver<T>) -> T {
    tokio::time::timeout(SOON, rx.recv())
        .await
        .unwrap()
        .expect("something more")
}

/// The commands, once there are `n` of them.
async fn sent(speaker: &Recorder, n: usize) -> Vec<Command> {
    let mut all = Vec::new();
    let wait = async {
        while all.len() < n {
            all.extend(speaker.sent().into_iter().map(|(command, by)| {
                assert_eq!(by, By::Cloud);
                command
            }));
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    let waited = tokio::time::timeout(SOON, wait).await;
    assert!(waited.is_ok(), "{all:?}");
    all
}

/// Answers a voice request with `answer` once its sound is over.
async fn at_the_end(answer: impl Fn(&str) -> Vec<Vec<u8>> + Send + 'static) -> Fixture {
    let mut id = String::new();
    alice(move |told| match told {
        In::Event(header, C::VoiceInput(request)) => {
            let body = request.request.unwrap();
            assert_eq!(body.options.unwrap().oauth_token, "y0_test");
            assert_eq!(body.device_state.unwrap().device_id, "L00TEST");
            assert_eq!(header.stream_id, Some(1));
            id = header.message_id;
            Some(vec![])
        }
        In::EndOfSound(1) => Some(answer(&id)),
        _ => Some(vec![]),
    })
    .await
}

#[tokio::test]
async fn the_music_of_an_answer_waits_for_its_words() {
    let f = at_the_end(|id| {
        let directives = vec![volume(8), placeholder(json!(3)), track("song")];
        let mut frames = vec![
            spoken("other", "Чужое", vec![volume(1)]),
            recognized(id, "включи", false),
            recognized(id, "включи музыку", true),
            spoken(id, "Включаю", directives),
        ];
        frames.extend(speech(id));
        frames
    })
    .await;
    let (tx, audio) = phrase();
    let mut events = f.alice.voice_turn(audio, None);
    drop(tx);
    let mut heard = Vec::new();
    let (mut sound, played) = loop {
        match next(&mut events).await {
            TurnEvent::Heard { text, last } => heard.push((text, last)),
            TurnEvent::Text(text) => assert_eq!(text, "Включаю"),
            TurnEvent::Speech {
                audio,
                level,
                played,
            } => {
                assert_eq!(level, Some(3));
                break (audio, played);
            }
            other => panic!("{other:?}"),
        }
    };
    let expected = [("включи".into(), false), ("включи музыку".into(), true)];
    assert_eq!(heard, expected);
    let mut samples = 0;
    while let Some(Pcm {
        rate: 48_000,
        samples: some,
    }) = sound.recv().await
    {
        samples += some.len();
    }
    assert!(SECOND.contains(&samples), "{samples}");
    assert_eq!(sent(&f.speaker, 1).await, [Command::Volume(8)]);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(f.speaker.sent().is_empty(), "the words are not over");
    played.send(()).unwrap();
    assert_eq!(sent(&f.speaker, 1).await, [Command::Play(stream("song"))]);
    // Music is no time to listen on.
    assert!(matches!(
        next(&mut events).await,
        TurnEvent::Done {
            listen_again: false
        }
    ));
    assert!(events.recv().await.is_none());
}

#[tokio::test]
async fn an_answer_may_come_before_the_phrase_is_over() {
    let answer = |quiet: bool| {
        alice(move |told| match told {
            In::Event(header, C::VoiceInput(_)) => {
                let stop = directive("invalidate_auto_listen_directive", json!({}));
                let directives = if quiet { vec![stop] } else { vec![] };
                let mut frames = vec![spoken(&header.message_id, "Да?", directives)];
                frames.extend(speech(&header.message_id));
                Some(frames)
            }
            _ => Some(vec![]),
        })
    };
    for (told_to_stop, mic_off, again) in [
        (false, false, true),
        (true, false, false),
        (false, true, false),
    ] {
        let f = answer(told_to_stop).await;
        f.speaker.set(|state| state.mic_off = mic_off);
        let (_goes_on, audio) = phrase();
        let mut events = f.alice.voice_turn(audio, None);
        loop {
            match next(&mut events).await {
                TurnEvent::Text(_) => {}
                TurnEvent::Speech { .. } => {}
                TurnEvent::Done { listen_again } => {
                    assert_eq!(listen_again, again);
                    break;
                }
                other => panic!("{other:?}"),
            }
        }
    }
}

#[tokio::test]
async fn a_wake_word_the_cloud_did_not_hear_ends_the_turn() {
    for validation in [
        SpotterValidation {
            result: 0,
            canceled_cause_of_multiactivation: false,
        },
        SpotterValidation {
            result: 1,
            canceled_cause_of_multiactivation: true,
        },
    ] {
        let (told, mut cancelled) = mpsc::unbounded_channel();
        let f = alice(move |frame| {
            Some(match frame {
                In::Event(header, C::VoiceInput(_)) => {
                    let no = S::SpotterValidation(validation);
                    vec![event(&header.message_id, None, no)]
                }
                In::Event(_, C::Cancel(request)) => {
                    told.send(request.request_message_id).unwrap();
                    vec![]
                }
                _ => vec![],
            })
        })
        .await;
        let (_goes_on, audio) = phrase();
        let mut events = f.alice.voice_turn(audio, None);
        assert!(matches!(next(&mut events).await, TurnEvent::Rejected));
        let last = next(&mut events).await;
        assert!(matches!(
            last,
            TurnEvent::Done {
                listen_again: false
            }
        ));
        next(&mut cancelled).await;
    }
}

#[tokio::test]
async fn the_wake_word_to_check_is_a_stream_before_the_phrase() {
    let (told, mut sent) = mpsc::unbounded_channel();
    let f = alice(move |frame| {
        Some(match frame {
            In::Event(header, C::VoiceInput(request)) => {
                assert!(request.enable_spotter_validation);
                assert_eq!(request.spotter_phrase, "алиса");
                let yes = S::SpotterValidation(SpotterValidation {
                    result: 1,
                    ..SpotterValidation::default()
                });
                vec![event(&header.message_id, None, yes)]
            }
            In::Sound(ogg) => {
                told.send(Some(ogg)).unwrap();
                vec![]
            }
            In::SpotterEnd(stream) => {
                assert_eq!(stream, 1);
                told.send(None).unwrap();
                vec![]
            }
            In::EndOfSound(_) => {
                told.send(None).unwrap();
                vec![]
            }
            In::Event(..) => vec![],
        })
    })
    .await;
    let (tx, audio) = phrase();
    let before = vec![100; 16_000];
    let mut events = f.alice.voice_turn(audio, Some(("алиса", before)));
    assert!(matches!(next(&mut events).await, TurnEvent::Validated));
    drop(tx);
    // Of the block of 100 ms the phrase keeps 80 ms.
    for ms in [1020, 80] {
        let mut ogg = Vec::new();
        while let Some(page) = next(&mut sent).await {
            ogg.extend(page);
        }
        assert_eq!(ogg[5], 2, "begins a stream");
        let last = ogg.windows(4).rposition(|w| w == b"OggS").unwrap();
        assert_ne!(ogg[last + 5] & 4, 0, "and ends it");
        let samples = OggReader::new().push(&ogg).unwrap().len();
        // Opus frames are 20 ms.
        assert!(
            (ms * 48 - 960..=ms * 48 + 960).contains(&samples),
            "{samples}"
        );
    }
}

#[tokio::test]
async fn what_came_before_the_link_was_lost_is_carried_out() {
    let mut id = String::new();
    let mut answered = false;
    let f = alice(move |told| match told {
        In::Event(header, C::VoiceInput(_)) => {
            id = header.message_id;
            Some(vec![])
        }
        In::EndOfSound(_) => {
            answered = true;
            Some(vec![spoken(&id, "Громче", vec![volume(8)])])
        }
        // The pong of the test, sent as an acknowledgement.
        _ if answered => None,
        _ => Some(vec![]),
    })
    .await;
    let (tx, audio) = phrase();
    let mut events = f.alice.voice_turn(audio, None);
    drop(tx);
    assert!(matches!(next(&mut events).await, TurnEvent::Text(_)));
    f.live.session().unwrap().request(false, |_| {
        C::Continue(crate::proto::client::RequestRef::default())
    });
    let last = next(&mut events).await;
    assert!(matches!(last, TurnEvent::Done { listen_again: true }));
    assert_eq!(sent(&f.speaker, 1).await, [Command::Volume(8)]);
    until(&f.alice, &Status::Connecting).await;
    until(&f.alice, &Status::Online).await;
}

#[tokio::test]
async fn silence_and_an_empty_answer_are_told_apart() {
    for (heard, error) in [
        ("", ProviderError::NoSpeech),
        ("что", ProviderError::BadResponse("alice: no answer".into())),
    ] {
        let f =
            at_the_end(move |id| vec![recognized(id, heard, true), silent(id, "", vec![])]).await;
        let (tx, audio) = phrase();
        let mut events = f.alice.voice_turn(audio, None);
        drop(tx);
        let failed = loop {
            match next(&mut events).await {
                TurnEvent::Heard { .. } => {}
                TurnEvent::Failed(err) => break err,
                other => panic!("{other:?}"),
            }
        };
        assert_eq!(failed, error);
    }
}

#[tokio::test]
async fn words_are_heard_while_they_are_spoken() {
    let mut id = String::new();
    let f = alice(move |told| {
        Some(match told {
            In::Event(header, C::AsrRecognize(asr)) => {
                assert_eq!(
                    (asr.lang.as_str(), asr.format.as_str()),
                    ("ru-RU", "audio/opus")
                );
                assert!(asr.options.unwrap().partial_results);
                id = header.message_id;
                vec![]
            }
            In::Sound(_) => vec![recognized(&id, "сколько", false)],
            In::EndOfSound(_) => vec![recognized(&id, "сколько времени", true)],
            In::Event(..) | In::SpotterEnd(_) => vec![],
        })
    })
    .await;
    let (tx, audio) = phrase();
    let mut texts = f.alice.hear(audio);
    assert_eq!(next(&mut texts).await, Ok(("сколько".into(), false)));
    drop(tx);
    loop {
        let (text, last) = next(&mut texts).await.unwrap();
        if last {
            assert_eq!(text, "сколько времени");
            break;
        }
    }
    assert!(texts.recv().await.is_none());
}

#[tokio::test]
async fn a_voice_sounds_before_all_of_it_has_come() {
    let [first, rest] = ogg();
    let f = alice(move |told| {
        Some(match told {
            In::Event(header, C::TtsGenerate(tts)) => {
                assert_eq!((tts.voice.as_str(), tts.speed), ("shitova.us", 1.2));
                vec![
                    event(&header.message_id, Some(2), S::TtsSpeak(Unit {})),
                    audio(2, &first),
                ]
            }
            In::Event(header, C::TextInput(_)) => vec![
                audio(2, &rest),
                end_of_stream(2),
                silent(&header.message_id, "Ок", vec![]),
            ],
            _ => vec![],
        })
    })
    .await;
    let (out, mut pcm) = mpsc::unbounded_channel();
    let alice = f.alice.clone();
    let speaking =
        tokio::spawn(async move { alice.speak("Привет", "shitova.us", 1.2, &out).await });
    let mut samples = next(&mut pcm).await.samples.len();
    assert!(!speaking.is_finished());
    f.alice.ask("дальше", false, SOON).await.unwrap();
    speaking.await.unwrap().unwrap();
    while let Some(more) = pcm.recv().await {
        samples += more.samples.len();
    }
    assert!(SECOND.contains(&samples), "{samples}");
}

#[tokio::test]
async fn nothing_is_done_of_an_answer_that_is_declined() {
    let answers = [
        (
            "Готово",
            vec![volume(8), directive("open_the_pod_bay_doors", json!({}))],
        ),
        (
            "Готово",
            vec![
                volume(8),
                directive("cancel_timer", json!({"timer_id": "gone"})),
            ],
        ),
        (
            "Готово",
            vec![volume(8), directive("player_continue", json!({}))],
        ),
        (
            "Готово",
            vec![volume(8), directive("player_next_track", json!({}))],
        ),
        (
            "Готово",
            vec![directive("set_timer", json!({"duration": 1e6})), volume(8)],
        ),
        ("Я пока не умею так.", vec![volume(8)]),
        ("", vec![placeholder(Value::Null)]),
    ];
    for (text, directives) in answers {
        let what = format!(
            "{text} {:?}",
            directives.iter().map(|d| &d.name).collect::<Vec<_>>()
        );
        let f = asked(move |_, id| vec![silent(id, text, directives.clone())]).await;
        let declined = f.alice.ask("сделай", true, SOON).await;
        assert!(
            matches!(declined, Err(ProviderError::Declined(_))),
            "{what}"
        );
        assert!(f.speaker.sent().is_empty(), "{what}");
    }
}

/// Answers the texts and the server actions, by their words or name.
async fn asked(answer: impl Fn(&str, &str) -> Vec<Vec<u8>> + Send + 'static) -> Fixture {
    alice(move |told| {
        Some(match told {
            In::Event(header, C::TextInput(request)) => {
                let input = request.request.unwrap().event.unwrap();
                let what = if input.kind == SERVER_ACTION {
                    input.name
                } else {
                    input.text
                };
                answer(&what, &header.message_id)
            }
            _ => vec![],
        })
    })
    .await
}

#[tokio::test]
async fn alice_does_what_she_answers_and_tells_what_failed_later() {
    let f = asked(|_, id| {
        let long = directive("set_timer", json!({"duration": 1e6}));
        let timer = directive("set_timer", json!({"duration": 300, "timer_id": "ya-7"}));
        let directives = vec![placeholder(Value::Null), timer, long, track("song")];
        vec![silent(id, "Готово.", directives)]
    })
    .await;
    let reply = f.alice.ask("сделай", true, SOON).await.unwrap();
    assert_eq!((reply.text.as_str(), reply.played), ("Готово.", true));
    assert!(reply.failed.unwrap().contains("таймер"));
    let done = f.speaker.sent();
    assert!(matches!(
        &done[..],
        [
            (Command::AddTimer { seconds: 300, .. }, By::Cloud),
            (Command::Play(_), By::Cloud)
        ]
    ));
    // The cloud knows the timer by its own name.
    let entries = f.speaker.state().entries;
    let found = f.live.memory().entry(&entries, Kind::Timer, "ya-7");
    assert_eq!(found, Some(entries[0].id));

    // As a tool she only answers.
    let reply = f.alice.ask("сделай", false, SOON).await.unwrap();
    assert_eq!((reply.text.as_str(), reply.failed), ("Готово.", None));
    assert!(f.speaker.sent().is_empty());
}

#[tokio::test]
async fn a_blocked_alice_is_not_even_asked() {
    let f = asked(|_, _| panic!("asked")).await;
    let block = |on: bool| {
        let name = if on {
            "alice_block_directive"
        } else {
            "alice_unblock_directive"
        };
        f.live
            .obey(name, crate::actions::parse(&directive(name, json!({}))));
    };
    block(true);
    let asked = f.alice.ask("привет", true, SOON).await;
    assert!(matches!(asked, Err(ProviderError::Declined(_))));
    let mut events = f.alice.voice_turn(phrase().1, None);
    let refused = next(&mut events).await;
    assert!(matches!(
        refused,
        TurnEvent::Failed(ProviderError::Declined(_))
    ));
    block(false);
    assert!(!f.live.memory().blocked);
}

#[tokio::test]
async fn an_answer_that_comes_later_is_waited_for() {
    let f = alice(|told| {
        Some(match told {
            In::Event(header, C::TextInput(request)) => {
                let request_id = request.header.unwrap().request_id;
                let later = |text: &str, part, last| {
                    let deferred = Deferred {
                        answer: Some(DeferredAnswer { text: text.into() }),
                        part,
                        last,
                        request_id: request_id.clone(),
                    };
                    event("other", None, S::Deferred(deferred))
                };
                vec![
                    silent(&header.message_id, "", vec![]),
                    later("Двадцать", 1, false),
                    later("Двадцать градусов.", 2, true),
                ]
            }
            _ => vec![],
        })
    })
    .await;
    let weather = f.alice.ask("погода", true, SOON).await.unwrap();
    assert_eq!(weather.text, "Двадцать градусов.");

    // An act in silence has no words to wait for.
    let f = asked(|_, id| vec![silent(id, "", vec![volume(8)])]).await;
    let asked = f.alice.ask("громкость 8", true, SOON);
    let reply = tokio::time::timeout(Duration::from_secs(1), asked).await;
    assert_eq!(reply.unwrap().unwrap().text, "");
}

#[tokio::test]
async fn a_question_given_up_is_taken_back() {
    let (told, mut frames) = mpsc::unbounded_channel();
    let f = alice(move |frame| {
        match frame {
            In::Event(header, C::TextInput(_)) => told.send(header.message_id).unwrap(),
            In::Event(_, C::Cancel(request)) => told.send(request.request_message_id).unwrap(),
            _ => {}
        }
        Some(vec![])
    })
    .await;
    let within = Duration::from_millis(100);
    let asked = f.alice.ask("привет", true, within).await;
    assert_eq!(asked, Err(ProviderError::Timeout));
    let id = next(&mut frames).await;
    assert_eq!(next(&mut frames).await, id);
}

#[tokio::test]
async fn a_typed_question_is_followed_by_the_word_to_go_on() {
    let mut asked = String::new();
    // As Uniproxy, which waits for that word before it answers.
    let f = alice(move |frame| {
        Some(match frame {
            In::Event(header, C::TextInput(_)) => {
                asked = header.message_id;
                vec![]
            }
            In::Event(_, C::Continue(request)) => {
                assert_eq!(request.request_message_id, asked);
                vec![silent(&asked, "Привет!", vec![])]
            }
            _ => vec![],
        })
    })
    .await;
    let reply = f.alice.ask("привет", true, SOON).await.unwrap();
    assert_eq!(reply.text, "Привет!");
}

#[tokio::test]
async fn the_microphone_is_let_go_when_the_cloud_has_heard_enough() {
    let f = alice(|told| {
        Some(match told {
            In::Event(header, C::VoiceInput(_)) => {
                let id = &header.message_id;
                let mut frames = vec![
                    recognized(id, "привет", true),
                    spoken(id, "Привет!", vec![]),
                ];
                frames.extend(speech(id));
                frames
            }
            _ => vec![],
        })
    })
    .await;
    let (still_open, audio) = phrase();
    let mut events = f.alice.voice_turn(audio, None);
    let _speech = loop {
        if let TurnEvent::Speech { audio, played, .. } = next(&mut events).await {
            break (audio, played);
        }
    };
    assert!(still_open.is_closed());
}

#[tokio::test]
async fn only_words_for_the_ear_are_said() {
    let f = asked(|_, id| vec![silent(id, "Играет «Песня»", vec![track("song")])]).await;
    let action = json!({"command": "serverAction", "name": "next"});
    f.live.command(crate::remote::parse(&action).unwrap());
    assert_eq!(sent(&f.speaker, 1).await, [Command::Play(stream("song"))]);
}

#[tokio::test]
async fn a_dead_track_is_skipped_but_not_for_ever() {
    let (told, mut actions) = mpsc::unbounded_channel();
    let f = asked(move |what, id| {
        told.send(what.to_owned()).unwrap();
        let next = json!({
            "stream": {"id": "dead", "url": "https://music/dead"},
            "callbacks": {
                "on_finished": {"name": "next", "payload": {}},
                "on_failed": {"name": "failed", "payload": {}},
            },
        });
        match what {
            "failed" => vec![],
            _ => vec![silent(id, "", vec![directive("audio_play", next)])],
        }
    })
    .await;
    f.live.command(Remote::Text("музыка".into()));
    assert_eq!(next(&mut actions).await, "музыка");
    for skipped in [true, true, false] {
        sent(&f.speaker, 1).await;
        player(&f, "dead", What::Failed("404".into()));
        assert_eq!(next(&mut actions).await, "failed");
        if skipped {
            assert_eq!(next(&mut actions).await, "next");
        }
    }
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(actions.try_recv().is_err());
}

fn player(f: &Fixture, id: &str, what: What) {
    f.speaker.emit(PlayerEvent {
        id: id.into(),
        by: By::Cloud,
        what,
    });
}

#[tokio::test]
async fn the_cloud_is_told_of_its_streams_and_gives_the_next_one() {
    let (told, mut actions) = mpsc::unbounded_channel();
    let f = asked(move |what, id| {
        told.send(what.to_owned()).unwrap();
        match what {
            "музыка" => {
                let mut next = directive("@@mm_stack_engine_get_next", json!({"n": 2}));
                next.kind = "server_action".into();
                vec![silent(id, "Включаю", vec![track("one"), next])]
            }
            "@@mm_stack_engine_get_next" => vec![silent(id, "", vec![track("two")])],
            _ => vec![],
        }
    })
    .await;
    f.alice.ask("музыка", true, SOON).await.unwrap();
    assert_eq!(next(&mut actions).await, "музыка");
    player(&f, "one", What::Started);
    assert_eq!(next(&mut actions).await, "one started");
    player(&f, "one", What::Paused);
    assert_eq!(next(&mut actions).await, "one stopped");
    player(&f, "stranger", What::Ended);
    player(&f, "one", What::Ended);
    assert_eq!(next(&mut actions).await, "@@mm_stack_engine_get_next");
    let played = [Command::Play(stream("one")), Command::Play(stream("two"))];
    assert_eq!(sent(&f.speaker, 2).await, played);

    // Over and over, until told otherwise.
    let repeat = |name: &str| {
        f.live
            .obey(name, crate::actions::parse(&directive(name, json!({}))))
    };
    repeat("audio_player_repeat_one_directive");
    player(&f, "two", What::Ended);
    assert_eq!(sent(&f.speaker, 1).await, [Command::Play(stream("two"))]);
    repeat("audio_player_unrepeat_directive");
    player(&f, "two", What::NextAsked);
    assert_eq!(next(&mut actions).await, "следующий трек");
    player(&f, "two", What::Stopped);
    assert_eq!(next(&mut actions).await, "two stopped");
}

#[tokio::test]
async fn directives_sent_unasked_are_carried_out_and_acknowledged() {
    let (told, mut acknowledged) = mpsc::unbounded_channel();
    let f = alice(move |frame| {
        Some(match frame {
            In::Event(_, C::Cancel(_)) => {
                let push = Push {
                    directives: vec![volume(6)],
                };
                vec![event("", None, S::Push(push))]
            }
            In::Event(_, C::Ack(ack)) => {
                told.send(ack.received.unwrap().message_id).unwrap();
                vec![]
            }
            _ => vec![],
        })
    })
    .await;
    // Dropped at once, it makes the server speak.
    drop(f.live.session().unwrap().request(false, |_| {
        C::Continue(crate::proto::client::RequestRef::default())
    }));
    assert_eq!(sent(&f.speaker, 1).await, [Command::Volume(6)]);
    assert_eq!(next(&mut acknowledged).await, "server");
}

#[tokio::test]
async fn the_alarm_gets_its_melody_instead_of_playing_it() {
    let f = asked(|what, id| {
        assert_eq!(what, "melody");
        vec![silent(id, "", vec![track("dawn")])]
    })
    .await;
    assert_eq!(f.alice.alarm_melody().await, None);
    let set = json!({"server_action": {"name": "melody", "payload": {}}});
    let set = directive("alarm_set_sound", set);
    f.live.obey("alarm_set_sound", crate::actions::parse(&set));
    assert_eq!(f.alice.alarm_melody().await, Some(stream("dawn")));
    assert!(f.speaker.sent().is_empty());
}

#[tokio::test]
async fn a_stop_from_the_lan_does_not_stand_behind_a_question() {
    let (told, mut frames) = mpsc::unbounded_channel();
    let f = alice(move |frame| {
        match frame {
            In::Event(_, C::TextInput(_)) => told.send("asked").unwrap(),
            In::Event(_, C::Cancel(_)) => told.send("cancelled").unwrap(),
            _ => {}
        }
        Some(vec![])
    })
    .await;
    f.live.command(Remote::Text("расскажи сказку".into()));
    assert_eq!(next(&mut frames).await, "asked");
    f.live.command(Remote::Volume(4));
    assert_eq!(f.speaker.sent(), [(Command::Volume(4), By::Cloud)]);
    f.speaker.set(|state| {
        state.now = Some(Now {
            id: "song".into(),
            title: String::new(),
            subtitle: String::new(),
            by: By::Cloud,
            playing: true,
            position_ms: 0,
            duration_ms: None,
            seekable: true,
        });
    });
    f.live.command(Remote::Stop);
    assert_eq!(next(&mut frames).await, "cancelled");
    assert_eq!(sent(&f.speaker, 2).await, [Command::Stop, Command::Pause]);
}

#[tokio::test]
async fn a_typed_answer_is_said_before_its_music() {
    let f = asked(|_, id| {
        let directives = vec![placeholder(Value::Null), track("song")];
        vec![spoken(id, "Включаю", directives)]
    })
    .await;
    f.live.command(Remote::Text("музыка".into()));
    assert_eq!(sent(&f.speaker, 1).await, [Command::Say("Включаю".into())]);
    f.speaker.set(|state| state.phase = Phase::Speaking);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(f.speaker.sent().is_empty());
    f.speaker.set(|state| state.phase = Phase::Idle);
    assert_eq!(sent(&f.speaker, 1).await, [Command::Play(stream("song"))]);
}

#[tokio::test]
async fn the_status_tells_what_is_wrong() {
    let f = alice(|_| Some(vec![])).await;
    f.alice.enable(false);
    assert_eq!(*f.alice.status().borrow(), Status::Off);
    let asked = f.alice.ask("привет", true, SOON).await;
    assert!(matches!(asked, Err(ProviderError::Transport(_))));
    f.alice.enable(true);
    until(&f.alice, &Status::Online).await;

    // Uniproxy that hangs up at the hello refuses the token.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/uni.ws", listener.local_addr().unwrap());
    tokio::spawn(async move {
        while let Ok((tcp, _)) = listener.accept().await {
            let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
            let _ = ws.next().await;
            let _ = ws.close(None).await;
        }
    });
    until(&fixture(url).alice, &Status::Refused).await;

    let dir = temp_dir("alice");
    let parts = parts(dir.clone(), String::new(), Recorder::new());
    std::fs::remove_file(&parts.account).unwrap();
    let live = Live::start(parts);
    live.enable(true);
    until(&Cloud(Inner::Live(live)), &Status::NoAccount).await;
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn a_known_alarm_is_replaced_and_a_snoozed_one_rings_as_an_alarm() {
    let dir = temp_dir("alice");
    let speaker = Recorder::new();
    let live = Live::start(Parts {
        tz: "UTC".into(),
        ..parts(dir.clone(), String::new(), speaker.clone())
    });
    let alarm = |id: &str, time: &str| {
        let command = Command::AddAlarm {
            time: time.into(),
            date: None,
            days: vec![1],
            title: String::new(),
        };
        Act::Add(id.into(), command)
    };
    live.carry_out(alarm("a", "07:00")).unwrap();
    live.carry_out(alarm("b", "08:00")).unwrap();
    let bad = alarm("b", "25:00");
    let update = Act::All(vec![bad, alarm("a", "07:30")]);
    assert!(live.carry_out(update).is_err());
    let times = || {
        let entries = speaker.schedule.list();
        let local = entries.iter().map(|e| speaker.schedule.local_time(e.at));
        let mut times: Vec<String> = local.map(|at| at[11..16].to_owned()).collect();
        times.sort();
        times
    };
    assert_eq!(times(), ["07:30", "08:00"]);
    let cancel = Act::Entry(Kind::Alarm, "a".into(), Change::Cancel);
    live.carry_out(cancel).unwrap();
    assert_eq!(times(), ["08:00"]);

    let now = jiff::Timestamp::now().as_second();
    live.carry_out(Act::Snooze(90)).unwrap();
    let entries = speaker.schedule.list();
    let snoozed = entries.iter().find(|e| e.days.is_empty()).unwrap();
    assert_eq!(snoozed.kind, Kind::Alarm);
    assert!((now + 90..now + 90 + 62).contains(&snoozed.at));
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn without_the_stock_config_only_the_cloud_is_missing() {
    let dir = temp_dir("alice");
    let speaker = Recorder::new();
    let p = profile("cucumber");
    let alice = Cloud::start(&dir, p, Gate::new(), speaker, "UTC", true);
    let why = Status::Offline("не нашлись настройки прошивки Яндекса".into());
    assert_eq!(*alice.status().borrow(), why);
    assert!(alice.ask("привет", true, SOON).await.is_err());
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn a_link_that_brings_nothing_is_dropped() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/uni.ws", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
        ws.next().await.unwrap().unwrap();
        let hello = S::SynchronizeStateResponse(Unit {});
        let hello = Message::binary(event("", None, hello));
        ws.send(hello).await.unwrap();
        std::future::pending::<()>().await;
    });
    let f = fixture(url);
    until(&f.alice, &Status::Online).await;
    tokio::time::pause();
    let mut told = f.alice.status();
    drop(told.wait_for(|s| *s == Status::Connecting).await.unwrap());
}

#[tokio::test]
async fn a_phrase_without_words_or_an_answer_is_over_soon() {
    let f = at_the_end(|id| vec![recognized(id, "", true)]).await;
    let (tx, audio) = phrase();
    let mut events = f.alice.voice_turn(audio, None);
    drop(tx);
    assert!(matches!(
        next(&mut events).await,
        TurnEvent::Heard { last: true, .. }
    ));
    let over = tokio::time::timeout(Duration::from_secs(4), events.recv()).await;
    assert!(matches!(
        over,
        Ok(Some(TurnEvent::Failed(ProviderError::NoSpeech)))
    ));
}

#[tokio::test]
async fn a_cloud_slow_to_recognize_is_waited_for() {
    let f = at_the_end(|_| vec![]).await;
    let (tx, audio) = phrase();
    let mut events = f.alice.voice_turn(audio, None);
    drop(tx);
    let over = tokio::time::timeout(Duration::from_secs(3), events.recv()).await;
    assert!(over.is_err(), "{over:?}");
}

#[tokio::test]
async fn the_queue_and_the_end_of_a_track_are_both_told() {
    let (told, mut actions) = mpsc::unbounded_channel();
    let f = asked(move |what, id| {
        told.send(what.to_owned()).unwrap();
        match what {
            "музыка" => {
                let play = directive(
                    "audio_play",
                    json!({
                        "stream": {"id": "one", "url": "https://music/one"},
                        "callbacks": {
                            "on_finished": {"name": "one finished", "payload": {}},
                            "on_stopped": {"name": "one stopped", "payload": {}},
                        },
                    }),
                );
                let mut next = directive("@@mm_stack_engine_get_next", json!({}));
                next.kind = "server_action".into();
                vec![silent(id, "", vec![next, play])]
            }
            "@@mm_stack_engine_get_next" => vec![silent(id, "", vec![track("two")])],
            "другая" => vec![silent(id, "", vec![track("three")])],
            _ => vec![],
        }
    })
    .await;
    f.alice.ask("музыка", true, SOON).await.unwrap();
    assert_eq!(next(&mut actions).await, "музыка");
    assert_eq!(sent(&f.speaker, 1).await, [Command::Play(stream("one"))]);
    player(&f, "one", What::Ended);
    let mut got = [next(&mut actions).await, next(&mut actions).await];
    got.sort();
    assert_eq!(got, ["@@mm_stack_engine_get_next", "one finished"]);
    assert_eq!(sent(&f.speaker, 1).await, [Command::Play(stream("two"))]);

    f.alice.ask("другая", true, SOON).await.unwrap();
    let mut replaced = [next(&mut actions).await, next(&mut actions).await];
    replaced.sort();
    assert_eq!(replaced, ["two stopped", "другая"]);
    assert_eq!(sent(&f.speaker, 1).await, [Command::Play(stream("three"))]);
}

#[tokio::test]
async fn a_new_stream_does_not_go_on_with_the_old_queue() {
    let (told, mut actions) = mpsc::unbounded_channel();
    let f = asked(move |what, id| {
        told.send(what.to_owned()).unwrap();
        match what {
            "музыка" => {
                let mut next = directive("@@mm_stack_engine_get_next", json!({}));
                next.kind = "server_action".into();
                vec![silent(id, "", vec![track("one"), next])]
            }
            "сказка" => vec![silent(id, "", vec![track("tale")])],
            _ => vec![],
        }
    })
    .await;
    f.alice.ask("музыка", true, SOON).await.unwrap();
    f.alice.ask("сказка", true, SOON).await.unwrap();
    player(&f, "tale", What::Ended);
    player(&f, "tale", What::NextAsked);
    let mut asked = Vec::new();
    while asked.last().is_none_or(|last| last != "следующий трек") {
        asked.push(next(&mut actions).await);
    }
    asked.sort();
    assert_eq!(asked, ["one stopped", "музыка", "сказка", "следующий трек"]);
}

#[tokio::test]
async fn the_volume_set_before_the_words_is_theirs() {
    let f = at_the_end(|id| {
        let directives = vec![volume(8), placeholder(json!(null))];
        let mut frames = vec![spoken(id, "Громче", directives)];
        frames.extend(speech(id));
        frames.pop();
        frames
    })
    .await;
    let (tx, audio) = phrase();
    let _events = f.alice.voice_turn(audio, None);
    drop(tx);
    // The speech is not over: its stream stays open.
    assert_eq!(sent(&f.speaker, 1).await, [Command::Volume(8)]);
}

#[tokio::test]
async fn an_answer_after_its_speech_is_still_carried_out() {
    let f = at_the_end(|id| {
        let mut frames = speech(id);
        frames.push(spoken(
            id,
            "Включаю",
            vec![placeholder(json!(null)), track("song")],
        ));
        frames
    })
    .await;
    let (tx, audio) = phrase();
    let mut events = f.alice.voice_turn(audio, None);
    drop(tx);
    loop {
        if let TurnEvent::Speech { played, .. } = next(&mut events).await {
            played.send(()).unwrap();
            break;
        }
    }
    assert_eq!(sent(&f.speaker, 1).await, [Command::Play(stream("song"))]);
}
