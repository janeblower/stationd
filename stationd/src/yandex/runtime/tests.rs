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
use tokio::sync::{mpsc, watch};
use tokio_tungstenite::tungstenite::Message;

use super::commands::glagol_command_loop;
use super::execute::execute_directives;
use super::ringing::remind;
use super::state::SharedState;
use super::turn::run_text_turn;
use super::voice::handle_voice_turn;
use super::{AbortOnDrop, YandexDeps, prepare};
use crate::brain::Brain;
use crate::device::sound_set_level_directive;
use crate::duck::{Ducker, Mixer};
use crate::maind::Spot;
use crate::platform::bluetooth::{BluetoothController, BluezBus};
use crate::platform::{MicMute, Player as MediaPlayer, Volume};
use crate::proto::{
    AliceResponse, AliceResponseHeader, Directive, EventHeader, OutputSpeech, Response,
    ServerEvent, ServerMessage, SynchronizeStateResponse, TtsSpeak, VoiceResponse,
    client_event::Event as C, client_message, server_event::Event as S, server_message,
    stream_control,
};
use crate::ring::Ring;
use crate::schedule::{Kind as ScheduleKind, Schedule};
use crate::voice::Sounding;
use crate::wire::{ClientFrame, decode_client, encode_server};
use crate::yandex::YandexConfig;
use crate::yandex::auth::{AccountInfo, AccountStorage, AccountType, AuthEndpoints, AuthManager};
use crate::yandex::backend::BackendClient;
use crate::yandex::glagol::{GlagolCommand, GlagolState};
use crate::yandex::identity::DeviceIdentity;
use crate::yandex::keymaster::Signer;
use crate::yandex::uniproxy::{UniProxyHandle, UniProxySettings};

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
struct Station {
    dir: PathBuf,
    shared: Arc<SharedState>,
    follow_up: mpsc::UnboundedReceiver<()>,
}

impl Station {
    fn new() -> Self {
        Self::at(std::env::temp_dir().join(format!("stationd-rt-{}", uuid::Uuid::new_v4())))
    }

    fn at(dir: PathBuf) -> Self {
        let _ = rustls::crypto::ring::default_provider().install_default();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("last_vendor_volume"), "6").unwrap();
        std::fs::write(dir.join("is_speaker_muted"), "0").unwrap();
        let acct_path = dir.join("account_storage.dat");
        let storage = AccountStorage {
            accounts: vec![AccountInfo {
                id: 42,
                x_token: "x-rt".into(),
                auth_token: "tok-rt".into(),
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
        let schedule = Arc::new(Schedule::load(path, tz).unwrap().ringing_here(true));
        let player = Arc::new(MediaPlayer::new(schedule.clone()).unwrap());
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
        let config = r#"{"listen": "127.0.0.1:0", "timezone": "UTC"}"#;
        let brain = Brain::new(
            crate::config::Config::from_json(config).unwrap(),
            Default::default(),
            reqwest::Client::new(),
        );
        let deps = YandexDeps {
            brain: Arc::new(brain),
            volume,
            player,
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
            follow_up,
        }
    }

    async fn connect(&self, addr: SocketAddr) {
        let settings = UniProxySettings {
            url: format!("ws://{addr}/uni.ws"),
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

/// Answers the hello and nothing after it.
async fn mute_cloud() -> SocketAddr {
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
        while ws.next().await.is_some() {}
    });
    addr
}

#[tokio::test]
async fn cloud_alarm_ids_outlive_a_restart() {
    let station = Station::new();
    let alarm = |id: &str| {
        crate::device::alarm_add_directive(
            id,
            jiff::civil::time(7, 30, 0, 0),
            &crate::device::AlarmDays::Weekdays(vec![1]),
            &jiff::tz::TimeZone::UTC,
            "",
        )
    };
    execute_directives(&station.shared, &[alarm("ya-1"), alarm("ya-2")], None).await;

    let restarted = Station::at(station.dir.clone());
    let shared = &restarted.shared;
    let cancel = |id: &str| [crate::device::alarm_cancel_directive(id)];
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
    station.connect(mute_cloud().await).await;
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
    let timer_dir = crate::device::timer_set_directive("yt-1", 1000, 30, "чай");
    execute_directives(&shared, &[timer_dir], None).await;
    assert_eq!(shared.deps.schedule.list().len(), 1);
    let st_with_timer = shared.device_state().await;
    let timers = st_with_timer.timers.expect("active_timers populated");
    assert_eq!(timers.active_timers.len(), 1);
    assert_eq!(timers.active_timers[0].timer_id, "yt-1");
    assert!(!timers.active_timers[0].paused);
    execute_directives(
        &shared,
        &[crate::device::timer_pause_directive("yt-1")],
        None,
    )
    .await;
    assert!(shared.deps.schedule.list()[0].paused_left.is_some());
    assert!(shared.device_state().await.timers.unwrap().active_timers[0].paused);
    execute_directives(
        &shared,
        &[crate::device::timer_resume_directive("yt-1")],
        None,
    )
    .await;
    assert!(shared.deps.schedule.list()[0].paused_left.is_none());
    execute_directives(
        &shared,
        &[crate::device::timer_cancel_directive("yt-1")],
        None,
    )
    .await;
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
    assert!(shared.dnd.load(Ordering::Relaxed));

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
    let alarm_dir = crate::device::alarm_add_directive(
        "ya-1",
        jiff::civil::time(7, 30, 0, 0),
        &crate::device::AlarmDays::Weekdays(vec![1, 3, 5]),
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

    execute_directives(
        &shared,
        &[crate::device::alarm_cancel_directive("ya-1")],
        None,
    )
    .await;
    assert!(shared.device_state().await.alarms_state.is_empty());

    // Verify @@mm_stack_engine_get_next callback capture
    let stack_dir = Directive {
        directive_type: "server_action".into(),
        name: "@@mm_stack_engine_get_next".into(),
        analytics_type: String::new(),
        is_led_silent: false,
        payload: Some(crate::device::json_struct(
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
