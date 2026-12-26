//! Unified native Yandex Station runtime (`yandex.enabled = true`).
//!
//! Replaces `maind` (`aliced`, `syncd`, `glagold`, `mediad`) inside `stationd`:
//! - Loads hardware identity (`DeviceIdentity`) + OP-TEE `KeymasterClient` + `AuthManager`.
//! - Periodically syncs with `quasar.yandex.net` (`/get_sync_info`, `/glagol/device_list`)
//!   and refreshes OAuth credentials before expiry.
//! - Maintains a persistent `wss://uniproxy.alice.yandex.net/uni.ws` AAPI session
//!   with exponential-backoff reconnect and asynchronous `Push` directive execution.
//! - Drives voice turns from `platform.own` (`vqe-capture` + local wake-word spotter
//!   or Action button): streams live Ogg/Opus `VoiceInput`, obeys server
//!   `SpotterValidation` and `AsrResult.end_of_utt`, plays streaming `TtsSpeak`
//!   Ogg/Opus replies through `playback::Player`, and executes ordered `Directive`
//!   sequences (`tts_play_placeholder`, volume, player, timers/alarms, Bluetooth).
//! - Exposes local Glagol TLS WSS (`:1961`) + mDNS (`_yandexio._tcp.local`) once
//!   device certificates arrive from `/glagol/device_list`.

use std::collections::HashMap;
use std::future::Future;
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use jiff::Timestamp;
use prost_types::value::Kind;
use tokio::net::TcpListener;
use tokio::sync::{RwLock, broadcast, mpsc, watch};
use tokio::task::JoinHandle;

use crate::audio::OggOpusStream;
use crate::brain::Brain;
use crate::device::{QUASAR_DATA, played_id, rings_alarm, said_text, stream_field, volume_now};
use crate::duck::{self, Ducker};
use crate::journal::log;
use crate::maind::{Spot, mic};
use crate::platform::bluetooth::BluetoothController;
use crate::platform::player::RewindMode;
use crate::platform::{MicMute, Player as MediaPlayer, Volume};
use crate::playback;
use crate::proto::{
    AudioPlayer, CloseReason, CurrentlyPlaying, Directive, SpotterResult, TtsSpeak,
    activation_day::Day,
};
use crate::providers::http_client;
use crate::ring::{Flash, Hold, Ring, Show};
use crate::schedule::{Kind as ScheduleKind, Schedule};
use crate::ui::write_atomic;
use crate::voice::{Sounding, ring_gain_max};
use crate::yandex::YandexConfig;
use crate::yandex::auth::{AuthEndpoints, AuthManager, TokenRefused};
use crate::yandex::backend::{BackendClient, GlagolDevice};
use crate::yandex::directives::{DirectiveAction, run_sequence};
use crate::yandex::glagol::{
    CachingVerifier, DEFAULT_GLAGOL_PORT, GlagolCommand, GlagolServer, GlagolState, TokenVerifier,
    build_tls_acceptor,
};
use crate::yandex::identity::DeviceIdentity;
use crate::yandex::keymaster::KeymasterClient;
use crate::yandex::mdns::{self, ServiceAnnouncement};
use crate::yandex::smart_volume::SmartVolume;
use crate::yandex::uniproxy::{UniProxyEvent, UniProxyHandle, UniProxySettings};
use crate::yandex::uniproxy_proto::{
    ActiveTimerState, AlarmStateFull, BluetoothConnection, BluetoothState, DeviceRemindersState,
    DeviceStateFull, ReminderItem, TimersState,
};

const SYNC_INTERVAL: Duration = Duration::from_secs(30 * 60);
const SYNC_RETRY_MAX: Duration = Duration::from_secs(5 * 60);
const MDNS_RETRY: Duration = Duration::from_secs(30);
const TURN_TIMEOUT: Duration = Duration::from_secs(20);
const BLUETOOTH_STATE_WAIT: Duration = Duration::from_millis(500);
const EARCON_MAX: Duration = Duration::from_secs(2);
const RING_FOR: Duration = Duration::from_secs(10 * 60);
const SNOOZE_SECS: i64 = 5 * 60;
const INITIAL_BACKOFF: Duration = Duration::from_secs(2);
const MAX_BACKOFF: Duration = Duration::from_secs(30);

/// Aborts a spawned child task when dropped (e.g. when the parent voice turn
/// is interrupted by the play/pause button, mute button, or a new wake word).
struct AbortOnDrop(JoinHandle<()>);

impl AbortOnDrop {
    async fn wait(mut self) {
        let _ = (&mut self.0).await;
    }
}

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Keeps `sounding.answering` set for the lifetime of an active voice/text turn.
struct AnsweringGuard(Arc<Sounding>);

impl AnsweringGuard {
    fn new(sounding: Arc<Sounding>) -> Self {
        sounding.answering.store(true, Ordering::Relaxed);
        Self(sounding)
    }
}

impl Drop for AnsweringGuard {
    fn drop(&mut self) {
        self.0.answering.store(false, Ordering::Relaxed);
    }
}

/// Keeps `sounding.ringing` set for the lifetime of an active timer/alarm ring
/// so hands-free command words («стоп»/«хватит») and the action button work.
struct RingingGuard(Arc<Sounding>);

impl RingingGuard {
    fn new(sounding: Arc<Sounding>) -> Self {
        sounding.ringing.store(true, Ordering::Relaxed);
        Self(sounding)
    }
}

impl Drop for RingingGuard {
    fn drop(&mut self) {
        self.0.ringing.store(false, Ordering::Relaxed);
    }
}

#[derive(Clone)]
struct ActivePlayer {
    stream_id: String,
    title: String,
    subtitle: String,
    duration_ms: u64,
    started: Option<Instant>,
    offset_ms: i64,
    on_stopped: Option<StackCallback>,
}

impl ActivePlayer {
    fn position_ms(&self) -> i64 {
        match self.started {
            Some(s) => self
                .offset_ms
                .saturating_add(s.elapsed().as_millis() as i64),
            None => self.offset_ms,
        }
    }

    fn to_glagol_json(&self, has_next: bool) -> serde_json::Value {
        serde_json::json!({
            "id": self.stream_id,
            "title": self.title,
            "subtitle": self.subtitle,
            "duration": self.duration_ms as f64 / 1000.0,
            "progress": self.position_ms().max(0) as f64 / 1000.0,
            "hasPause": self.started.is_some(),
            "hasPlay": self.started.is_none(),
            "hasNext": has_next,
            "hasPrev": false,
            "hasProgressBar": self.duration_ms > 0,
            "showPlayer": true,
        })
    }
}

#[derive(Clone)]
struct StackCallback {
    name: String,
    payload: Option<prost_types::Struct>,
}

/// Hardware & platform dependencies wired into the native Yandex runtime.
pub struct YandexDeps {
    /// Speaks the reminders the cloud could not.
    pub brain: Arc<Brain>,
    pub volume: Arc<Volume>,
    pub player: Arc<MediaPlayer>,
    pub schedule: Arc<Schedule>,
    pub ring: Arc<Ring>,
    pub ducker: Arc<Ducker>,
    pub sounding: Arc<Sounding>,
    pub bluetooth: Arc<BluetoothController>,
    pub mute: Arc<MicMute>,
    pub follow_up: Option<mpsc::UnboundedSender<()>>,
    pub lang: String,
    pub timezone: String,
    /// Keeps which local timer or alarm each cloud ID stands for.
    pub schedule_ids: PathBuf,
}

struct SharedState {
    cfg: YandexConfig,
    identity: DeviceIdentity,
    auth: Arc<AuthManager>,
    backend: Arc<BackendClient>,
    deps: Arc<YandexDeps>,
    session: RwLock<Option<UniProxyHandle>>,
    glagol_state: watch::Sender<GlagolState>,
    glagol_updates: broadcast::Sender<GlagolState>,
    glagol_task: tokio::sync::Mutex<Option<AbortOnDrop>>,
    current_player: Mutex<Option<ActivePlayer>>,
    pending_next: Mutex<Option<StackCallback>>,
    yandex_schedule_ids: Mutex<HashMap<String, u32>>,
    ring_task: tokio::sync::Mutex<Option<AbortOnDrop>>,
    ringing_is_alarm: AtomicBool,
    alarm_max_level: AtomicU8,
    alarm_max_level_set: AtomicBool,
    alarm_sound_action: Mutex<Option<StackCallback>>,
    repeat_mode: Mutex<String>,
    shuffle: AtomicBool,
    bt_powered: AtomicBool,
    bt_ring_hold: tokio::sync::Mutex<Option<Hold>>,
    notif_ring_hold: tokio::sync::Mutex<Option<Hold>>,
    dnd: AtomicBool,
    smart_volume: SmartVolume,
    follow_up_pending: AtomicBool,
}

impl SharedState {
    fn new(
        cfg: YandexConfig,
        identity: DeviceIdentity,
        auth: Arc<AuthManager>,
        backend: Arc<BackendClient>,
        deps: YandexDeps,
        glagol_state: watch::Sender<GlagolState>,
    ) -> Self {
        let ids = load_schedule_ids(&deps.schedule_ids).unwrap_or_else(|err| {
            log(format_args!("yandex: timer and alarm IDs: {err:#}"));
            HashMap::new()
        });
        let shared = Self {
            cfg,
            identity,
            auth,
            backend,
            deps: Arc::new(deps),
            session: RwLock::new(None),
            glagol_state,
            glagol_updates: broadcast::channel(64).0,
            glagol_task: tokio::sync::Mutex::new(None),
            current_player: Mutex::new(None),
            pending_next: Mutex::new(None),
            yandex_schedule_ids: Mutex::new(ids),
            ring_task: tokio::sync::Mutex::new(None),
            ringing_is_alarm: AtomicBool::new(false),
            alarm_max_level: AtomicU8::new(7),
            alarm_max_level_set: AtomicBool::new(false),
            alarm_sound_action: Mutex::new(None),
            repeat_mode: Mutex::new("none".into()),
            shuffle: AtomicBool::new(false),
            bt_powered: AtomicBool::new(false),
            bt_ring_hold: tokio::sync::Mutex::new(None),
            notif_ring_hold: tokio::sync::Mutex::new(None),
            dnd: AtomicBool::new(false),
            smart_volume: SmartVolume::new(false),
            follow_up_pending: AtomicBool::new(false),
        };
        shared.forget_gone_schedule_ids();
        shared
    }

    fn set_alice_state(&self, alice_state: &str) {
        let playing = self.deps.sounding.playing.load(Ordering::Relaxed);
        let has_next = self.pending_next.lock().ok().is_some_and(|g| g.is_some());
        let player_state = self
            .current_player
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|p| p.to_glagol_json(has_next)))
            .unwrap_or(serde_json::Value::Null);
        let mut next = self.glagol_state.borrow().clone();
        next.alice_state = alice_state.to_owned();
        next.playing = playing;
        next.player_state = player_state;
        if let Ok((level, _)) = volume_now(Path::new(QUASAR_DATA)) {
            next.volume = f64::from(level) / 10.0;
        }
        next.time_since_last_voice_activity = 0;
        let _ = self.glagol_state.send(next.clone());
        let _ = self.glagol_updates.send(next);
    }

    fn update_volume_state(&self, level: u8) {
        self.smart_volume.note_manual_change();
        let mut next = self.glagol_state.borrow().clone();
        next.volume = f64::from(level) / 10.0;
        let _ = self.glagol_state.send(next.clone());
        let _ = self.glagol_updates.send(next);
    }

    /// Runs a call to BlueZ, which blocks, off the runtime's threads.
    async fn bluetooth<T: Send + 'static>(
        &self,
        call: impl FnOnce(&BluetoothController) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let bluetooth = self.deps.bluetooth.clone();
        tokio::task::spawn_blocking(move || call(&bluetooth)).await?
    }

    async fn device_state(&self) -> DeviceStateFull {
        let (level, muted) = volume_now(Path::new(QUASAR_DATA)).unwrap_or((5, false));
        let playing = self.deps.sounding.playing.load(Ordering::Relaxed);
        let audio_player = self.current_player.lock().ok().and_then(|g| {
            g.as_ref().map(|p| {
                let state = if playing && p.started.is_some() {
                    2 // Playing
                } else {
                    3 // Paused
                };
                AudioPlayer {
                    player_state: Some(state),
                    offset_ms: Some(p.position_ms().clamp(0, i64::from(i32::MAX)) as i32),
                    currently_playing: Some(CurrentlyPlaying {
                        stream_id: Some(p.stream_id.clone()),
                    }),
                }
            })
        });
        let ringing = self.deps.sounding.ringing.load(Ordering::Relaxed);
        let ringing_alarm = ringing && self.ringing_is_alarm.load(Ordering::Relaxed);
        let ringing_timer = ringing && !ringing_alarm;
        let alarms_state = format_alarms_ical(&self.deps.schedule);
        let max_level_set = self.alarm_max_level_set.load(Ordering::Relaxed);
        let sound_set = self
            .alarm_sound_action
            .lock()
            .ok()
            .is_some_and(|g| g.is_some());
        let alarm_state = if !alarms_state.is_empty() || ringing_alarm || max_level_set || sound_set
        {
            Some(AlarmStateFull {
                icalendar: alarms_state.clone(),
                currently_playing: ringing_alarm,
                max_sound_level: i32::from(self.alarm_max_level.load(Ordering::Relaxed)),
                max_sound_level_is_set: max_level_set,
                sound_alarm_setting_is_set: sound_set,
            })
        } else {
            None
        };
        let timers = self.active_timers_state(ringing_timer);
        let device_reminders = self.device_reminders_state();
        let bluetooth = if self.bt_powered.load(Ordering::Relaxed) {
            // A phrase waits for this.
            let devices = tokio::time::timeout(
                BLUETOOTH_STATE_WAIT,
                self.bluetooth(|bt| bt.connected_devices()),
            );
            let devices = devices.await.ok().and_then(Result::ok).unwrap_or_default();
            Some(BluetoothState {
                current_connections: devices
                    .into_iter()
                    .map(|d| BluetoothConnection { name: d.name })
                    .collect(),
            })
        } else {
            None
        };
        DeviceStateFull {
            device_id: self.identity.device_id.clone(),
            sound_level: i32::from(level),
            sound_muted: muted,
            is_tv_plugged_in: false,
            alarms_state,
            alarm_state,
            timers,
            audio_player,
            bluetooth,
            device_reminders,
        }
    }

    fn device_reminders_state(&self) -> Option<DeviceRemindersState> {
        let items: Vec<ReminderItem> = self
            .deps
            .schedule
            .list()
            .into_iter()
            .filter(|e| e.kind == ScheduleKind::Reminder)
            .map(|e| ReminderItem {
                id: format!("stationd-{}", e.id),
                text: e.text,
                epoch: e.at.to_string(),
                time_zone: self.deps.timezone.clone(),
                origin: self.identity.device_id.clone(),
            })
            .collect();
        (!items.is_empty()).then_some(DeviceRemindersState {
            list: items,
            sync_status: 1,
        })
    }

    fn active_timers_state(&self, ringing_timer: bool) -> Option<TimersState> {
        let now_s = Timestamp::now().as_second();
        let rev_map: HashMap<u32, String> = self
            .yandex_schedule_ids
            .lock()
            .ok()
            .map(|m| m.iter().map(|(k, &v)| (v, k.clone())).collect())
            .unwrap_or_default();
        let mut active: Vec<ActiveTimerState> = self
            .deps
            .schedule
            .list()
            .into_iter()
            .filter(|e| e.kind == ScheduleKind::Timer)
            .map(|e| {
                let remaining = match e.paused_left {
                    Some(left) => left.max(0) as u32,
                    None => (e.at - now_s).max(0) as u32,
                };
                let timer_id = rev_map
                    .get(&e.id)
                    .cloned()
                    .unwrap_or_else(|| format!("stationd-{}", e.id));
                ActiveTimerState {
                    timer_id,
                    start_timestamp: e.at.saturating_sub(i64::from(remaining)).max(0) as u64,
                    duration: remaining,
                    remaining,
                    currently_playing: false,
                    paused: e.paused_left.is_some(),
                }
            })
            .collect();
        if ringing_timer && active.is_empty() {
            active.push(ActiveTimerState {
                timer_id: "ringing".into(),
                start_timestamp: now_s.max(0) as u64,
                duration: 0,
                remaining: 0,
                currently_playing: true,
                paused: false,
            });
        }
        (!active.is_empty()).then_some(TimersState {
            active_timers: active,
        })
    }

    async fn stop_ring(&self) -> bool {
        let mut slot = self.ring_task.lock().await;
        match slot.take() {
            Some(task) => {
                let was_active = !task.0.is_finished();
                drop(task);
                was_active
            }
            None => false,
        }
    }

    fn set_pending_next(&self, cb: Option<StackCallback>) {
        if let Ok(mut guard) = self.pending_next.lock() {
            *guard = cb;
        }
    }

    fn take_pending_next(&self) -> Option<StackCallback> {
        self.pending_next.lock().ok().and_then(|mut g| g.take())
    }

    fn set_current_player(&self, player: Option<ActivePlayer>) {
        if let Ok(mut guard) = self.current_player.lock() {
            *guard = player;
        }
    }

    fn clear_player_if_matches(&self, stream_id: Option<&str>) -> bool {
        let Ok(mut guard) = self.current_player.lock() else {
            return false;
        };
        let matches = match (&*guard, stream_id) {
            (Some(cur), Some(id)) => cur.stream_id == id || cur.stream_id.is_empty(),
            (Some(_), None) => true,
            (None, _) => false,
        };
        if matches {
            *guard = None;
        }
        matches
    }

    fn change_schedule_ids(&self, change: impl FnOnce(&mut HashMap<String, u32>)) {
        let mut ids = self
            .yandex_schedule_ids
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let old = ids.clone();
        change(&mut ids);
        if *ids == old {
            return;
        }
        let saved = serde_json::to_vec_pretty(&*ids)
            .map_err(Into::into)
            .and_then(|text| write_atomic(&self.deps.schedule_ids, &text, false));
        if let Err(err) = saved {
            log(format_args!("yandex: save timer and alarm IDs: {err}"));
        }
    }

    fn map_schedule_id(&self, yandex_id: String, local_id: u32) {
        self.change_schedule_ids(|ids| {
            ids.retain(|_, v| *v != local_id);
            if !yandex_id.is_empty() {
                ids.insert(yandex_id, local_id);
            }
        });
    }

    /// Drops the IDs of entries that rang or were cancelled: the schedule
    /// gives their numbers to new ones.
    fn forget_gone_schedule_ids(&self) {
        let entries = self.deps.schedule.list();
        self.change_schedule_ids(|ids| ids.retain(|_, v| entries.iter().any(|e| e.id == *v)));
    }

    fn resolve_schedule_id(&self, yandex_id: &str, kind: ScheduleKind) -> Option<u32> {
        let entries = self.deps.schedule.list();
        let mut entries = entries.iter().filter(|e| e.kind == kind).map(|e| e.id);
        if yandex_id.is_empty() {
            return entries.next();
        }
        let mapped = self
            .yandex_schedule_ids
            .lock()
            .ok()
            .and_then(|ids| ids.get(yandex_id).copied());
        let id = mapped.or_else(|| yandex_id.strip_prefix("stationd-")?.parse().ok());
        let found = id.filter(|id| entries.any(|e| e == *id));
        if found.is_none() {
            log(format_args!("yandex: unknown {kind:?} id={yandex_id}"));
        }
        found
    }

    fn unmap_schedule_id(&self, local_id: u32) {
        self.change_schedule_ids(|ids| ids.retain(|_, v| *v != local_id));
    }
}

fn load_schedule_ids(path: &Path) -> Result<HashMap<String, u32>> {
    match std::fs::read(path) {
        Ok(text) => {
            serde_json::from_slice(&text).with_context(|| format!("parse {}", path.display()))
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(HashMap::new()),
        Err(err) => Err(err).with_context(|| format!("read {}", path.display())),
    }
}

/// Formats active local alarms into minimal RFC 5545 iCalendar `alarms_state`
/// expected by Alice's `TDeviceState.alarms_state`.
fn format_alarms_ical(schedule: &Schedule) -> String {
    let alarms: Vec<_> = schedule
        .list()
        .into_iter()
        .filter(|e| e.kind == ScheduleKind::Alarm)
        .collect();
    if alarms.is_empty() {
        return String::new();
    }
    let mut out = String::from(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Yandex LTD//NONSGML Quasar//EN\r\n",
    );
    for a in alarms {
        let Ok(ts) = Timestamp::from_second(a.at) else {
            continue;
        };
        let dt = ts.strftime("%Y%m%dT%H%M%SZ");
        out.push_str("BEGIN:VEVENT\r\n");
        out.push_str(&format!("DTSTART:{dt}\r\n"));
        out.push_str(&format!("DTEND:{dt}\r\n"));
        if !a.days.is_empty() {
            let days: Vec<&str> = a
                .days
                .iter()
                .filter_map(|d| match d {
                    1 => Some("MO"),
                    2 => Some("TU"),
                    3 => Some("WE"),
                    4 => Some("TH"),
                    5 => Some("FR"),
                    6 => Some("SA"),
                    7 => Some("SU"),
                    _ => None,
                })
                .collect();
            if !days.is_empty() {
                out.push_str(&format!("RRULE:FREQ=WEEKLY;BYDAY={}\r\n", days.join(",")));
            }
        }
        out.push_str("BEGIN:VALARM\r\nTRIGGER:PT0S\r\nACTION:AUDIO\r\nEND:VALARM\r\n");
        out.push_str("END:VEVENT\r\n");
    }
    out.push_str("END:VCALENDAR\r\n");
    out
}

struct BackendTokenVerifier {
    backend: Arc<BackendClient>,
    auth: Arc<AuthManager>,
}

impl TokenVerifier for BackendTokenVerifier {
    fn verify<'a>(&'a self, token: &'a str) -> Pin<Box<dyn Future<Output = bool> + Send + 'a>> {
        Box::pin(async move {
            let Some(creds) = self.auth.credentials() else {
                return false;
            };
            self.backend
                .glagol_check_token(&creds.auth_token, token)
                .await
                .map(|v| v.get("status").and_then(|s| s.as_str()) == Some("ok"))
                .unwrap_or(false)
        })
    }
}

/// A runtime that has all it needs from the speaker and the config.
pub struct Prepared {
    cfg: YandexConfig,
    identity: DeviceIdentity,
    auth: Arc<AuthManager>,
    backend: Arc<BackendClient>,
}

/// Does everything that can fail before the runtime takes the voice over, so
/// that on an error the caller still has it.
pub fn prepare(cfg: YandexConfig) -> Result<Prepared> {
    let http = http_client()?;
    let identity =
        DeviceIdentity::load(&cfg, Path::new(QUASAR_DATA)).context("load Yandex DeviceIdentity")?;
    log(format_args!(
        "yandex: identity device_id={} type={} uuid={}",
        identity.device_id, identity.device_type, identity.uuid
    ));
    let signer = Arc::new(KeymasterClient::new(&cfg.keymaster_socket));
    let auth = Arc::new(AuthManager::new(
        http.clone(),
        AuthEndpoints::new(&identity.device_name),
        &identity.device_id,
        &cfg.account_storage,
    )?);
    let backend = Arc::new(BackendClient::new(
        http,
        &cfg.backend_url,
        identity.clone(),
        signer,
    ));
    Ok(Prepared {
        cfg,
        identity,
        auth,
        backend,
    })
}

/// Starts the full native Yandex runtime (sync, UniProxy, voice turns, Glagol + mDNS).
pub fn start(
    prepared: Prepared,
    deps: YandexDeps,
    spots: mpsc::UnboundedReceiver<Spot>,
    pushes: broadcast::Receiver<Vec<Directive>>,
) {
    let Prepared {
        cfg,
        identity,
        auth,
        backend,
    } = prepared;
    let (level, _) = volume_now(Path::new(QUASAR_DATA)).unwrap_or((5, false));
    let initial_glagol = GlagolState {
        volume: f64::from(level) / 10.0,
        ..GlagolState::default()
    };
    let (glagol_state, glagol_state_rx) = watch::channel(initial_glagol);
    let (glagol_cmd_tx, glagol_cmd_rx) = mpsc::unbounded_channel();

    let shared = Arc::new(SharedState::new(
        cfg,
        identity,
        auth,
        backend,
        deps,
        glagol_state,
    ));

    tokio::spawn(sync_loop(shared.clone(), glagol_state_rx, glagol_cmd_tx));
    tokio::spawn(uniproxy_supervisor(shared.clone()));
    tokio::spawn(voice_loop(shared.clone(), spots, pushes));
    tokio::spawn(glagol_command_loop(shared, glagol_cmd_rx));
}

async fn sync_loop(
    shared: Arc<SharedState>,
    glagol_state_rx: watch::Receiver<GlagolState>,
    glagol_cmd_tx: mpsc::UnboundedSender<GlagolCommand>,
) {
    let mut backoff = INITIAL_BACKOFF;
    loop {
        let pause = match sync_once(&shared, &glagol_state_rx, &glagol_cmd_tx).await {
            Ok(()) => {
                backoff = INITIAL_BACKOFF;
                SYNC_INTERVAL
            }
            Err(err) => {
                let pause = backoff;
                backoff = (backoff * 2).min(SYNC_RETRY_MAX);
                log(format_args!(
                    "yandex sync: {err:#}, retry in {}s",
                    pause.as_secs()
                ));
                pause
            }
        };
        tokio::time::sleep(pause).await;
    }
}

async fn sync_once(
    shared: &Arc<SharedState>,
    glagol_state_rx: &watch::Receiver<GlagolState>,
    glagol_cmd_tx: &mpsc::UnboundedSender<GlagolCommand>,
) -> Result<()> {
    let creds = shared
        .auth
        .fresh_credentials()
        .await
        .context("no credentials available yet")?;
    let info = match shared.backend.get_sync_info(&creds.auth_token).await {
        Ok(info) => {
            log(format_args!(
                "yandex sync: /get_sync_info status={:?}",
                info.status
            ));
            apply_sync_settings(shared, &info);
            Ok(())
        }
        Err(err) => {
            if err.is::<TokenRefused>() {
                shared.auth.refused(&creds.auth_token).await;
            }
            Err(err)
        }
    };
    let list = shared.backend.glagol_device_list(&creds.auth_token).await?;
    log(format_args!(
        "yandex sync: /glagol/device_list devices={}",
        list.devices.len()
    ));
    if let Some(me) = find_our_device(&list.devices, &shared.identity.device_id) {
        maybe_start_glagol(shared, me, glagol_state_rx.clone(), glagol_cmd_tx.clone()).await?;
    }
    info
}

fn apply_sync_settings(shared: &SharedState, info: &crate::yandex::backend::SyncInfo) {
    if let Some(cfg) = info.device_config.as_ref() {
        // Equalizer bands (5-band fixed or adjustable)
        if let Some(bands) = cfg.pointer("/equalizer/bands").and_then(|v| v.as_array()) {
            let active = cfg
                .pointer("/equalizer/active")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            if active && !bands.is_empty() {
                let vals: Vec<f64> = bands
                    .iter()
                    .map(|b| b.get("gain").and_then(|g| g.as_f64()).unwrap_or(0.0))
                    .collect();
                let gains = fit_5_bands(&vals);
                shared.deps.player.set_equalizer(gains, 0.0);
                log(format_args!("yandex sync: equalizer applied {gains:?}"));
            } else if !active {
                shared.deps.player.set_equalizer([0.0; 5], 0.0);
            }
        }
        // Smart Volume toggle
        if let Some(sv) = cfg
            .pointer("/smartVolume/enabled")
            .or_else(|| cfg.pointer("/smart_volume/enabled"))
            .or_else(|| cfg.get("smartVolume"))
            .and_then(|v| v.as_bool())
        {
            shared.smart_volume.set_enabled(sv);
            log(format_args!("yandex sync: smart_volume={sv}"));
        }
        // Do Not Disturb toggle
        if let Some(dnd) = cfg
            .pointer("/doNotDisturb/enabled")
            .or_else(|| cfg.pointer("/dnd/enabled"))
            .or_else(|| cfg.get("doNotDisturb"))
            .and_then(|v| v.as_bool())
        {
            shared.dnd.store(dnd, Ordering::Relaxed);
            log(format_args!("yandex sync: dnd={dnd}"));
        }
        // Child-lock touch buttons toggle
        if let Some(blocked) = cfg
            .get("buttonClickProhibited")
            .or_else(|| cfg.get("buttonsBlocked"))
            .or_else(|| cfg.get("button_click_prohibited"))
            .and_then(|v| v.as_bool())
        {
            crate::platform::set_buttons_blocked(blocked);
            log(format_args!("yandex sync: buttons_blocked={blocked}"));
        }
    }
}

fn fit_5_bands(gains: &[f64]) -> [f64; 5] {
    let mut out = [0.0f64; 5];
    for (dst, &src) in out.iter_mut().zip(gains.iter()) {
        *dst = src.clamp(-12.0, 12.0);
    }
    out
}

fn find_our_device<'a>(devices: &'a [GlagolDevice], device_id: &str) -> Option<&'a GlagolDevice> {
    devices.iter().find(|d| d.id == device_id)
}

async fn maybe_start_glagol(
    shared: &Arc<SharedState>,
    device: &GlagolDevice,
    state_rx: watch::Receiver<GlagolState>,
    cmd_tx: mpsc::UnboundedSender<GlagolCommand>,
) -> Result<()> {
    let mut task = shared.glagol_task.lock().await;
    if task.as_ref().is_some_and(|t| !t.0.is_finished()) {
        return Ok(());
    }
    let Some(sec) = device.glagol.as_ref().and_then(|g| g.security.as_ref()) else {
        return Ok(());
    };
    if sec.server_certificate.is_empty() || sec.server_private_key.is_empty() {
        return Ok(());
    }
    let acceptor = build_tls_acceptor(&sec.server_certificate, &sec.server_private_key)?;
    let listener = match TcpListener::bind(format!("[::]:{DEFAULT_GLAGOL_PORT}")).await {
        Ok(l) => l,
        Err(_) => TcpListener::bind(format!("0.0.0.0:{DEFAULT_GLAGOL_PORT}"))
            .await
            .with_context(|| format!("glagol: bind :{DEFAULT_GLAGOL_PORT}"))?,
    };
    let verifier = Arc::new(CachingVerifier::new(Arc::new(BackendTokenVerifier {
        backend: shared.backend.clone(),
        auth: shared.auth.clone(),
    })));
    let server = Arc::new(GlagolServer {
        software_version: shared.identity.software_version.clone(),
        verifier,
        state: state_rx,
        commands: cmd_tx,
        updates: shared.glagol_updates.clone(),
    });
    let identity = shared.identity.clone();
    *task = Some(AbortOnDrop(tokio::spawn(async move {
        tokio::select! {
            served = server.serve(listener, acceptor) => {
                if let Err(err) = served {
                    log(format_args!("glagol: stopped: {err:#}"));
                }
            }
            () = announce(identity) => {}
        }
    })));
    Ok(())
}

/// Advertises Glagol at the speaker's address, starting over when it changes.
async fn announce(identity: DeviceIdentity) {
    loop {
        if let Some(ipv4) = detect_local_ipv4() {
            let announcement = ServiceAnnouncement {
                device_id: identity.device_id.clone(),
                platform: identity.device_type.clone(),
                port: DEFAULT_GLAGOL_PORT,
                ipv4,
            };
            match mdns::serve(announcement, detect_local_ipv4).await {
                Ok(()) => continue,
                Err(err) => log(format_args!("mdns: {err:#}")),
            }
        }
        tokio::time::sleep(MDNS_RETRY).await;
    }
}

fn detect_local_ipv4() -> Option<Ipv4Addr> {
    let sock = UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("8.8.8.8:80").ok()?;
    match sock.local_addr().ok()? {
        SocketAddr::V4(v4) => Some(*v4.ip()),
        SocketAddr::V6(_) => None,
    }
}

async fn uniproxy_supervisor(shared: Arc<SharedState>) {
    let mut backoff = INITIAL_BACKOFF;
    loop {
        let Some(creds) = shared.auth.fresh_credentials().await else {
            tokio::time::sleep(Duration::from_secs(5)).await;
            continue;
        };
        let settings = UniProxySettings {
            url: shared.cfg.uniproxy_url.clone(),
            api_key: shared.cfg.api_key.clone(),
            lang: shared.deps.lang.clone(),
            timezone: shared.deps.timezone.clone(),
            ..UniProxySettings::default()
        };
        let auth_token = creds.auth_token.clone();
        match UniProxyHandle::connect(settings, shared.identity.clone(), creds).await {
            Ok((handle, session_id, mut rx)) => {
                log(format_args!("yandex uniproxy: connected ({session_id})"));
                backoff = INITIAL_BACKOFF;
                *shared.session.write().await = Some(handle);
                loop {
                    match rx.recv().await {
                        Ok(UniProxyEvent::Push {
                            push_ids,
                            directives,
                        }) => {
                            log(format_args!(
                                "yandex push: ids={push_ids:?} directives={}",
                                directives.len()
                            ));
                            execute_directives(&shared, &directives, None).await;
                        }
                        Ok(UniProxyEvent::Disconnected { reason }) => {
                            log(format_args!("yandex uniproxy: disconnected ({reason})"));
                            break;
                        }
                        Err(broadcast::error::RecvError::Closed) => break,
                        Err(broadcast::error::RecvError::Lagged(n)) => {
                            log(format_args!("yandex uniproxy: push listener lagged {n}"));
                        }
                        Ok(_) => {}
                    }
                }
                *shared.session.write().await = None;
            }
            Err(err) => {
                log(format_args!(
                    "yandex uniproxy: connect failed ({err:#}), retry in {}s",
                    backoff.as_secs()
                ));
                if err.is::<TokenRefused>() {
                    shared.auth.refused(&auth_token).await;
                }
            }
        }
        tokio::time::sleep(backoff).await;
        backoff = (backoff * 2).min(MAX_BACKOFF);
    }
}

async fn voice_loop(
    shared: Arc<SharedState>,
    mut spots: mpsc::UnboundedReceiver<Spot>,
    mut pushes: broadcast::Receiver<Vec<Directive>>,
) {
    let mut active: Option<JoinHandle<()>> = None;
    loop {
        tokio::select! {
            spot = spots.recv() => {
                let Some(spot) = spot else { break };
                let is_follow_up = shared.follow_up_pending.swap(false, Ordering::SeqCst);
                let was_busy = active.as_ref().is_some_and(|j| !j.is_finished());
                let was_ringing = shared.stop_ring().await;
                if let Some(prev) = active.take() {
                    prev.abort();
                }
                if spot.button && !is_follow_up && (was_busy || was_ringing) {
                    log(format_args!("yandex voice: stopped by button"));
                    shared.set_alice_state("IDLE");
                    continue;
                }
                let shared = shared.clone();
                active = Some(tokio::spawn(async move {
                    handle_voice_turn(shared, spot).await;
                }));
            }
            pushed = pushes.recv() => {
                let Ok(directives) = pushed else { continue };
                if directives.iter().any(|d| d.name == crate::device::STOP_ACTION) {
                    shared.follow_up_pending.store(false, Ordering::SeqCst);
                    let stopped_ring = shared.stop_ring().await;
                    if let Some(prev) = active.take() {
                        log(format_args!("yandex voice: cancelled"));
                        prev.abort();
                    }
                    if stopped_ring {
                        log(format_args!("yandex ring: stopped"));
                    }
                    shared.set_alice_state("IDLE");
                }
                for is_alarm in directives.iter().filter_map(rings_alarm) {
                    shared.forget_gone_schedule_ids();
                    start_ring(&shared, is_alarm).await;
                }
                if directives
                    .iter()
                    .any(|d| matches!(d.name.as_str(), "audio_stop" | "player_pause"))
                {
                    let is_stop = directives.iter().any(|d| d.name == "audio_stop");
                    let stop_cb = if is_stop {
                        let _ = shared
                            .deps
                            .player
                            .carry_out(&crate::device::audio_stop_directive());
                        let prev = shared.current_player.lock().ok().and_then(|mut g| g.take());
                        shared.set_pending_next(None);
                        prev.and_then(|p| p.on_stopped)
                    } else {
                        let pause_dir = crate::device::player_pause_directives()
                            .into_iter()
                            .next()
                            .unwrap_or_else(crate::device::audio_stop_directive);
                        let _ = shared.deps.player.carry_out(&pause_dir);
                        let mut cb = None;
                        if let Ok(mut g) = shared.current_player.lock()
                            && let Some(p) = g.as_mut()
                        {
                            p.offset_ms = p.position_ms();
                            p.started = None;
                            cb = p.on_stopped.clone();
                        }
                        cb
                    };
                    shared.deps.sounding.playing.store(false, Ordering::Relaxed);
                    shared.deps.ring.flash(Flash::PlayerPause);
                    shared.set_alice_state("IDLE");
                    if let Some(cb) = stop_cb {
                        fire_callback(&shared, &cb).await;
                    }
                    log(format_args!("yandex player: stopped"));
                }
                for text in directives.iter().filter_map(|d| said_text(d.payload.as_ref())) {
                    tokio::spawn(remind(shared.clone(), text.to_owned()));
                }
                for ended_id in directives.iter().filter_map(played_id) {
                    let repeat_one = shared
                        .repeat_mode
                        .lock()
                        .ok()
                        .is_some_and(|m| m.as_str() == "one");
                    if repeat_one
                        && matches!(shared.deps.player.rewind(RewindMode::Absolute, 0), Ok(true))
                    {
                        if let Ok(mut g) = shared.current_player.lock()
                            && let Some(p) = g.as_mut()
                        {
                            p.offset_ms = 0;
                            p.started = Some(Instant::now());
                        }
                        log(format_args!("yandex player: repeating track {ended_id}"));
                        continue;
                    }
                    if shared.clear_player_if_matches(Some(ended_id)) {
                        shared.deps.sounding.playing.store(false, Ordering::Relaxed);
                        shared.set_alice_state("IDLE");
                        if let Some(cb) = shared.take_pending_next() {
                            log(format_args!(
                                "yandex stack: track {ended_id} finished, requesting {}",
                                cb.name
                            ));
                            let s = shared.clone();
                            tokio::spawn(run_server_action(s, cb.name, cb.payload));
                        }
                    }
                }
            }
        }
    }
    let _ = shared.stop_ring().await;
    if let Some(prev) = active {
        prev.abort();
    }
}

/// Says a reminder through the cloud, else in stationd's own voice, else
/// rings: it must not pass unnoticed.
async fn remind(shared: Arc<SharedState>, text: String) {
    if !shared.dnd.load(Ordering::Relaxed) {
        play_stock_cue(&shared.deps.ducker, playback::NOTIFICATION).await;
    }
    if run_text_turn(&shared, &format!("повтори: {text}")).await {
        return;
    }
    log(format_args!("yandex reminder: not said by the cloud"));
    match shared.deps.brain.voice(&text).await {
        Ok(speech) => {
            let _answering = AnsweringGuard::new(shared.deps.sounding.clone());
            let _duck = shared.deps.ducker.hold();
            let _ring = shared.deps.ring.show(Show::Speaking);
            let (audio, played) = mpsc::unbounded_channel();
            let _ = audio.send(speech.value);
            drop(audio);
            play_stream(shared.deps.ducker.clone(), played, None).await;
        }
        Err(err) => {
            log(format_args!("yandex reminder: ringing, tts failed: {err}"));
            start_ring(&shared, false).await;
        }
    }
}

async fn start_ring(shared: &Arc<SharedState>, is_alarm: bool) {
    let _ = shared.stop_ring().await;
    let ring = tokio::spawn(ring_out(shared.clone(), is_alarm));
    *shared.ring_task.lock().await = Some(AbortOnDrop(ring));
}

/// Rings a local timer or alarm until stopped by button, command word, or timeout.
/// For alarms with a configured custom media `ServerAction`, triggers the cloud
/// melody first and falls back to stock `timer.opus` if playback is not confirmed
/// within 8 s (`alarmSoundFallbackMediaNotConfirmed`).
async fn ring_out(shared: Arc<SharedState>, is_alarm: bool) {
    shared.ringing_is_alarm.store(is_alarm, Ordering::Relaxed);
    let _ringing = RingingGuard::new(shared.deps.sounding.clone());
    let _ring = shared.deps.ring.show(Show::Ringing);
    let what = if is_alarm { "an alarm" } else { "a timer" };
    log(format_args!("yandex ring: ringing {what}"));

    if is_alarm
        && let Some(cb) = shared
            .alarm_sound_action
            .lock()
            .ok()
            .and_then(|g| g.clone())
    {
        log(format_args!(
            "yandex ring: starting custom alarm melody {}",
            cb.name
        ));
        let s = shared.clone();
        tokio::spawn(run_server_action(s, cb.name, cb.payload));
        let confirm_deadline = tokio::time::Instant::now() + Duration::from_secs(8);
        while tokio::time::Instant::now() < confirm_deadline {
            if shared.deps.sounding.playing.load(Ordering::Relaxed) {
                log(format_args!("yandex ring: custom alarm melody confirmed"));
                let _ = tokio::time::timeout(RING_FOR, async {
                    while shared.deps.sounding.playing.load(Ordering::Relaxed) {
                        tokio::time::sleep(Duration::from_secs(1)).await;
                    }
                })
                .await;
                return;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        log(format_args!(
            "yandex ring: custom alarm melody not confirmed, falling back to stock sound"
        ));
    }

    let _duck = shared.deps.ducker.hold();
    let Some(sound) = playback::ring_sound() else {
        log(format_args!("yandex ring: no ring sound"));
        return;
    };
    let max_level = shared.alarm_max_level.load(Ordering::Relaxed);
    let gain = ring_gain_max(shared.deps.ducker.clone(), is_alarm, max_level);
    let play = async move {
        let mut player = match playback::Player::spawn(Some(gain)) {
            Ok(p) => p,
            Err(err) => return log(format_args!("yandex ring: player: {err}")),
        };
        loop {
            if let Err(err) = player.pcm(sound).await {
                return log(format_args!("yandex ring: pcm: {err}"));
            }
        }
    };
    if tokio::time::timeout(RING_FOR, play).await.is_err() {
        log(format_args!("yandex ring: {what} rang unanswered"));
    }
}

async fn handle_voice_turn(shared: Arc<SharedState>, mut spot: Spot) {
    let _answering = AnsweringGuard::new(shared.deps.sounding.clone());
    // `utterance()` feeds PCM into `spot.audio` only while the phrase is polled.
    let phrase_task = AbortOnDrop(tokio::spawn(async move {
        let _ = spot.phrase.await;
    }));
    if let Some(verdict) = spot.verdict
        && !verdict.await
    {
        return log(format_args!(
            "yandex voice: dropped, the wake word was not heard"
        ));
    }
    // 1. Visual + audio feedback + ducking
    let mut ring_hold = Some(shared.deps.ring.show(Show::Listening));
    let _duck = shared.deps.ducker.hold();
    shared.set_alice_state("LISTENING");

    if let Some(sound) = playback::earcon() {
        let ducker = shared.deps.ducker.clone();
        let data = sound.to_vec();
        let _ = tokio::time::timeout(EARCON_MAX, play_pcm(&ducker, data)).await;
    }

    let Some(handle) = shared.session.read().await.clone() else {
        log(format_args!("yandex voice: no active UniProxy session"));
        shared.deps.ring.flash(Flash::Error);
        if let Some(sound) = playback::stock_sound(playback::BACKEND_UNAVAILABLE)
            .or_else(|| playback::stock_sound(playback::NO_INTERNET))
        {
            let _ =
                tokio::time::timeout(Duration::from_secs(6), play_pcm(&shared.deps.ducker, sound))
                    .await;
        }
        drop(ring_hold);
        shared.set_alice_state("IDLE");
        return;
    };
    let Some(creds) = shared.auth.credentials() else {
        log(format_args!("yandex voice: no credentials"));
        drop(ring_hold);
        shared.set_alice_state("IDLE");
        return;
    };

    let mut events = handle.subscribe();
    let voice = match handle.start_voice_input(&creds.auth_token, shared.device_state().await) {
        Ok(v) => v,
        Err(err) => {
            log(format_args!("yandex voice: start_voice_input: {err:#}"));
            drop(ring_hold);
            shared.set_alice_state("IDLE");
            return;
        }
    };
    let voice_msg_id = voice.message_id.clone();
    let voice_req_id = voice.request_id.clone();

    // 2. Stream PCM -> Ogg/Opus frames while watching server SpotterValidation & EOU.
    let mut opus = match OggOpusStream::new(voice.stream_id) {
        Ok(s) => s,
        Err(err) => {
            log(format_args!("yandex voice: opus init: {err}"));
            let _ = voice.cancel();
            drop(ring_hold);
            shared.set_alice_state("IDLE");
            return;
        }
    };

    let mut directives: Vec<Directive> = Vec::new();
    let mut tts_stream_id: Option<u32> = None;
    let mut tts_tx: Option<mpsc::UnboundedSender<Vec<u8>>> = None;
    let mut tts_task: Option<AbortOnDrop> = None;
    let mut got_response = false;
    let mut should_listen = false;
    let mut rejected = false;
    let mut sent_audio_bytes = 0usize;
    let deadline = tokio::time::Instant::now() + TURN_TIMEOUT;

    loop {
        tokio::select! {
            _ = tokio::time::sleep_until(deadline) => {
                log(format_args!("yandex voice: turn timeout (sent {sent_audio_bytes}B audio)"));
                let _ = voice.cancel();
                break;
            }
            block = spot.audio.recv() => {
                match block {
                    Some(pcm) => {
                        shared.smart_volume.observe_pcm(&pcm);
                        match opus.push(&pcm, mic::SAMPLE_RATE) {
                            Ok(bytes) if !bytes.is_empty() => {
                                sent_audio_bytes += bytes.len();
                                if voice.send_audio(&bytes).is_err() {
                                    break;
                                }
                            }
                            Ok(_) => {}
                            Err(err) => {
                                log(format_args!("yandex voice: opus push: {err}"));
                                break;
                            }
                        }
                    }
                    None => {
                        if let Ok(tail) = opus.finish()
                            && !tail.is_empty()
                        {
                            sent_audio_bytes += tail.len();
                            let _ = voice.send_audio(&tail);
                        }
                        let _ = voice.close(CloseReason::Ok);
                        log(format_args!("yandex voice: local EOU, sent {sent_audio_bytes}B opus"));
                        ring_hold = Some(shared.deps.ring.show(Show::Thinking));
                        shared.set_alice_state("THINKING");
                        break;
                    }
                }
            }
            ev = events.recv() => {
                match ev {
                    Ok(UniProxyEvent::SpotterValidation { ref_message_id, validation })
                        if ref_message_id == voice_msg_id =>
                    {
                        if validation.result == SpotterResult::SpottingRejected as i32 {
                            log(format_args!("yandex voice: spotter rejected by server"));
                            let _ = voice.cancel();
                            rejected = true;
                            break;
                        }
                    }
                    Ok(UniProxyEvent::AsrResult { ref_message_id, result })
                        if ref_message_id == voice_msg_id =>
                    {
                        if let Some(text) = result.recognition.first().and_then(|r| r.normalized.as_deref()) {
                            log(format_args!("yandex asr (eou={:?}): {text}", result.end_of_utt));
                        }
                        if result.end_of_utt == Some(true) {
                            if let Ok(tail) = opus.finish()
                                && !tail.is_empty()
                            {
                                sent_audio_bytes += tail.len();
                                let _ = voice.send_audio(&tail);
                            }
                            let _ = voice.close(CloseReason::Ok);
                            log(format_args!(
                                "yandex voice: server EOU, sent {sent_audio_bytes}B opus"
                            ));
                            ring_hold = Some(shared.deps.ring.show(Show::Thinking));
                            shared.set_alice_state("THINKING");
                            break;
                        }
                    }
                    Ok(UniProxyEvent::AliceResponse { ref_message_id, response })
                        if ref_message_id == voice_msg_id =>
                    {
                        if let Some(vr) = response.voice_response.as_ref() {
                            should_listen = vr.should_listen;
                        }
                        if let Some(resp) = response.response {
                            directives = resp.directives;
                        }
                        got_response = true;
                        let _ = voice.close(CloseReason::Ok);
                        break;
                    }
                    Ok(UniProxyEvent::Disconnected { .. }) | Err(broadcast::error::RecvError::Closed) => {
                        rejected = true;
                        break;
                    }
                    _ => {}
                }
            }
        }
    }
    drop(phrase_task);

    if rejected {
        shared.deps.ring.flash(Flash::Cancel);
        if let Some(sound) = playback::stock_sound(playback::CANCEL) {
            let _ = tokio::time::timeout(EARCON_MAX, play_pcm(&shared.deps.ducker, sound)).await;
        }
        drop(ring_hold);
        shared.set_alice_state("IDLE");
        return;
    }

    // Apply ambient Smart Volume adaptation before TTS playback (unless manually set recently).
    if let Ok((cur_lvl, false)) = volume_now(Path::new(QUASAR_DATA))
        && let Some(rec) = shared.smart_volume.recommend_level(cur_lvl)
        && rec != cur_lvl
        && shared.deps.volume.set(rec).is_ok()
    {
        log(format_args!("yandex smart_volume: {cur_lvl} -> {rec}"));
    }

    // 3. Receive AliceResponse + streaming TTS audio until StreamClosed.
    while tokio::time::Instant::now() < deadline {
        let ev = match tokio::time::timeout_at(deadline, events.recv()).await {
            Ok(Ok(ev)) => ev,
            _ => break,
        };
        match ev {
            UniProxyEvent::AliceResponse {
                ref_message_id,
                response,
            } if ref_message_id == voice_msg_id => {
                if let Some(vr) = response.voice_response.as_ref() {
                    should_listen = vr.should_listen;
                    if let Some(text) = vr.output_speech.as_ref().and_then(|o| o.text.as_deref()) {
                        log(format_args!("yandex alice: {text}"));
                    }
                }
                let has_voice = response
                    .voice_response
                    .as_ref()
                    .is_some_and(|v| v.has_voice_response);
                if let Some(resp) = response.response {
                    directives = resp.directives;
                }
                got_response = true;
                if !has_voice && tts_stream_id.is_none() {
                    break;
                }
            }
            UniProxyEvent::DeferredResponse { response } if response.request_id == voice_req_id => {
                if let Some(ans) = response.answer {
                    log(format_args!("yandex alice (deferred): {}", ans.text));
                }
            }
            UniProxyEvent::TtsStart {
                ref_message_id,
                stream_id,
                speak,
            } if ref_message_id == voice_msg_id => {
                tts_stream_id = Some(stream_id as u32);
                ring_hold = Some(shared.deps.ring.show(Show::Speaking));
                shared.set_alice_state("SPEAKING");
                let (tx, rx) = mpsc::unbounded_channel();
                tts_tx = Some(tx);
                let ducker = shared.deps.ducker.clone();
                let level_override = tts_level_override(&speak);
                tts_task = Some(AbortOnDrop(tokio::spawn(play_stream(
                    ducker,
                    rx,
                    level_override,
                ))));
            }
            UniProxyEvent::TtsAudio { stream_id, data } if tts_stream_id == Some(stream_id) => {
                if let Some(tx) = tts_tx.as_ref() {
                    let _ = tx.send(data);
                }
            }
            UniProxyEvent::StreamClosed { stream_id }
                if tts_stream_id == Some(stream_id as u32) =>
            {
                drop(tts_tx.take());
                break;
            }
            UniProxyEvent::Disconnected { .. } => break,
            _ => {}
        }
    }
    drop(tts_tx.take());

    let started_audio = directives.iter().any(|d| d.name == "audio_play");
    if got_response || !directives.is_empty() {
        execute_directives(&shared, &directives, tts_task).await;
    } else if let Some(task) = tts_task {
        task.wait().await;
    }
    drop(ring_hold);
    drop(_duck);
    drop(_answering);
    shared.set_alice_state("IDLE");
    if should_listen
        && !started_audio
        && !shared.deps.mute.muted()
        && let Some(ref trigger) = shared.deps.follow_up
    {
        log(format_args!("yandex voice: should_listen follow-up"));
        shared.follow_up_pending.store(true, Ordering::SeqCst);
        let _ = trigger.send(());
    }
}

fn run_server_action(
    shared: Arc<SharedState>,
    name: String,
    payload: Option<prost_types::Struct>,
) -> Pin<Box<dyn Future<Output = ()> + Send>> {
    Box::pin(async move {
        let Some(handle) = shared.session.read().await.clone() else {
            log(format_args!(
                "yandex action {name}: no active UniProxy session"
            ));
            return;
        };
        let Some(creds) = shared.auth.credentials() else {
            return;
        };
        let mut events = handle.subscribe();
        let msg_id = match handle.send_server_action(
            &creds.auth_token,
            &name,
            payload,
            shared.device_state().await,
        ) {
            Ok(id) => id,
            Err(err) => {
                log(format_args!("yandex action {name}: send failed: {err:#}"));
                return;
            }
        };
        let mut directives = Vec::new();
        let mut tts_stream_id: Option<u32> = None;
        let mut tts_tx: Option<mpsc::UnboundedSender<Vec<u8>>> = None;
        let mut tts_task: Option<AbortOnDrop> = None;
        let deadline = tokio::time::Instant::now() + TURN_TIMEOUT;

        while tokio::time::Instant::now() < deadline {
            let ev = match tokio::time::timeout_at(deadline, events.recv()).await {
                Ok(Ok(ev)) => ev,
                _ => break,
            };
            match ev {
                UniProxyEvent::AliceResponse {
                    ref_message_id,
                    response,
                } if ref_message_id == msg_id => {
                    let has_voice = response
                        .voice_response
                        .as_ref()
                        .is_some_and(|v| v.has_voice_response);
                    if let Some(resp) = response.response {
                        directives = resp.directives;
                    }
                    if !has_voice && tts_stream_id.is_none() {
                        break;
                    }
                }
                UniProxyEvent::TtsStart {
                    ref_message_id,
                    stream_id,
                    speak,
                } if ref_message_id == msg_id => {
                    tts_stream_id = Some(stream_id as u32);
                    let (tx, rx) = mpsc::unbounded_channel();
                    tts_tx = Some(tx);
                    let ducker = shared.deps.ducker.clone();
                    let level_override = tts_level_override(&speak);
                    tts_task = Some(AbortOnDrop(tokio::spawn(play_stream(
                        ducker,
                        rx,
                        level_override,
                    ))));
                }
                UniProxyEvent::TtsAudio { stream_id, data } if tts_stream_id == Some(stream_id) => {
                    if let Some(tx) = tts_tx.as_ref() {
                        let _ = tx.send(data);
                    }
                }
                UniProxyEvent::StreamClosed { stream_id }
                    if tts_stream_id == Some(stream_id as u32) =>
                {
                    drop(tts_tx.take());
                    break;
                }
                UniProxyEvent::Disconnected { .. } => break,
                _ => {}
            }
        }
        drop(tts_tx.take());
        if !directives.is_empty() {
            execute_directives(&shared, &directives, tts_task).await;
        } else if let Some(task) = tts_task {
            task.wait().await;
        }
    })
}

/// Whether the cloud answered aloud.
async fn run_text_turn(shared: &Arc<SharedState>, text: &str) -> bool {
    let _answering = AnsweringGuard::new(shared.deps.sounding.clone());
    let Some(handle) = shared.session.read().await.clone() else {
        log(format_args!("yandex text: no active UniProxy session"));
        return false;
    };
    let Some(creds) = shared.auth.credentials() else {
        return false;
    };
    let mut events = handle.subscribe();
    let (msg_id, req_id) =
        match handle.send_text_input(&creds.auth_token, text, shared.device_state().await) {
            Ok(ids) => ids,
            Err(err) => {
                log(format_args!("yandex text: send failed: {err:#}"));
                return false;
            }
        };
    let _duck = shared.deps.ducker.hold();
    let mut ring_hold = Some(shared.deps.ring.show(Show::Thinking));
    shared.set_alice_state("THINKING");

    let mut directives = Vec::new();
    let mut spoken = false;
    let mut tts_stream_id: Option<u32> = None;
    let mut tts_tx: Option<mpsc::UnboundedSender<Vec<u8>>> = None;
    let mut tts_task: Option<AbortOnDrop> = None;
    let deadline = tokio::time::Instant::now() + TURN_TIMEOUT;

    while tokio::time::Instant::now() < deadline {
        let ev = match tokio::time::timeout_at(deadline, events.recv()).await {
            Ok(Ok(ev)) => ev,
            _ => break,
        };
        match ev {
            UniProxyEvent::AliceResponse {
                ref_message_id,
                response,
            } if ref_message_id == msg_id => {
                let has_voice = response
                    .voice_response
                    .as_ref()
                    .is_some_and(|v| v.has_voice_response);
                if let Some(resp) = response.response {
                    directives = resp.directives;
                }
                if !has_voice && tts_stream_id.is_none() {
                    break;
                }
            }
            UniProxyEvent::DeferredResponse { response } if response.request_id == req_id => {
                if let Some(ans) = response.answer {
                    log(format_args!("yandex alice: {}", ans.text));
                }
            }
            UniProxyEvent::TtsStart {
                ref_message_id,
                stream_id,
                speak,
            } if ref_message_id == msg_id => {
                tts_stream_id = Some(stream_id as u32);
                ring_hold = Some(shared.deps.ring.show(Show::Speaking));
                shared.set_alice_state("SPEAKING");
                let (tx, rx) = mpsc::unbounded_channel();
                tts_tx = Some(tx);
                let ducker = shared.deps.ducker.clone();
                let level_override = tts_level_override(&speak);
                tts_task = Some(AbortOnDrop(tokio::spawn(play_stream(
                    ducker,
                    rx,
                    level_override,
                ))));
            }
            UniProxyEvent::TtsAudio { stream_id, data } if tts_stream_id == Some(stream_id) => {
                spoken = true;
                if let Some(tx) = tts_tx.as_ref() {
                    let _ = tx.send(data);
                }
            }
            UniProxyEvent::StreamClosed { stream_id }
                if tts_stream_id == Some(stream_id as u32) =>
            {
                drop(tts_tx.take());
                break;
            }
            UniProxyEvent::Disconnected { .. } => break,
            _ => {}
        }
    }
    drop(tts_tx.take());
    execute_directives(shared, &directives, tts_task).await;
    drop(ring_hold);
    shared.set_alice_state("IDLE");
    spoken
}

/// What a Glagol command asks the cloud for.
enum Asked {
    Text(String),
    Action {
        name: String,
        payload: Option<prost_types::Struct>,
    },
}

/// Asks the cloud one thing at a time beside the command loop, so that a stop
/// or a volume change does not wait for the answer.
struct Asker {
    queue: mpsc::UnboundedSender<Asked>,
    _task: AbortOnDrop,
}

impl Asker {
    fn new(shared: Arc<SharedState>) -> Self {
        let (queue, mut asked) = mpsc::unbounded_channel();
        let task = tokio::spawn(async move {
            while let Some(asked) = asked.recv().await {
                match asked {
                    Asked::Text(text) => {
                        run_text_turn(&shared, &text).await;
                    }
                    Asked::Action { name, payload } => {
                        run_server_action(shared.clone(), name, payload).await;
                    }
                }
            }
        });
        Self {
            queue,
            _task: AbortOnDrop(task),
        }
    }

    fn text(&self, text: impl Into<String>) {
        let _ = self.queue.send(Asked::Text(text.into()));
    }

    fn action(&self, name: String, payload: Option<prost_types::Struct>) {
        let _ = self.queue.send(Asked::Action { name, payload });
    }
}

async fn glagol_command_loop(
    shared: Arc<SharedState>,
    mut cmds: mpsc::UnboundedReceiver<GlagolCommand>,
) {
    let mut asker = Asker::new(shared.clone());
    while let Some(cmd) = cmds.recv().await {
        match cmd {
            GlagolCommand::Ping => {}
            GlagolCommand::SendText(text) => {
                log(format_args!("glagol: sendText {text:?}"));
                asker.text(text);
            }
            GlagolCommand::SetVolume(vol) => {
                let level = (vol.clamp(0.0, 1.0) * 10.0).round() as u8;
                if let Err(err) = shared.deps.volume.set(level) {
                    log(format_args!("glagol: setVolume: {err:#}"));
                } else {
                    shared.update_volume_state(level);
                }
            }
            GlagolCommand::Stop => {
                asker = Asker::new(shared.clone());
                let _ = shared.stop_ring().await;
                let _ = shared
                    .deps
                    .player
                    .carry_out(&crate::device::audio_stop_directive());
                shared.set_current_player(None);
                shared.set_pending_next(None);
                shared.deps.sounding.playing.store(false, Ordering::Relaxed);
                shared.deps.ring.flash(Flash::PlayerPause);
                shared.set_alice_state("IDLE");
            }
            GlagolCommand::Play => {
                if matches!(shared.deps.player.resume(), Ok(true)) {
                    if let Ok(mut g) = shared.current_player.lock()
                        && let Some(p) = g.as_mut()
                    {
                        p.started = Some(Instant::now());
                    }
                    shared.deps.sounding.playing.store(true, Ordering::Relaxed);
                    shared.deps.ring.flash(Flash::PlayerContinue);
                    shared.set_alice_state("IDLE");
                } else {
                    asker.text("продолжи");
                }
            }
            GlagolCommand::Next => {
                if let Some(cb) = shared.take_pending_next() {
                    shared.deps.ring.flash(Flash::PlayerNext);
                    asker.action(cb.name, cb.payload);
                } else {
                    asker.text("следующий трек");
                }
            }
            GlagolCommand::Prev => {
                asker.text("предыдущий трек");
            }
            GlagolCommand::Rewind(pos_secs) => {
                let target_ms = (pos_secs.max(0.0) * 1000.0) as u64;
                if matches!(
                    shared.deps.player.rewind(RewindMode::Absolute, target_ms),
                    Ok(true)
                ) {
                    if let Ok(mut g) = shared.current_player.lock()
                        && let Some(p) = g.as_mut()
                    {
                        p.offset_ms = target_ms as i64;
                        p.started = Some(Instant::now());
                    }
                    shared.deps.sounding.playing.store(true, Ordering::Relaxed);
                    shared.deps.ring.flash(Flash::PlayerContinue);
                    shared.set_alice_state("IDLE");
                }
            }
            GlagolCommand::Repeat(mode) => {
                let phrase = match mode.to_ascii_lowercase().as_str() {
                    "one" => "повтори этот трек",
                    "all" => "включи повтор",
                    _ => "выключи повтор",
                };
                asker.text(phrase);
            }
            GlagolCommand::Shuffle(on) => {
                let phrase = if on {
                    "перемешай треки"
                } else {
                    "выключи перемешивание"
                };
                asker.text(phrase);
            }
            GlagolCommand::StopAlarm => {
                if shared.stop_ring().await {
                    log(format_args!("glagol: stopped ringing alarm/timer"));
                }
            }
            GlagolCommand::ServerAction { name, payload } => {
                let payload = payload.as_object().cloned().map(crate::device::json_struct);
                asker.action(name, payload);
            }
            GlagolCommand::UpdateState => {
                let state = shared.glagol_state.borrow().alice_state.clone();
                shared.set_alice_state(&state);
            }
        }
    }
}

async fn execute_directives(
    shared: &Arc<SharedState>,
    directives: &[Directive],
    tts_task: Option<AbortOnDrop>,
) {
    let tts_slot = Arc::new(tokio::sync::Mutex::new(tts_task));
    let shared_for_exec = shared.clone();
    run_sequence(
        directives,
        move || {
            let tts_slot = tts_slot.clone();
            Box::pin(async move {
                if let Some(task) = tts_slot.lock().await.take() {
                    task.wait().await;
                }
            })
        },
        move |action| {
            let shared = shared_for_exec.clone();
            Box::pin(async move {
                execute_one(&shared, action).await;
            })
        },
    )
    .await;
}

async fn execute_one(shared: &Arc<SharedState>, action: DirectiveAction) {
    match action {
        DirectiveAction::TtsPlaceholder => {}
        DirectiveAction::VolumeSet(level) => {
            if let Err(err) = shared.deps.volume.set(level) {
                log(format_args!("yandex directive volume set: {err:#}"));
            } else {
                shared.update_volume_state(level);
            }
        }
        DirectiveAction::VolumeDelta(delta) => match shared.deps.volume.step(delta) {
            Ok(level) => shared.update_volume_state(level),
            Err(err) => log(format_args!("yandex directive volume step: {err:#}")),
        },
        DirectiveAction::VolumeMute(muted) => {
            if let Err(err) = shared.deps.volume.mute(muted) {
                log(format_args!("yandex directive mute: {err:#}"));
            }
        }
        DirectiveAction::AudioPlay { directive } => {
            let stream_id = stream_field(&directive, "id")
                .and_then(|k| match k {
                    Kind::StringValue(s) => Some(s.clone()),
                    _ => None,
                })
                .unwrap_or_default();
            let offset_ms = stream_field(&directive, "offset_ms")
                .and_then(|k| match k {
                    Kind::NumberValue(n) => Some(*n as i64),
                    _ => None,
                })
                .unwrap_or_default();
            let (title, subtitle, duration_ms) = extract_audio_metadata(&directive);
            let started_cb = extract_audio_callback(&directive, "on_started");
            let stopped_cb = extract_audio_callback(&directive, "on_stopped");
            let next_cb = extract_audio_callback(&directive, "on_finished");
            if let Some(Err(err)) = shared.deps.player.carry_out(&directive) {
                log(format_args!("yandex directive audio_play: {err:#}"));
                if let Some(cb) = extract_audio_callback(&directive, "on_failed") {
                    fire_callback(shared, &cb).await;
                }
            } else {
                shared.set_current_player(Some(ActivePlayer {
                    stream_id,
                    title,
                    subtitle,
                    duration_ms,
                    started: Some(Instant::now()),
                    offset_ms,
                    on_stopped: stopped_cb,
                }));
                if next_cb.is_some() {
                    shared.set_pending_next(next_cb);
                }
                shared.deps.sounding.playing.store(true, Ordering::Relaxed);
                shared.deps.ring.flash(Flash::PlayerContinue);
                shared.set_alice_state("IDLE");
                if let Some(cb) = started_cb {
                    fire_callback(shared, &cb).await;
                }
            }
        }
        DirectiveAction::AudioStop => {
            let _ = shared
                .deps
                .player
                .carry_out(&crate::device::audio_stop_directive());
            let prev = shared.current_player.lock().ok().and_then(|mut g| g.take());
            shared.set_pending_next(None);
            shared.deps.sounding.playing.store(false, Ordering::Relaxed);
            shared.deps.ring.flash(Flash::PlayerPause);
            shared.set_alice_state("IDLE");
            if let Some(cb) = prev.and_then(|p| p.on_stopped) {
                fire_callback(shared, &cb).await;
            }
        }
        DirectiveAction::PlayerPause => {
            let pause_dir = crate::device::player_pause_directives()
                .into_iter()
                .next()
                .unwrap_or_else(crate::device::audio_stop_directive);
            let _ = shared.deps.player.carry_out(&pause_dir);
            let mut stop_cb = None;
            if let Ok(mut g) = shared.current_player.lock()
                && let Some(p) = g.as_mut()
            {
                p.offset_ms = p.position_ms();
                p.started = None;
                stop_cb = p.on_stopped.clone();
            }
            shared.deps.sounding.playing.store(false, Ordering::Relaxed);
            shared.deps.ring.flash(Flash::PlayerPause);
            shared.set_alice_state("IDLE");
            if let Some(cb) = stop_cb {
                fire_callback(shared, &cb).await;
            }
        }
        DirectiveAction::PlayerContinue => {
            if matches!(shared.deps.player.resume(), Ok(true)) {
                if let Ok(mut g) = shared.current_player.lock()
                    && let Some(p) = g.as_mut()
                {
                    p.started = Some(Instant::now());
                }
                shared.deps.sounding.playing.store(true, Ordering::Relaxed);
                shared.set_alice_state("IDLE");
            }
            shared.deps.ring.flash(Flash::PlayerContinue);
        }
        DirectiveAction::PlayerNext => {
            shared.deps.ring.flash(Flash::PlayerNext);
            if let Some(cb) = shared.take_pending_next() {
                let s = shared.clone();
                tokio::spawn(run_server_action(s, cb.name, cb.payload));
            }
        }
        DirectiveAction::PlayerPrevious => {
            shared.deps.ring.flash(Flash::PlayerPrev);
        }
        DirectiveAction::PlayerRewind { mode, amount_ms } => {
            if matches!(shared.deps.player.rewind(mode, amount_ms), Ok(true)) {
                if let Ok(mut g) = shared.current_player.lock()
                    && let Some(p) = g.as_mut()
                {
                    let cur = p.position_ms().max(0) as u64;
                    let target = match mode {
                        RewindMode::Forward => cur.saturating_add(amount_ms),
                        RewindMode::Backward => cur.saturating_sub(amount_ms),
                        RewindMode::Absolute => amount_ms,
                    };
                    p.offset_ms = target as i64;
                    p.started = Some(Instant::now());
                }
                shared.deps.sounding.playing.store(true, Ordering::Relaxed);
                shared.deps.ring.flash(Flash::PlayerContinue);
                shared.set_alice_state("IDLE");
            }
        }
        DirectiveAction::PlaybackSpeed(speed) => {
            shared.deps.player.set_speed(speed);
            log(format_args!("yandex player speed: {speed:.2}x"));
        }
        DirectiveAction::PlayerRepeat(mode) => {
            if let Ok(mut g) = shared.repeat_mode.lock() {
                *g = mode.clone();
            }
            log(format_args!("yandex player repeat: {mode}"));
        }
        DirectiveAction::PlayerShuffle(on) => {
            shared.shuffle.store(on, Ordering::Relaxed);
            log(format_args!("yandex player shuffle: {on}"));
        }
        DirectiveAction::PlayerLike(liked) => {
            shared.deps.ring.flash(Flash::PlayerContinue);
            log(format_args!("yandex player like: {liked}"));
        }
        DirectiveAction::PlayerDislike(disliked) => {
            shared.deps.ring.flash(Flash::PlayerNext);
            log(format_args!("yandex player dislike: {disliked}"));
        }
        DirectiveAction::EqualizerFixed(gains) => {
            let bands = fit_5_bands(&gains);
            shared.deps.player.set_equalizer(bands, 0.0);
            log(format_args!("yandex directive equalizer: {bands:?}"));
        }
        DirectiveAction::ClearQueue => {
            shared.set_pending_next(None);
        }
        DirectiveAction::StackEngineGetNext(payload) => {
            shared.set_pending_next(Some(StackCallback {
                name: "@@mm_stack_engine_get_next".into(),
                payload,
            }));
        }
        DirectiveAction::ServerAction { name, payload } => {
            if name == "reminders_on_shoot_semantic_frame" && !shared.dnd.load(Ordering::Relaxed) {
                play_stock_cue(&shared.deps.ducker, playback::NOTIFICATION).await;
            }
            log(format_args!("yandex server_action: {name}"));
            let s = shared.clone();
            tokio::spawn(run_server_action(s, name, payload));
        }
        DirectiveAction::BluetoothSet(on) => {
            let alias = shared.identity.device_name.clone();
            if let Err(err) = shared
                .bluetooth(move |bt| bt.set_powered(on, Some(&alias)))
                .await
            {
                log(format_args!("yandex directive bluetooth({on}): {err:#}"));
            } else {
                shared.bt_powered.store(on, Ordering::Relaxed);
                if on {
                    let _ = shared.bluetooth(|bt| bt.set_pairing(true, 180)).await;
                    let devices = shared.bluetooth(|bt| bt.connected_devices()).await;
                    let show = if devices.unwrap_or_default().is_empty() {
                        Show::BluetoothPairing
                    } else {
                        Show::BluetoothPlaying
                    };
                    *shared.bt_ring_hold.lock().await = Some(shared.deps.ring.show(show));
                    play_stock_cue(&shared.deps.ducker, playback::BT_ON_JINGLE).await;
                    play_stock_cue(&shared.deps.ducker, playback::BT_ON).await;
                } else {
                    let _ = shared.bluetooth(|bt| bt.set_pairing(false, 0)).await;
                    *shared.bt_ring_hold.lock().await = None;
                    play_stock_cue(&shared.deps.ducker, playback::BT_OFF_JINGLE).await;
                    play_stock_cue(&shared.deps.ducker, playback::BT_OFF).await;
                }
            }
        }
        DirectiveAction::BluetoothMedia(action) => {
            match shared.bluetooth(move |bt| bt.avrcp_active(action)).await {
                Ok(true) => {
                    let flash = match action {
                        "Pause" => Flash::PlayerPause,
                        "Next" => Flash::PlayerNext,
                        "Previous" => Flash::PlayerPrev,
                        _ => Flash::PlayerContinue,
                    };
                    shared.deps.ring.flash(flash);
                }
                Ok(false) => log(format_args!("yandex bt {action}: no connected device")),
                Err(err) => log(format_args!("yandex bt {action}: {err:#}")),
            }
        }
        DirectiveAction::TimerSet(ts) => {
            let Some(t) = ts.timer else {
                log(format_args!("yandex timer_set: empty timer"));
                return;
            };
            let secs = i64::from(if t.remaining > 0 {
                t.remaining
            } else {
                t.duration
            })
            .max(1);
            match shared
                .deps
                .schedule
                .add_timer(Timestamp::now(), secs, &t.title)
            {
                Ok(entry) => {
                    shared.map_schedule_id(t.timer_id.clone(), entry.id);
                    log(format_args!(
                        "yandex timer set: id={} local={} secs={secs} title={:?}",
                        t.timer_id, entry.id, t.title
                    ));
                }
                Err(err) => log(format_args!("yandex timer set: {err:#}")),
            }
        }
        DirectiveAction::TimerCancel(id) => {
            let _ = shared.stop_ring().await;
            if let Some(local_id) = shared.resolve_schedule_id(&id, ScheduleKind::Timer) {
                match shared.deps.schedule.cancel(local_id) {
                    Ok(_) => {
                        shared.unmap_schedule_id(local_id);
                        log(format_args!(
                            "yandex timer cancelled: id={id} local={local_id}"
                        ));
                    }
                    Err(err) => log(format_args!("yandex timer cancel: {err:#}")),
                }
            }
        }
        DirectiveAction::TimerPause(id) => {
            if let Some(local_id) = shared.resolve_schedule_id(&id, ScheduleKind::Timer) {
                if let Err(err) = shared.deps.schedule.pause(Timestamp::now(), local_id, true) {
                    log(format_args!("yandex timer pause: {err:#}"));
                } else {
                    log(format_args!(
                        "yandex timer paused: id={id} local={local_id}"
                    ));
                }
            }
        }
        DirectiveAction::TimerResume(id) => {
            if let Some(local_id) = shared.resolve_schedule_id(&id, ScheduleKind::Timer) {
                if let Err(err) = shared
                    .deps
                    .schedule
                    .pause(Timestamp::now(), local_id, false)
                {
                    log(format_args!("yandex timer resume: {err:#}"));
                } else {
                    log(format_args!(
                        "yandex timer resumed: id={id} local={local_id}"
                    ));
                }
            }
        }
        DirectiveAction::AlarmAdd(add) => {
            let Some(alarm) = add.alarm else {
                log(format_args!("yandex alarm_add: empty alarm"));
                return;
            };
            let Some(lt) = alarm.local_time else {
                log(format_args!("yandex alarm_add: missing local_time"));
                return;
            };
            let hhmm = format!("{:02}:{:02}", lt.hours % 24, lt.minutes % 60);
            let mut days: Vec<u8> = Vec::new();
            let mut date: Option<String> = None;
            for ad in &alarm.activation_days {
                match &ad.day {
                    Some(Day::Weekday(w)) if (1..=7).contains(w) => days.push(*w as u8),
                    Some(Day::Date(d)) => {
                        date = Some(format!("{:04}-{:02}-{:02}", d.year, d.month, d.day));
                    }
                    _ => {}
                }
            }
            if !days.is_empty() {
                date = None;
            }
            match shared.deps.schedule.add_alarm(
                Timestamp::now(),
                &hhmm,
                date.as_deref(),
                &days,
                &alarm.title,
            ) {
                Ok(entry) => {
                    shared.map_schedule_id(alarm.alarm_id.clone(), entry.id);
                    log(format_args!(
                        "yandex alarm set: id={} local={} at={hhmm} days={days:?} date={date:?}",
                        alarm.alarm_id, entry.id
                    ));
                }
                Err(err) => log(format_args!("yandex alarm set: {err:#}")),
            }
        }
        DirectiveAction::AlarmCancel(id) => {
            let _ = shared.stop_ring().await;
            if let Some(local_id) = shared.resolve_schedule_id(&id, ScheduleKind::Alarm) {
                match shared.deps.schedule.cancel(local_id) {
                    Ok(_) => {
                        shared.unmap_schedule_id(local_id);
                        log(format_args!(
                            "yandex alarm cancelled: id={id} local={local_id}"
                        ));
                    }
                    Err(err) => log(format_args!("yandex alarm cancel: {err:#}")),
                }
            }
        }
        DirectiveAction::AlarmStop => {
            if shared.stop_ring().await {
                log(format_args!("yandex alarm/timer stopped by directive"));
            }
        }
        DirectiveAction::AlarmSnooze => {
            let _ = shared.stop_ring().await;
            match shared
                .deps
                .schedule
                .add_timer(Timestamp::now(), SNOOZE_SECS, "Будильник")
            {
                Ok(entry) => log(format_args!(
                    "yandex alarm snoozed for {SNOOZE_SECS}s (local={})",
                    entry.id
                )),
                Err(err) => log(format_args!("yandex alarm snooze: {err:#}")),
            }
        }
        DirectiveAction::AlarmSetMaxLevel(level) => {
            let clamped = level.clamp(1, 10);
            shared.alarm_max_level.store(clamped, Ordering::Relaxed);
            shared.alarm_max_level_set.store(true, Ordering::Relaxed);
            log(format_args!("yandex alarm max_level: {clamped}"));
        }
        DirectiveAction::AlarmSetSound {
            server_action,
            max_level,
        } => {
            if let Some(level) = max_level {
                let clamped = level.clamp(1, 10);
                shared.alarm_max_level.store(clamped, Ordering::Relaxed);
                shared.alarm_max_level_set.store(true, Ordering::Relaxed);
            }
            if let Some((name, payload)) = server_action {
                log(format_args!("yandex alarm custom melody set: {name}"));
                if let Ok(mut g) = shared.alarm_sound_action.lock() {
                    *g = Some(StackCallback { name, payload });
                }
            }
        }
        DirectiveAction::AlarmResetSound => {
            if let Ok(mut g) = shared.alarm_sound_action.lock() {
                *g = None;
            }
            log(format_args!("yandex alarm melody reset to default"));
        }
        DirectiveAction::ButtonsBlocked(blocked) => {
            crate::platform::set_buttons_blocked(blocked);
            log(format_args!("yandex buttons blocked: {blocked}"));
        }
        DirectiveAction::DoNotDisturb(on) => {
            shared.dnd.store(on, Ordering::Relaxed);
            log(format_args!("yandex dnd: {on}"));
        }
        DirectiveAction::Notify { count, ring } => {
            if count == 0 {
                *shared.notif_ring_hold.lock().await = None;
                log(format_args!("yandex notify: cleared"));
            } else if ring == 1 && !shared.dnd.load(Ordering::Relaxed) {
                *shared.notif_ring_hold.lock().await =
                    Some(shared.deps.ring.show(Show::NotificationAvailable));
                play_stock_cue(&shared.deps.ducker, playback::NOTIFICATION).await;
                log(format_args!("yandex notify: {count} unread (proactive)"));
            } else {
                *shared.notif_ring_hold.lock().await =
                    Some(shared.deps.ring.show(Show::NotificationPassive));
                log(format_args!("yandex notify: {count} unread (passive/dnd)"));
            }
        }
        DirectiveAction::LedAnimation(name) => {
            log(format_args!("yandex directive led animation: {name}"));
        }
        DirectiveAction::Unknown { name, .. } => {
            log(format_args!("yandex directive unhandled: {name}"));
        }
    }
}

/// Fire-and-forget UniProxy `ServerAction` callback (e.g. `on_started`/`on_stopped`).
async fn fire_callback(shared: &Arc<SharedState>, cb: &StackCallback) {
    let Some(handle) = shared.session.read().await.clone() else {
        return;
    };
    let Some(creds) = shared.auth.credentials() else {
        return;
    };
    if let Err(err) = handle.send_server_action(
        &creds.auth_token,
        &cb.name,
        cb.payload.clone(),
        shared.device_state().await,
    ) {
        log(format_args!("yandex callback {}: {err:#}", cb.name));
    }
}

async fn play_stock_cue(ducker: &Arc<Ducker>, path: &str) {
    if let Some(sound) = playback::stock_sound(path) {
        let _ = tokio::time::timeout(Duration::from_secs(5), play_pcm(ducker, sound)).await;
    }
}

/// Extracts `(title, subtitle, duration_ms)` from an `audio_play` directive.
fn extract_audio_metadata(directive: &Directive) -> (String, String, u64) {
    let meta = directive
        .payload
        .as_ref()
        .and_then(|p| p.fields.get("metadata"))
        .and_then(|v| match v.kind.as_ref() {
            Some(Kind::StructValue(s)) => Some(s),
            _ => None,
        });
    let title = meta
        .and_then(|m| m.fields.get("title"))
        .and_then(|v| match v.kind.as_ref() {
            Some(Kind::StringValue(s)) => Some(s.clone()),
            _ => None,
        })
        .unwrap_or_default();
    let subtitle = meta
        .and_then(|m| m.fields.get("subtitle"))
        .and_then(|v| match v.kind.as_ref() {
            Some(Kind::StringValue(s)) => Some(s.clone()),
            _ => None,
        })
        .unwrap_or_default();
    let duration_ms = stream_field(directive, "duration_ms")
        .and_then(|k| match k {
            Kind::NumberValue(n) if *n > 0.0 => Some(*n as u64),
            _ => None,
        })
        .unwrap_or(0);
    (title, subtitle, duration_ms)
}

/// Extracts a callback (`on_finished` / `on_started`) from an `audio_play`
/// directive's `payload.callbacks.<key>`.
fn extract_audio_callback(directive: &Directive, key: &str) -> Option<StackCallback> {
    let callbacks = match directive
        .payload
        .as_ref()?
        .fields
        .get("callbacks")?
        .kind
        .as_ref()?
    {
        Kind::StructValue(s) => s,
        _ => return None,
    };
    let cb = match callbacks.fields.get(key)?.kind.as_ref()? {
        Kind::StructValue(s) => s,
        _ => return None,
    };
    let name = match cb.fields.get("name")?.kind.as_ref()? {
        Kind::StringValue(s) if !s.is_empty() => s.clone(),
        _ => return None,
    };
    let payload = cb
        .fields
        .get("payload")
        .and_then(|v| match v.kind.as_ref() {
            Some(Kind::StructValue(s)) => Some(s.clone()),
            _ => None,
        });
    Some(StackCallback { name, payload })
}

fn tts_level_override(speak: &TtsSpeak) -> Option<u8> {
    if let Some(lvl) = speak.sound_level
        && (1..=10).contains(&lvl)
    {
        return Some(lvl as u8);
    }
    if speak.is_whisper {
        return Some(1);
    }
    None
}

fn spawn_tts_player(ducker: &Arc<Ducker>, level_override: Option<u8>) -> Option<playback::Player> {
    let gain = if let Some(lvl) = level_override {
        let fixed = duck::gain(lvl);
        Some(Box::new(move || fixed) as playback::Gain)
    } else {
        ducker.level().map(|level| {
            let (ducker, mut last) = (ducker.clone(), duck::gain(level));
            Box::new(move || {
                last = ducker.level().map_or(last, duck::gain);
                last
            }) as playback::Gain
        })
    };
    playback::Player::spawn(gain)
        .map_err(|err| log(format_args!("yandex tts player: {err}")))
        .ok()
}

async fn play_stream(
    ducker: Arc<Ducker>,
    mut audio: mpsc::UnboundedReceiver<Vec<u8>>,
    level_override: Option<u8>,
) {
    let Some(first) = audio.recv().await else {
        return;
    };
    let Some(mut player) = spawn_tts_player(&ducker, level_override) else {
        return;
    };
    let mut next = Some(first);
    while let Some(chunk) = next {
        if let Err(err) = player.push(&chunk).await {
            log(format_args!("yandex tts push: {err}"));
            return;
        }
        next = audio.recv().await;
    }
    if let Err(err) = player.finish().await {
        log(format_args!("yandex tts finish: {err}"));
    }
}

async fn play_pcm(ducker: &Arc<Ducker>, sound: Vec<i16>) {
    let Some(mut player) = spawn_tts_player(ducker, None) else {
        return;
    };
    if player.pcm(&playback::lead_in(&sound)).await.is_ok() {
        let _ = player.finish().await;
    }
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::sync::atomic::{AtomicU8, Ordering as AtomicOrdering};

    use futures_util::{SinkExt, StreamExt};
    use tokio::net::TcpListener;
    use tokio_tungstenite::tungstenite::Message;

    use super::*;
    use crate::device::sound_set_level_directive;
    use crate::duck::Mixer;
    use crate::platform::bluetooth::BluezBus;
    use crate::proto::{
        AliceResponse, AliceResponseHeader, Directive, EventHeader, OutputSpeech, Response,
        ServerEvent, ServerMessage, SynchronizeStateResponse, TtsSpeak, VoiceResponse,
        client_event::Event as C, client_message, server_event::Event as S, server_message,
        stream_control,
    };
    use crate::wire::{ClientFrame, decode_client, encode_server};
    use crate::yandex::auth::{AccountInfo, AccountStorage, AccountType};
    use crate::yandex::keymaster::Signer;

    struct FakeMixer(Arc<AtomicU8>);
    impl Mixer for FakeMixer {
        fn get(&self) -> io::Result<u8> {
            Ok(self.0.load(AtomicOrdering::SeqCst))
        }
        fn set(&self, value: u8) -> io::Result<()> {
            self.0.store(value, AtomicOrdering::SeqCst);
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
            notifications: vec![crate::yandex::uniproxy_proto::NotificationItem {
                id: "n-1".into(),
            }],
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
}
