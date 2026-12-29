use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Duration;

use anyhow::Result;
use futures_util::{SinkExt, StreamExt};
use jiff::Timestamp;
use tokio::net::TcpListener;
use tokio::sync::{broadcast, mpsc, watch};
use tokio_tungstenite::tungstenite::Message;

use super::commands::glagol_command_loop;
use super::execute::execute_directives;
use super::ringing::remind;
use super::state::SharedState;
use super::turn::{TURN_TIMEOUT, run_server_action, run_text_turn};
use super::voice::handle_voice_turn;
use super::{AbortOnDrop, YandexDeps, prepare};
use crate::brain::Brain;
use crate::duck::{Ducker, Mixer};
use crate::listen::Spot;
use crate::platform::bluetooth::{BluetoothController, BluezBus};
use crate::platform::{MicMute, Volume};
use crate::proto::{
    AliceResponse, AliceResponseHeader, Directive, EventHeader, OutputSpeech, Response,
    ServerEvent, ServerMessage, SynchronizeStateResponse, TtsSpeak, VoiceResponse,
    client_event::Event as C, client_message, server_event::Event as S, server_message,
    stream_control,
};
use crate::ring::Ring;
use crate::schedule::{Kind as ScheduleKind, Schedule};
use crate::speaker::Event;
use crate::voice::Sounding;
use crate::wire::{ClientFrame, audio_frame, decode_client, encode_server};
use crate::yandex::YandexConfig;
use crate::yandex::auth::{AccountInfo, AccountStorage, AccountType, AuthEndpoints, AuthManager};
use crate::yandex::backend::BackendClient;
use crate::yandex::glagol::{GlagolCommand, GlagolState};
use crate::yandex::identity::DeviceIdentity;
use crate::yandex::keymaster::Signer;
use crate::yandex::test_directives::{
    alarm_add_directive, alarm_cancel_directive, sound_set_level_directive, timer_cancel_directive,
    timer_pause_directive, timer_resume_directive, timer_set_directive,
};
use crate::yandex::uniproxy::{UniProxyHandle, UniProxySettings};

mod native;

pub(crate) use native::pipeline;

struct FakeMixer(Arc<AtomicU8>);
impl Mixer for FakeMixer {
    fn get(&self) -> io::Result<u8> {
        Ok(self.0.load(Ordering::SeqCst))
    }
    fn set(&self, value: u8) -> io::Result<()> {
        self.0.store(value, Ordering::SeqCst);
        Ok(())
    }
}

struct FakeSigner;
impl Signer for FakeSigner {
    fn sign<'a>(
        &'a self,
        _data: &'a [u8],
    ) -> Pin<Box<dyn Future<Output = Result<Vec<u8>>> + Send + 'a>> {
        Box::pin(async { Ok(b"fake-sig".to_vec()) })
    }
}

struct FakeBus;
impl BluezBus for FakeBus {
    fn set_property(&self, _: &str, _: &str, _: &str, _: &str) -> Result<()> {
        Ok(())
    }
    fn call(&self, _: &str, _: &str, _: &str, _: &[&str]) -> Result<String> {
        Ok(String::new())
    }
}

fn server_event(header: EventHeader, event: S) -> Vec<u8> {
    encode_server(&ServerMessage {
        message: Some(server_message::Message::Event(ServerEvent {
            header: Some(header),
            event: Some(event),
        })),
    })
}

/// A runtime with fake hardware and no session yet.
pub(crate) struct Station {
    dir: PathBuf,
    shared: Arc<SharedState>,
    events: broadcast::Receiver<Event>,
    follow_up: mpsc::UnboundedReceiver<()>,
}

impl Station {
    fn new() -> Self {
        Self::at(std::env::temp_dir().join(format!("stationd-rt-{}", uuid::Uuid::new_v4())))
    }

    fn at(dir: PathBuf) -> Self {
        Self::answering(dir, false)
    }

    fn answering(dir: PathBuf, pipeline: bool) -> Self {
        let _ = rustls::crypto::ring::default_provider().install_default();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("last_vendor_volume"), "6").unwrap();
        std::fs::write(dir.join("is_speaker_muted"), "0").unwrap();
        let acct_path = dir.join("account_storage.dat");
        let storage = AccountStorage {
            accounts: vec![AccountInfo {
                id: 42,
                x_token: "x-rt".into(),
                auth_token: "y0_test".into(),
                refresh_token: "r-rt".into(),
                x_token_expires_at: u64::MAX,
                account_type: AccountType::Owner as i32,
            }],
            active_uid: 42,
        };
        storage.save_atomic(&acct_path).unwrap();

        let mixer_val = Arc::new(AtomicU8::new(100));
        let volume = Arc::new(Volume::new(Box::new(FakeMixer(mixer_val.clone())), &dir));
        let tz = jiff::tz::TimeZone::get("UTC").unwrap();
        let path = Some(dir.join("schedule.json"));
        let schedule = Arc::new(Schedule::load(path, tz).unwrap());
        let speaker =
            Arc::new(crate::station::Station::new(volume.clone(), schedule.clone()).unwrap());
        let events = speaker.events();
        let ring = Ring::spawn(&dir.join("fb"), &dir, &dir.join("left"), true);
        let ducker = Arc::new(Ducker::new(
            Box::new(FakeMixer(mixer_val.clone())),
            dir.join("duck"),
        ));
        let sounding = Arc::new(Sounding::default());
        let bluetooth = Arc::new(BluetoothController::new(
            Box::new(FakeBus),
            "/org/bluez/hci0",
        ));

        let identity = DeviceIdentity {
            device_id: "L00TEST0000001".into(),
            device_type: "yandexmicro".into(),
            manufacturer: "Yandex".into(),
            software_version: "0.369.1".into(),
            os: "Linux".into(),
            os_version: "1.0".into(),
            app_id: "aliced".into(),
            app_version: "1.0".into(),
            uuid: "0123456789abcdef0123456789abcdef".into(),
            ..DeviceIdentity::default()
        };
        let http = reqwest::Client::new();
        let auth = Arc::new(
            AuthManager::new(
                http.clone(),
                AuthEndpoints::new("Лайт"),
                &identity.device_id,
                &acct_path,
            )
            .unwrap(),
        );
        let backend = Arc::new(BackendClient::new(
            http,
            "http://127.0.0.1:1",
            identity.clone(),
            Arc::new(FakeSigner),
        ));
        let (follow_tx, follow_up) = mpsc::unbounded_channel();
        let mute = Arc::new(MicMute::default());
        let config = r#"{"timezone": "UTC"}"#;
        let brain = Brain::new(
            crate::config::Config::from_json(config).unwrap(),
            Default::default(),
            reqwest::Client::new(),
        );
        let deps = YandexDeps {
            brain: Arc::new(brain),
            volume,
            player: speaker.player.clone(),
            speaker,
            schedule,
            ring,
            ducker,
            sounding,
            bluetooth,
            mute,
            follow_up: Some(follow_tx),
            lang: "ru-RU".into(),
            timezone: "UTC".into(),
            schedule_ids: dir.join("yandex-schedule.json"),
            pipeline,
        };
        let shared = SharedState::new(
            YandexConfig::default(),
            identity,
            auth,
            backend,
            deps,
            watch::channel(GlagolState::default()).0,
        );
        Self {
            dir,
            shared: Arc::new(shared),
            events,
            follow_up,
        }
    }

    async fn connect(&self, addr: SocketAddr) {
        self.connect_to(format!("ws://{addr}/uni.ws")).await;
    }

    async fn connect_to(&self, url: String) {
        let settings = UniProxySettings {
            url,
            ..UniProxySettings::default()
        };
        let (handle, _, _) = UniProxyHandle::connect(
            settings,
            self.shared.identity.clone(),
            self.shared.auth.credentials().unwrap(),
        )
        .await
        .unwrap();
        *self.shared.session.write().await = Some(handle);
    }
}

impl Drop for Station {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Answers the hello, then the first request with the frames `reply` makes for
/// its message ID, and hangs up if asked. A voice request is answered once its
/// audio ends, or at once if `early`.
async fn cloud(
    reply: impl FnOnce(&str) -> Vec<Vec<u8>> + Send + 'static,
    early: bool,
    hang_up: bool,
) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
        ws.next().await.unwrap().unwrap();
        ws.send(Message::binary(server_event(
            EventHeader::default(),
            S::SynchronizeStateResponse(SynchronizeStateResponse::default()),
        )))
        .await
        .unwrap();
        let mut id = None;
        while let Some(Ok(Message::Binary(frame))) = ws.next().await {
            let ClientFrame::Proto(message) = decode_client(&frame).unwrap() else {
                continue;
            };
            match message.message {
                Some(client_message::Message::Event(event)) if id.is_none() => {
                    id = Some(event.header.unwrap().message_id);
                    if early || !matches!(event.event, Some(C::VoiceInput(_))) {
                        break;
                    }
                }
                Some(client_message::Message::StreamControl(_)) => break,
                _ => {}
            }
        }
        for frame in reply(&id.unwrap()) {
            ws.send(Message::binary(frame)).await.unwrap();
        }
        if !hang_up {
            while ws.next().await.is_some() {}
        }
    });
    addr
}

fn answer(id: &str, voice: VoiceResponse, directives: Vec<Directive>) -> Vec<u8> {
    server_event(
        EventHeader {
            ref_message_id: id.into(),
            ..Default::default()
        },
        S::AliceResponse(Box::new(AliceResponse {
            voice_response: Some(voice),
            response: Some(Response {
                cards: vec![],
                directives,
            }),
            ..Default::default()
        })),
    )
}

/// Stream 2 with one chunk of speech, up to its end.
fn speech(id: &str) -> Vec<Vec<u8>> {
    let start = EventHeader {
        ref_message_id: id.into(),
        stream_id: Some(2),
        ..Default::default()
    };
    let end = ServerMessage {
        message: Some(server_message::Message::StreamControl(
            crate::proto::StreamControl {
                stream_id: 2,
                ..Default::default()
            },
        )),
    };
    vec![
        server_event(start, S::TtsSpeak(TtsSpeak::default())),
        audio_frame(2, b"OggS"),
        encode_server(&end),
    ]
}

fn spoken(should_listen: bool) -> VoiceResponse {
    VoiceResponse {
        has_voice_response: true,
        should_listen,
        ..Default::default()
    }
}

/// Speech for another request, then an answer with speech and volume 8.
fn spoken_answer(id: &str) -> Vec<Vec<u8>> {
    let loud = vec![sound_set_level_directive(8)];
    let mut frames = vec![answer("other", spoken(true), vec![])];
    frames.extend(speech("other"));
    frames.push(answer(id, spoken(true), loud));
    frames.extend(speech(id));
    frames
}

/// A phrase that has ended, or one that goes on until the sender is dropped.
fn phrase(goes_on: bool) -> (Spot, Option<mpsc::UnboundedSender<Arc<[i16]>>>) {
    let (pcm, audio) = mpsc::unbounded_channel();
    pcm.send(Arc::from(vec![100i16; 1600])).unwrap();
    let spot = Spot {
        phrase: Box::pin(async { Err("none".into()) }),
        audio,
        confirm: None,
        verdict: None,
        button: true,
    };
    (spot, goes_on.then_some(pcm))
}

#[derive(Debug, Clone, Copy)]
enum Turn {
    Voice,
    Text,
    Action,
}

impl Turn {
    async fn run(self, station: &Station) -> bool {
        let shared = station.shared.clone();
        match self {
            Self::Voice => handle_voice_turn(shared, phrase(false).0).await,
            Self::Text => return run_text_turn(&shared, "привет").await,
            Self::Action => run_server_action(shared, "next".into(), None).await,
        }
        false
    }
}

/// The states Glagol clients were told, without repeats.
fn told(updates: &mut broadcast::Receiver<GlagolState>) -> Vec<String> {
    let mut states: Vec<String> =
        std::iter::from_fn(|| updates.try_recv().ok().map(|s| s.alice_state)).collect();
    states.dedup();
    states
}

#[tokio::test]
async fn each_turn_carries_out_a_spoken_answer_and_shows_what_it_should() {
    for (turn, states, shows, said, follows) in [
        (
            Turn::Voice,
            &["LISTENING", "THINKING", "SPEAKING", "IDLE"][..],
            3,
            false,
            true,
        ),
        (
            Turn::Text,
            &["THINKING", "SPEAKING", "IDLE"][..],
            2,
            true,
            false,
        ),
        (Turn::Action, &["IDLE"][..], 0, false, false),
    ] {
        let mut station = Station::new();
        station
            .connect(cloud(spoken_answer, false, false).await)
            .await;
        let mut updates = station.shared.glagol_updates.subscribe();
        assert_eq!(turn.run(&station).await, said, "{turn:?}");
        assert_eq!(told(&mut updates), states, "{turn:?}");
        let shown = station.shared.deps.ring.shown().borrow().0;
        assert_eq!(shown, shows, "{turn:?}");
        let level = std::fs::read_to_string(station.dir.join("last_vendor_volume")).unwrap();
        assert_eq!(level, "16", "{turn:?}");
        assert_eq!(station.follow_up.try_recv().is_ok(), follows, "{turn:?}");
        assert!(
            !station
                .shared
                .deps
                .sounding
                .answering
                .load(Ordering::Relaxed)
        );
    }
}

#[tokio::test]
async fn an_answer_without_speech_ends_each_turn_at_once() {
    for turn in [Turn::Voice, Turn::Text, Turn::Action] {
        let station = Station::new();
        let quiet = |id: &str| {
            let loud = vec![sound_set_level_directive(8)];
            vec![answer(id, VoiceResponse::default(), loud)]
        };
        station.connect(cloud(quiet, false, false).await).await;
        let ended = tokio::time::timeout(Duration::from_secs(5), turn.run(&station)).await;
        assert_eq!(ended, Ok(false), "{turn:?}");
        let level = std::fs::read_to_string(station.dir.join("last_vendor_volume")).unwrap();
        assert_eq!(level, "16", "{turn:?}");
    }
}

#[tokio::test]
async fn a_lost_link_ends_each_turn_at_once() {
    for turn in [Turn::Voice, Turn::Text, Turn::Action] {
        let station = Station::new();
        let cut = |id: &str| {
            vec![answer(
                id,
                spoken(false),
                vec![sound_set_level_directive(8)],
            )]
        };
        station.connect(cloud(cut, false, true).await).await;
        let ended = tokio::time::timeout(Duration::from_secs(5), turn.run(&station)).await;
        assert_eq!(ended, Ok(false), "{turn:?}");
        let level = std::fs::read_to_string(station.dir.join("last_vendor_volume")).unwrap();
        assert_eq!(level, "16", "{turn:?}: what came is carried out");
    }
}

#[tokio::test]
async fn each_turn_gives_a_silent_cloud_the_same_time() {
    for turn in [Turn::Voice, Turn::Text, Turn::Action] {
        let station = Station::new();
        station.connect(cloud(|_| vec![], false, false).await).await;
        tokio::time::pause();
        let started = tokio::time::Instant::now();
        assert!(!turn.run(&station).await);
        let took = started.elapsed();
        tokio::time::resume();
        assert!(
            (TURN_TIMEOUT..TURN_TIMEOUT + Duration::from_secs(1)).contains(&took),
            "{turn:?}: {took:?}"
        );
        assert_eq!(station.shared.glagol_state.borrow().alice_state, "IDLE");
    }
}

#[tokio::test]
async fn an_answer_before_the_end_of_the_phrase_is_kept() {
    let mut station = Station::new();
    station
        .connect(cloud(spoken_answer, true, false).await)
        .await;
    let (spot, _going_on) = phrase(true);
    handle_voice_turn(station.shared.clone(), spot).await;
    let level = std::fs::read_to_string(station.dir.join("last_vendor_volume")).unwrap();
    assert_eq!(level, "16");
    assert!(station.follow_up.try_recv().is_ok());
}

#[tokio::test]
async fn music_in_the_answer_leaves_no_follow_up() {
    let mut station = Station::new();
    let music = |id: &str| {
        let play = Directive {
            name: "audio_play".into(),
            ..Default::default()
        };
        let mut frames = vec![answer(id, spoken(true), vec![play])];
        frames.extend(speech(id));
        frames
    };
    station.connect(cloud(music, false, false).await).await;
    handle_voice_turn(station.shared.clone(), phrase(false).0).await;
    assert!(station.follow_up.try_recv().is_err());
}

#[tokio::test]
async fn cloud_alarm_ids_outlive_a_restart() {
    let station = Station::new();
    let alarm = |id: &str| {
        alarm_add_directive(
            id,
            jiff::civil::time(7, 30, 0, 0),
            &[1],
            &jiff::tz::TimeZone::UTC,
            "",
        )
    };
    execute_directives(&station.shared, &[alarm("ya-1"), alarm("ya-2")], None).await;

    let restarted = Station::at(station.dir.clone());
    let shared = &restarted.shared;
    let cancel = |id: &str| [alarm_cancel_directive(id)];
    execute_directives(shared, &cancel("ya-1"), None).await;
    let left = shared.deps.schedule.list();
    assert_eq!(left.len(), 1);
    assert_eq!(
        shared.resolve_schedule_id("ya-2", ScheduleKind::Alarm),
        Some(left[0].id)
    );
    execute_directives(shared, &cancel("ya-unknown"), None).await;
    assert_eq!(shared.deps.schedule.list().len(), 1, "the only one stays");
}

#[tokio::test]
async fn the_id_of_a_gone_entry_is_forgotten() {
    let station = Station::new();
    let shared = &station.shared;
    let schedule = &shared.deps.schedule;
    let old = schedule.add_timer(Timestamp::now(), 60, "").unwrap();
    shared.map_schedule_id("ya-old".into(), old.id);
    schedule.cancel(old.id).unwrap();
    shared.forget_gone_schedule_ids();
    let new = schedule.add_timer(Timestamp::now(), 60, "").unwrap();
    assert_eq!(new.id, old.id);
    assert_eq!(
        shared.resolve_schedule_id("ya-old", ScheduleKind::Timer),
        None
    );
}

#[tokio::test]
async fn a_reminder_nobody_can_say_rings() {
    let station = Station::new();
    remind(station.shared.clone(), "Купить хлеб".into()).await;
    assert!(station.shared.ring_task.lock().await.is_some());
}

#[test]
fn a_runtime_without_an_identity_is_refused_before_it_takes_the_voice() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    assert!(prepare(YandexConfig::default()).is_err());
}

#[tokio::test]
async fn a_false_wake_word_shows_and_sends_nothing() {
    let station = Station::new();
    let state = station.shared.glagol_state.subscribe();
    let spot = Spot {
        phrase: Box::pin(async { Err("none".into()) }),
        audio: mpsc::unbounded_channel().1,
        confirm: None,
        verdict: Some(Box::pin(async { false })),
        button: false,
    };
    handle_voice_turn(station.shared.clone(), spot).await;
    assert!(!state.has_changed().unwrap());
}

#[tokio::test]
async fn a_volume_command_does_not_wait_for_a_text_turn() {
    let station = Station::new();
    station.connect(cloud(|_| vec![], false, false).await).await;
    let shared = station.shared.clone();
    let mut state = shared.glagol_state.subscribe();
    let (commands, received) = mpsc::unbounded_channel();
    let _task = AbortOnDrop(tokio::spawn(glagol_command_loop(shared, received)));
    commands
        .send(GlagolCommand::SendText("расскажи сказку".into()))
        .unwrap();
    let asking = state.wait_for(|s| s.alice_state == "THINKING");
    drop(asking.await.unwrap());
    commands.send(GlagolCommand::SetVolume(0.4)).unwrap();
    commands.send(GlagolCommand::Stop).unwrap();
    let stopped = state.wait_for(|s| s.alice_state == "IDLE");
    drop(
        tokio::time::timeout(Duration::from_secs(5), stopped)
            .await
            .unwrap()
            .unwrap(),
    );
    let level = std::fs::read_to_string(station.dir.join("last_vendor_volume")).unwrap();
    assert_eq!(level, "8");
}

#[tokio::test]
async fn glagol_text_turn_and_directives_drive_uniproxy_and_volume() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let server = tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
        // 1. SynchronizeStateRequest
        let Message::Binary(b) = ws.next().await.unwrap().unwrap() else {
            panic!()
        };
        let ClientFrame::Proto(m) = decode_client(&b).unwrap() else {
            panic!()
        };
        let sync_id = match m.message {
            Some(client_message::Message::Event(ev)) => ev.header.unwrap().message_id,
            _ => panic!(),
        };
        ws.send(Message::binary(server_event(
            EventHeader {
                message_id: "s-sync".into(),
                ref_message_id: sync_id,
                ..Default::default()
            },
            S::SynchronizeStateResponse(SynchronizeStateResponse {
                session_id: "rt-sess-1".into(),
            }),
        )))
        .await
        .unwrap();

        // 2. TextInput + ContinueRequest
        let Message::Binary(b) = ws.next().await.unwrap().unwrap() else {
            panic!()
        };
        let ClientFrame::Proto(m) = decode_client(&b).unwrap() else {
            panic!()
        };
        let text_id = match m.message {
            Some(client_message::Message::Event(ev)) => {
                assert!(matches!(ev.event, Some(C::TextInput(_))));
                ev.header.unwrap().message_id
            }
            _ => panic!(),
        };
        let _ = ws.next().await; // ContinueRequest

        // Reply with AliceResponse containing sound_set_level(8) and no TTS stream
        ws.send(Message::binary(server_event(
            EventHeader {
                message_id: "s-resp".into(),
                ref_message_id: text_id,
                ..Default::default()
            },
            S::AliceResponse(Box::new(AliceResponse {
                header: Some(AliceResponseHeader {
                    request_id: Some("r1".into()),
                    ..Default::default()
                }),
                voice_response: Some(VoiceResponse {
                    output_speech: Some(OutputSpeech {
                        text: Some("Громкость 8".into()),
                    }),
                    should_listen: false,
                    has_voice_response: false,
                }),
                response: Some(Response {
                    cards: vec![],
                    directives: vec![sound_set_level_directive(8)],
                }),
            })),
        )))
        .await
        .unwrap();

        // Also verify VoiceInput stream close path
        let Message::Binary(b) = ws.next().await.unwrap().unwrap() else {
            panic!()
        };
        let ClientFrame::Proto(m) = decode_client(&b).unwrap() else {
            panic!()
        };
        let voice_id = match m.message {
            Some(client_message::Message::Event(ev)) => {
                assert!(matches!(ev.event, Some(C::VoiceInput(_))));
                ev.header.unwrap().message_id
            }
            _ => panic!(),
        };
        let mut saw_audio = false;
        while let Some(Ok(Message::Binary(frame))) = ws.next().await {
            match decode_client(&frame).unwrap() {
                ClientFrame::Audio { data, .. } if data.starts_with(b"OggS") => {
                    saw_audio = true;
                }
                ClientFrame::Proto(m) => {
                    if matches!(
                        m.message,
                        Some(client_message::Message::StreamControl(
                            crate::proto::StreamControl {
                                action: Some(stream_control::Action::Close(_)),
                                ..
                            }
                        ))
                    ) {
                        break;
                    }
                }
                _ => {}
            }
        }
        assert!(saw_audio);

        ws.send(Message::binary(server_event(
            EventHeader {
                message_id: "s-vresp".into(),
                ref_message_id: voice_id.clone(),
                ..Default::default()
            },
            S::AliceResponse(Box::new(AliceResponse {
                header: Some(AliceResponseHeader {
                    request_id: Some("r2".into()),
                    ..Default::default()
                }),
                voice_response: Some(VoiceResponse {
                    output_speech: Some(OutputSpeech {
                        text: Some("Ок".into()),
                    }),
                    should_listen: false,
                    has_voice_response: false,
                }),
                response: Some(Response {
                    cards: vec![],
                    directives: vec![Directive {
                        name: "sound_set_level".into(),
                        ..sound_set_level_directive(4)
                    }],
                }),
            })),
        )))
        .await
        .unwrap();
        let _ = TtsSpeak {
            format: "audio/opus".into(),
            ..Default::default()
        };
    });

    let mut station = Station::new();
    station.connect(addr).await;
    let shared = station.shared.clone();
    let dir = station.dir.clone();
    let glagol_rx = shared.glagol_state.subscribe();

    run_text_turn(&shared, "громкость 8").await;
    assert_eq!(
        std::fs::read_to_string(dir.join("last_vendor_volume")).unwrap(),
        "16"
    );
    assert!((glagol_rx.borrow().volume - 0.8).abs() < 1e-6);

    // Verify timer_set -> TDeviceState.timers -> pause/resume -> cancel and alarm_add -> alarms_state iCal
    let timer_dir = timer_set_directive("yt-1", 1000, 30, "чай");
    execute_directives(&shared, &[timer_dir], None).await;
    assert_eq!(shared.deps.schedule.list().len(), 1);
    let st_with_timer = shared.device_state().await;
    let timers = st_with_timer.timers.expect("active_timers populated");
    assert_eq!(timers.active_timers.len(), 1);
    assert_eq!(timers.active_timers[0].timer_id, "yt-1");
    assert!(!timers.active_timers[0].paused);
    execute_directives(&shared, &[timer_pause_directive("yt-1")], None).await;
    assert!(shared.deps.schedule.list()[0].paused_left.is_some());
    assert!(shared.device_state().await.timers.unwrap().active_timers[0].paused);
    execute_directives(&shared, &[timer_resume_directive("yt-1")], None).await;
    assert!(shared.deps.schedule.list()[0].paused_left.is_none());
    execute_directives(&shared, &[timer_cancel_directive("yt-1")], None).await;
    assert!(shared.deps.schedule.list().is_empty());

    // Verify live 5-band Equalizer protobuf directive (TSetFixedEqualizerBandsDirective)
    use prost::Message as _;
    let eq_proto = crate::yandex::uniproxy_proto::SetFixedEqualizerBandsDirective {
        gains: vec![3.0, 1.5, 0.0, -1.0, 4.0],
        name: "set_fixed_equalizer_bands_directive".into(),
    };
    let eq_dir = Directive {
        directive_type: "client_action".into(),
        name: "set_fixed_equalizer_bands_directive".into(),
        analytics_type: String::new(),
        is_led_silent: false,
        payload: None,
        payload_raw: eq_proto.encode_to_vec(),
    };
    execute_directives(&shared, &[eq_dir], None).await;
    assert_eq!(shared.deps.player.equalizer().0, [3.0, 1.5, 0.0, -1.0, 4.0]);

    // Verify DND protobuf directive (TSetDoNotDisturbStateDirective)
    let dnd_proto = crate::yandex::uniproxy_proto::SetDoNotDisturbStateDirective {
        state: 1,
        name: "set_do_not_disturb_state_directive".into(),
    };
    let dnd_dir = Directive {
        directive_type: "client_action".into(),
        name: "set_do_not_disturb_state_directive".into(),
        analytics_type: String::new(),
        is_led_silent: false,
        payload: None,
        payload_raw: dnd_proto.encode_to_vec(),
    };
    execute_directives(&shared, &[dnd_dir], None).await;
    assert!(shared.is_dnd_active());

    // Verify TNotifyDirective (in DND -> passive hold; cleared when empty)
    let notif_proto = crate::yandex::uniproxy_proto::NotifyDirective {
        name: "notify_directive".into(),
        notifications: vec![crate::yandex::uniproxy_proto::NotificationItem { id: "n-1".into() }],
        ring: 1,
        version_id: "v1".into(),
    };
    let notif_dir = Directive {
        directive_type: "client_action".into(),
        name: "notify_directive".into(),
        analytics_type: String::new(),
        is_led_silent: false,
        payload: None,
        payload_raw: notif_proto.encode_to_vec(),
    };
    execute_directives(&shared, &[notif_dir], None).await;
    assert!(shared.notif_ring_hold.lock().await.is_some());
    let notif_clear = Directive {
        directive_type: "client_action".into(),
        name: "notify_directive".into(),
        analytics_type: String::new(),
        is_led_silent: false,
        payload: None,
        payload_raw: crate::yandex::uniproxy_proto::NotifyDirective::default().encode_to_vec(),
    };
    execute_directives(&shared, &[notif_clear], None).await;
    assert!(shared.notif_ring_hold.lock().await.is_none());

    let alarm_tz = jiff::tz::TimeZone::get("UTC").unwrap();
    let alarm_dir = alarm_add_directive(
        "ya-1",
        jiff::civil::time(7, 30, 0, 0),
        &[1, 3, 5],
        &alarm_tz,
        "Подъём",
    );
    execute_directives(&shared, &[alarm_dir], None).await;
    let state = shared.device_state().await;
    assert!(state.alarms_state.contains("BEGIN:VCALENDAR"));
    assert!(state.alarms_state.contains("BYDAY=MO,WE,FR"));
    assert!(state.alarm_state.is_some());

    // Verify alarm max level & custom melody protobuf directives + DeviceState reporting
    let max_lvl_proto = crate::yandex::uniproxy_proto::AlarmUpdateSoundLevelDirective {
        name: "alarm_update_sound_level_directive".into(),
        sound_level_info: Some(crate::yandex::uniproxy_proto::AlarmSoundLevelInfo {
            min_level: 1,
            max_level: 9,
            step_ms: 20_000,
            start_gain: 0.0,
            end_gain: 0.0,
        }),
    };
    let max_lvl_dir = Directive {
        directive_type: "client_action".into(),
        name: "alarm_update_sound_level_directive".into(),
        analytics_type: String::new(),
        is_led_silent: false,
        payload: None,
        payload_raw: max_lvl_proto.encode_to_vec(),
    };
    execute_directives(&shared, &[max_lvl_dir], None).await;
    let al_st = shared.device_state().await.alarm_state.unwrap();
    assert_eq!(al_st.max_sound_level, 9);
    assert!(al_st.max_sound_level_is_set);

    // Verify playback speed protobuf directive (TAudioSetSpeedLevelDirective)
    let speed_proto = crate::yandex::uniproxy_proto::AudioSetSpeedLevelDirective {
        speed: 1.5,
        name: "audio_set_speed_level_directive".into(),
    };
    let speed_dir = Directive {
        directive_type: "client_action".into(),
        name: "audio_set_speed_level_directive".into(),
        analytics_type: String::new(),
        is_led_silent: false,
        payload: None,
        payload_raw: speed_proto.encode_to_vec(),
    };
    execute_directives(&shared, &[speed_dir], None).await;
    assert!((shared.deps.player.speed() - 1.5).abs() < 1e-6);

    // Verify child-lock SetBlockedDirective
    let blk_proto = crate::yandex::uniproxy_proto::SetBlockedDirective { is_blocked: true };
    let blk_dir = Directive {
        directive_type: "client_action".into(),
        name: "set_blocked_directive".into(),
        analytics_type: String::new(),
        is_led_silent: false,
        payload: None,
        payload_raw: blk_proto.encode_to_vec(),
    };
    execute_directives(&shared, &[blk_dir], None).await;
    assert!(crate::platform::buttons_blocked());
    crate::platform::set_buttons_blocked(false);

    execute_directives(&shared, &[alarm_cancel_directive("ya-1")], None).await;
    assert!(shared.device_state().await.alarms_state.is_empty());

    // Verify @@mm_stack_engine_get_next callback capture
    let stack_dir = Directive {
        directive_type: "server_action".into(),
        name: "@@mm_stack_engine_get_next".into(),
        analytics_type: String::new(),
        is_led_silent: false,
        payload: Some(crate::proto::json_struct(
            serde_json::json!({"stack_session_id": "s-42"})
                .as_object()
                .unwrap()
                .clone(),
        )),
        payload_raw: Vec::new(),
    };
    execute_directives(&shared, &[stack_dir], None).await;
    let cb = shared.take_pending_next().expect("stack callback captured");
    assert_eq!(cb.name, "@@mm_stack_engine_get_next");

    // Now test a live VoiceInput turn with PCM -> Ogg/Opus streaming
    let (pcm_tx, pcm_rx) = mpsc::unbounded_channel();
    pcm_tx.send(Arc::from(vec![100i16; 1600])).unwrap();
    drop(pcm_tx);
    let spot = Spot {
        phrase: Box::pin(async { Err("none".into()) }),
        audio: pcm_rx,
        confirm: None,
        verdict: None,
        button: true,
    };
    handle_voice_turn(shared.clone(), spot).await;
    assert_eq!(
        std::fs::read_to_string(dir.join("last_vendor_volume")).unwrap(),
        "8"
    );
    assert_eq!(glagol_rx.borrow().alice_state, "IDLE");
    assert!(station.follow_up.try_recv().is_err());

    server.await.unwrap();
}
