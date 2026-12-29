//! The session as the `alice` provider uses it, and the runtime beside the
//! pipeline.

use serde_json::json;

use super::*;
use crate::alice::tests::{directive, response, server_event, soon, uniproxy};
use crate::alice::{Step, Verdict, ask, judge, recognize, synthesize};
use crate::config::AliceProvider;
use crate::proto::{AsrRecognition, AsrResult, DeferredAliceResponse, DeferredAnswer};
use crate::providers::ProviderError;
use crate::speaker::{By, Command, Stream};
use crate::yandex::runtime::Native;
use crate::yandex::runtime::follow::note;
use crate::yandex::runtime::state::{ActivePlayer, StackCallback};
use crate::yandex::test_directives::{
    audio_play_directive, audio_stop_directive, player_pause_directive,
};

/// A station whose phrases go along the pipeline, at a cloud that answers
/// each event with `answer`, and the provider that uses its session.
pub(crate) async fn pipeline<F>(answer: F) -> (Station, AliceProvider)
where
    F: Fn(&str, &str, &C) -> Vec<Vec<u8>> + Send + Sync + 'static,
{
    let dir = std::env::temp_dir().join(format!("stationd-rt-{}", uuid::Uuid::new_v4()));
    let station = Station::answering(dir, true);
    station.connect_to(uniproxy(answer).await).await;
    let native = Native::default();
    native.started(station.shared.clone());
    let p = AliceProvider {
        enabled: true,
        native,
        ..AliceProvider::new()
    };
    (station, p)
}

fn recognized(text: &str, end: bool) -> S {
    S::AsrResult(AsrResult {
        recognition: vec![AsrRecognition {
            normalized: Some(text.into()),
            ..Default::default()
        }],
        end_of_utt: Some(end),
        ..Default::default()
    })
}

#[tokio::test]
async fn hearing_text_and_voice_share_the_native_session() {
    let (_station, p) = pipeline(|id, _, event| match event {
        C::AsrRecognize(a) => {
            assert_eq!(
                (a.lang.as_str(), a.topic.as_str()),
                ("ru-RU", "quasar-general")
            );
            vec![
                server_event(id, None, recognized("Сколько", false)),
                server_event("other", None, recognized("Чужое", true)),
                server_event(id, None, recognized("Сколько времени", true)),
            ]
        }
        C::TextInput(_) => vec![
            server_event("other", None, response(Some("Чужое"), vec![])),
            server_event(id, None, response(Some("Сейчас 13:45."), vec![])),
        ],
        C::TtsGenerate(t) => {
            assert_eq!(
                (t.voice.as_str(), t.text.as_str()),
                ("shitova.us", "Сейчас 13:45.")
            );
            speech(id)
        }
        _ => vec![],
    })
    .await;
    let (heard, answer, voice) = tokio::join!(
        recognize(&p, None, b"OggS-audio", soon()),
        ask(&p, "сколько времени", soon()),
        synthesize(&p, "Сейчас 13:45.", "shitova.us", 1.0, soon()),
    );
    assert_eq!(heard.unwrap(), "Сколько времени");
    assert_eq!(answer.unwrap().text, "Сейчас 13:45.");
    assert_eq!(voice.unwrap(), b"OggS");
}

#[tokio::test]
async fn a_deferred_answer_is_waited_for_but_not_after_a_silent_action() {
    let (_station, p) = pipeline(|id, request_id, event| match event {
        C::TextInput(_) => {
            let deferred = DeferredAliceResponse {
                answer: Some(DeferredAnswer {
                    text: "Двадцать градусов.".into(),
                }),
                request_id: request_id.into(),
            };
            vec![
                server_event(id, None, response(None, vec![])),
                server_event("x", None, S::DeferredAliceResponse(deferred)),
            ]
        }
        _ => vec![],
    })
    .await;
    let weather = ask(&p, "погода", soon()).await.unwrap();
    assert_eq!(weather.text, "Двадцать градусов.");

    let (_station, p) = pipeline(|id, _, event| match event {
        C::TextInput(_) => vec![answer(
            id,
            VoiceResponse::default(),
            vec![sound_set_level_directive(8)],
        )],
        _ => vec![],
    })
    .await;
    let asked = ask(&p, "громкость 8", soon());
    let answer = tokio::time::timeout(Duration::from_secs(1), asked).await;
    assert_eq!(answer.unwrap().unwrap().directives.len(), 1);
}

#[tokio::test]
async fn without_a_session_the_provider_fails_at_once() {
    let (station, p) = pipeline(|_, _, _| vec![]).await;
    *station.shared.session.write().await = None;
    let not_started = AliceProvider {
        native: Native::default(),
        ..p.clone()
    };
    for p in [p, not_started] {
        let failed = ask(&p, "привет", soon()).await;
        assert!(matches!(failed, Err(ProviderError::Transport(_))));
        assert!(recognize(&p, None, b"OggS", soon()).await.is_err());
        assert!(crate::alice::probe(&p).await.is_err());
    }
}

#[tokio::test]
async fn a_question_given_up_is_taken_back() {
    let (told, mut cancelled) = mpsc::unbounded_channel();
    let (_station, p) = pipeline(move |id, _, event| {
        match event {
            C::TextInput(_) => told.send(id.to_owned()).unwrap(),
            C::CancelRequest(r) => told.send(r.request_message_id.clone()).unwrap(),
            _ => {}
        }
        vec![]
    })
    .await;
    let by = tokio::time::Instant::now() + Duration::from_millis(100);
    assert_eq!(ask(&p, "привет", by).await, Err(ProviderError::Timeout));
    let asked = cancelled.recv().await.unwrap();
    assert_eq!(cancelled.recv().await, Some(asked));
}

fn action(directives: Vec<Directive>) -> crate::alice::Answer {
    crate::alice::Answer {
        text: "Готово.".into(),
        directives,
    }
}

#[tokio::test]
async fn what_the_speaker_can_do_is_settled_before_anything_is_done() {
    let (station, p) = pipeline(|_, _, _| vec![]).await;
    let loud = sound_set_level_directive(8);
    let volume = || std::fs::read_to_string(station.dir.join("last_vendor_volume")).unwrap();
    assert_eq!(
        judge(&p, &action(vec![loud.clone()])),
        Verdict::Say {
            steps: vec![Step::Native(loud.clone())]
        }
    );
    for beyond in [
        directive("open_the_pod_bay_doors", json!({})),
        directive("cancel_timer", json!({"timer_id": "unknown"})),
        directive("audio_player_like_directive", json!({})),
        directive("alarm_set_max_level", json!({"new_level": 3})),
        directive("player_continue", json!({})),
        directive("player_next_track", json!({})),
        directive("player_previous_track", json!({})),
        directive("alice_block_directive", json!({})),
        directive(
            "set_speech_mode_options_directive",
            json!({"mode": "whisper"}),
        ),
    ] {
        let name = beyond.name.clone();
        let verdict = judge(&p, &action(vec![loud.clone(), beyond]));
        assert!(matches!(verdict, Verdict::HandOver(_)), "{name}");
    }
    assert_eq!(volume(), "6");

    p.native.carry_out(&loud).await.unwrap();
    assert_eq!(volume(), "16");

    let timer = directive("set_timer", json!({"duration": 300.0}));
    let ours = judge(&p, &action(vec![timer.clone()]));
    assert!(matches!(ours, Verdict::Say { steps } if matches!(steps[0], Step::Tool(..))));
    let native = &p.native;
    let timer = directive("set_timer", json!({"duration": 300.0, "timer_id": "ya-7"}));
    native.carry_out(&timer).await.unwrap();
    assert!(native.can(&directive("cancel_timer", json!({"timer_id": "ya-7"}))));
}

#[tokio::test]
async fn a_failure_after_something_was_done_is_said_and_not_handed_over() {
    let too_long = || directive("timer_set_directive", json!({"duration": 1e9}));
    for (directives, said) in [
        (
            vec![sound_set_level_directive(8), too_long()],
            Some("Не получилось это сделать."),
        ),
        (vec![too_long()], None),
        (vec![sound_set_level_directive(8)], Some("Поставила.")),
    ] {
        let (_station, p) = pipeline(move |id, _, event| match event {
            C::TextInput(_) => {
                vec![server_event(
                    id,
                    None,
                    response(Some("Поставила."), directives.clone()),
                )]
            }
            _ => vec![],
        })
        .await;
        let config = json!({
            "timezone": "UTC",
            "llm": [{"provider": "alice", "model": "alice"}],
        });
        let mut config = crate::config::Config::from_json(&config.to_string()).unwrap();
        let provider = crate::config::Provider::Alice(Box::new(p));
        config.providers.insert("alice".into(), provider);
        let brain = Brain::new(config, Default::default(), reqwest::Client::new());
        let (tx, _rx) = mpsc::unbounded_channel();
        let thought = brain.think("сделай", &tx).await;
        assert_eq!(thought.ok().map(|t| t.value.text).as_deref(), said);
    }
}

#[tokio::test]
async fn an_unknown_timer_or_alarm_is_never_told_to_be_cancelled() {
    let (station, p) = pipeline(|_, _, _| vec![]).await;
    let schedule = &station.shared.deps.schedule;
    let now = Timestamp::now();
    schedule.add_timer(now, 300, "").unwrap();
    schedule.add_alarm(now, "07:00", None, &[1], "").unwrap();
    let native = &p.native;
    for (name, key) in [
        ("cancel_timer", "timer_id"),
        ("pause_timer", "timer_id"),
        ("resume_timer", "timer_id"),
        ("alarm_cancel_directive", "alarm_id"),
    ] {
        let mut payload = serde_json::Map::new();
        payload.insert(key.into(), "unknown".into());
        let d = directive(name, payload.into());
        let verdict = judge(&p, &action(vec![d.clone()]));
        assert!(matches!(verdict, Verdict::HandOver(_)), "{name}");
        // As when it is gone since it was judged.
        assert!(native.carry_out(&d).await.is_err(), "{name}");
    }
    assert_eq!(schedule.list().len(), 2);
}

fn cloud_stream(id: &str) -> ActivePlayer {
    ActivePlayer {
        stream_id: id.into(),
        title: String::new(),
        subtitle: String::new(),
        duration_ms: 0,
        started: Some(std::time::Instant::now()),
        offset_ms: 0,
        on_stopped: None,
    }
}

#[tokio::test]
async fn beside_the_pipeline_the_player_and_the_ring_have_one_owner() {
    let (mut station, _) = pipeline(|_, _, _| vec![]).await;
    let shared = &station.shared;
    let current = || shared.current_player.lock().unwrap().clone();
    let ours = |command| Event::Done(command, By::Skill);

    let play = audio_play_directive("ya", "http://127.0.0.1:9/a.mp3", "", 0);
    execute_directives(shared, std::slice::from_ref(&play), None).await;
    let told = station.events.try_recv().unwrap();
    let stream = Stream::new("ya", "http://127.0.0.1:9/a.mp3", "", 0);
    assert_eq!(told, Event::Done(Command::Play(stream), By::Cloud));
    note(shared, &told).await;
    assert!(current().is_some(), "its own stream goes on");
    note(shared, &ours(Command::Pause)).await;
    assert!(current().unwrap().started.is_none());
    let other = Stream::new("ours", "http://127.0.0.1:9/b.mp3", "", 0);
    note(shared, &ours(Command::Play(other))).await;
    assert!(current().is_none(), "replaced by a stream of ours");

    shared.set_current_player(Some(cloud_stream("ya")));
    note(shared, &ours(Command::StopPlayer)).await;
    assert!(current().is_none());

    while station.events.try_recv().is_ok() {}
    assert!(!shared.stop_ring().await, "nothing rings");
    shared.deps.sounding.ringing.store(true, Ordering::Relaxed);
    assert!(shared.stop_ring().await);
    let stopped = Event::Done(Command::Stop, By::Cloud);
    let told: Vec<Event> = std::iter::from_fn(|| station.events.try_recv().ok()).collect();
    assert!(told.contains(&stopped), "{told:?}");
}

#[tokio::test]
async fn what_the_cloud_stops_and_pauses_goes_through_the_speaker() {
    let (mut station, _) = pipeline(|_, _, _| vec![]).await;
    let both = [player_pause_directive(), audio_stop_directive()];
    execute_directives(&station.shared, &both, None).await;
    for command in [Command::Pause, Command::StopPlayer] {
        let told = station.events.try_recv().unwrap();
        assert_eq!(told, Event::Done(command, By::Cloud));
    }
}

#[tokio::test]
async fn the_next_track_button_asks_the_cloud_only_while_its_stream_has_one() {
    let (told, mut asked) = mpsc::unbounded_channel();
    let (station, _) = pipeline(move |_, _, event| {
        if matches!(event, C::TextInput(_)) {
            told.send(()).unwrap();
        }
        vec![]
    })
    .await;
    let shared = &station.shared;
    let next = Event::Done(Command::Next, By::Button);
    note(shared, &next).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(asked.try_recv().is_err(), "nothing of the cloud's plays");

    shared.set_pending_next(Some(StackCallback {
        name: "next".into(),
        payload: None,
    }));
    note(shared, &next).await;
    let by = Duration::from_secs(5);
    let asked = tokio::time::timeout(by, asked.recv()).await;
    assert_eq!(asked.unwrap(), Some(()));
}

/// The journal's lines of the turn whose lines hold `mark`, without the time
/// and the request ID.
fn journalled(mark: &str) -> Vec<String> {
    let lines = crate::journal::recent();
    let split = |line: &str| {
        let (_, rest) = line.split_once(' ')?;
        let (id, what) = rest.split_once(": ")?;
        Some((id.to_owned(), what.to_owned()))
    };
    let lines: Vec<_> = lines.iter().filter_map(|l| split(l)).collect();
    let (id, _) = lines.iter().find(|(_, what)| what.contains(mark)).unwrap();
    let ours = lines.iter().filter(|(i, _)| i == id);
    let ms = regex::Regex::new(r"\d+ ms").unwrap();
    ours.map(|(_, what)| ms.replace(what, "N ms").into_owned())
        .collect()
}

#[tokio::test]
async fn turns_past_the_pipeline_are_journalled_as_its_own() {
    let mark = uuid::Uuid::new_v4().to_string();
    let (phrase_said, said) = (mark.clone(), format!("Ответ {mark}."));
    let answered = said.clone();
    let reply = move |id: &str| {
        let voice = VoiceResponse {
            output_speech: Some(OutputSpeech { text: Some(said) }),
            ..Default::default()
        };
        vec![
            server_event(id, None, recognized("не до конца", false)),
            server_event(id, None, recognized(&phrase_said, true)),
            answer(id, voice, vec![sound_set_level_directive(8)]),
        ]
    };
    let station = Station::new();
    station.connect(cloud(reply, false, false).await).await;
    handle_voice_turn(station.shared.clone(), phrase(false).0).await;
    assert_eq!(
        journalled(&mark),
        [
            format!("stt N ms via stt alice: {mark}"),
            "route @alice by yandex in N ms".into(),
            format!("llm N ms via llm alice: {answered}"),
            r#"tool sound_set_level N ms (yandex): {"ok":true}"#.into(),
            "done in N ms".into(),
        ]
    );

    let typed = uuid::Uuid::new_v4().to_string();
    let station = Station::new();
    station.connect(cloud(|_| vec![], false, false).await).await;
    let turn = run_text_turn(&station.shared, &typed);
    let _ = tokio::time::timeout(Duration::from_millis(100), turn).await;
    assert_eq!(
        journalled(&typed),
        [
            format!("typed: {typed}"),
            "route @alice by yandex in N ms".into(),
            "cancelled".into(),
        ]
    );
}
