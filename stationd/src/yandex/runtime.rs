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
use std::path::Path;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use jiff::Timestamp;
use prost_types::value::Kind;
use tokio::net::TcpListener;
use tokio::sync::{RwLock, broadcast, mpsc, watch};
use tokio::task::JoinHandle;

use crate::audio::OggOpusStream;
use crate::device::{QUASAR_DATA, played_id, rings_alarm, stream_field, volume_now};
use crate::duck::{self, Ducker};
use crate::journal::log;
use crate::maind::{Spot, mic};
use crate::platform::bluetooth::BluetoothController;
use crate::platform::{MicMute, Player as MediaPlayer, Volume};
use crate::playback;
use crate::proto::{
    AudioPlayer, CloseReason, CurrentlyPlaying, Directive, SpotterResult, activation_day::Day,
};
use crate::ring::{Flash, Hold, Ring, Show};
use crate::schedule::{Kind as ScheduleKind, Schedule};
use crate::voice::{Sounding, ring_gain};
use crate::yandex::YandexConfig;
use crate::yandex::auth::{AuthEndpoints, AuthManager, Credentials};
use crate::yandex::backend::{BackendClient, GlagolDevice};
use crate::yandex::directives::{DirectiveAction, run_sequence};
use crate::yandex::glagol::{
    CachingVerifier, DEFAULT_GLAGOL_PORT, GlagolCommand, GlagolServer, GlagolState, TokenVerifier,
    build_tls_acceptor,
};
use crate::yandex::identity::DeviceIdentity;
use crate::yandex::keymaster::KeymasterClient;
use crate::yandex::mdns::{self, ServiceAnnouncement};
use crate::yandex::uniproxy::{UniProxyEvent, UniProxyHandle, UniProxySettings};
use crate::yandex::uniproxy_proto::DeviceStateFull;

const SYNC_INTERVAL: Duration = Duration::from_secs(30 * 60);
const TURN_TIMEOUT: Duration = Duration::from_secs(20);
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
    started: Instant,
    offset_ms: i64,
}

#[derive(Clone)]
struct StackCallback {
    name: String,
    payload: Option<prost_types::Struct>,
}

/// Hardware & platform dependencies wired into the native Yandex runtime.
pub struct YandexDeps {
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
    glagol_started: tokio::sync::Mutex<bool>,
    current_player: Mutex<Option<ActivePlayer>>,
    pending_next: Mutex<Option<StackCallback>>,
    yandex_schedule_ids: Mutex<HashMap<String, u32>>,
    ring_task: tokio::sync::Mutex<Option<AbortOnDrop>>,
    bt_ring_hold: tokio::sync::Mutex<Option<Hold>>,
    follow_up_pending: AtomicBool,
}

impl SharedState {
    fn set_alice_state(&self, alice_state: &str) {
        let playing = self.deps.sounding.playing.load(Ordering::Relaxed);
        let mut next = self.glagol_state.borrow().clone();
        next.alice_state = alice_state.to_owned();
        next.playing = playing;
        if let Ok((level, _)) = volume_now(Path::new(QUASAR_DATA)) {
            next.volume = f64::from(level) / 10.0;
        }
        next.time_since_last_voice_activity = 0;
        let _ = self.glagol_state.send(next.clone());
        let _ = self.glagol_updates.send(next);
    }

    fn update_volume_state(&self, level: u8) {
        let mut next = self.glagol_state.borrow().clone();
        next.volume = f64::from(level) / 10.0;
        let _ = self.glagol_state.send(next.clone());
        let _ = self.glagol_updates.send(next);
    }

    fn device_state(&self) -> DeviceStateFull {
        let (level, muted) = volume_now(Path::new(QUASAR_DATA)).unwrap_or((5, false));
        let audio_player = if self.deps.sounding.playing.load(Ordering::Relaxed) {
            self.current_player.lock().ok().and_then(|g| {
                g.as_ref().map(|p| {
                    let elapsed = p
                        .offset_ms
                        .saturating_add(p.started.elapsed().as_millis() as i64);
                    AudioPlayer {
                        player_state: Some(2), // Playing
                        offset_ms: Some(elapsed.clamp(0, i64::from(i32::MAX)) as i32),
                        currently_playing: Some(CurrentlyPlaying {
                            stream_id: Some(p.stream_id.clone()),
                        }),
                    }
                })
            })
        } else {
            None
        };
        let alarms_state = format_alarms_ical(&self.deps.schedule);
        DeviceStateFull {
            device_id: self.identity.device_id.clone(),
            sound_level: i32::from(level),
            sound_muted: muted,
            is_tv_plugged_in: false,
            alarms_state,
            audio_player,
        }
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

    fn map_schedule_id(&self, yandex_id: String, local_id: u32) {
        if !yandex_id.is_empty()
            && let Ok(mut map) = self.yandex_schedule_ids.lock()
        {
            map.insert(yandex_id, local_id);
        }
    }

    fn resolve_schedule_id(&self, yandex_id: &str, kind: ScheduleKind) -> Option<u32> {
        if let Ok(map) = self.yandex_schedule_ids.lock()
            && let Some(&id) = map.get(yandex_id)
        {
            return Some(id);
        }
        if let Some(rest) = yandex_id.strip_prefix("stationd-")
            && let Ok(id) = rest.parse::<u32>()
        {
            return Some(id);
        }
        let entries: Vec<_> = self
            .deps
            .schedule
            .list()
            .into_iter()
            .filter(|e| e.kind == kind)
            .collect();
        if entries.len() == 1 || yandex_id.is_empty() {
            entries.first().map(|e| e.id)
        } else {
            None
        }
    }

    fn unmap_schedule_id(&self, yandex_id: &str, local_id: u32) {
        if let Ok(mut map) = self.yandex_schedule_ids.lock() {
            map.remove(yandex_id);
            map.retain(|_, v| *v != local_id);
        }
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

/// Starts the full native Yandex runtime (sync, UniProxy, voice turns, Glagol + mDNS).
pub fn start(
    cfg: YandexConfig,
    http: reqwest::Client,
    deps: YandexDeps,
    spots: mpsc::UnboundedReceiver<Spot>,
    pushes: broadcast::Receiver<Vec<Directive>>,
) -> Result<()> {
    let identity = DeviceIdentity::load(&cfg.software_version, Path::new(QUASAR_DATA))
        .context("load Yandex DeviceIdentity")?;
    log(format_args!(
        "yandex: identity device_id={} type={} uuid={}",
        identity.device_id, identity.device_type, identity.uuid
    ));

    let signer = Arc::new(KeymasterClient::new(&cfg.keymaster_socket));
    let auth = Arc::new(AuthManager::new(
        http.clone(),
        AuthEndpoints::default(),
        &identity.device_id,
        &cfg.account_storage,
    ));
    let backend = Arc::new(BackendClient::new(
        http,
        &cfg.backend_url,
        identity.clone(),
        signer,
    ));

    let (level, _) = volume_now(Path::new(QUASAR_DATA)).unwrap_or((5, false));
    let initial_glagol = GlagolState {
        volume: f64::from(level) / 10.0,
        ..GlagolState::default()
    };
    let (glagol_state, glagol_state_rx) = watch::channel(initial_glagol);
    let (glagol_updates, _) = broadcast::channel(64);
    let (glagol_cmd_tx, glagol_cmd_rx) = mpsc::unbounded_channel();

    let shared = Arc::new(SharedState {
        cfg,
        identity,
        auth,
        backend,
        deps: Arc::new(deps),
        session: RwLock::new(None),
        glagol_state,
        glagol_updates,
        glagol_started: tokio::sync::Mutex::new(false),
        current_player: Mutex::new(None),
        pending_next: Mutex::new(None),
        yandex_schedule_ids: Mutex::new(HashMap::new()),
        ring_task: tokio::sync::Mutex::new(None),
        bt_ring_hold: tokio::sync::Mutex::new(None),
        follow_up_pending: AtomicBool::new(false),
    });

    tokio::spawn(sync_loop(shared.clone(), glagol_state_rx, glagol_cmd_tx));
    tokio::spawn(uniproxy_supervisor(shared.clone()));
    tokio::spawn(voice_loop(shared.clone(), spots, pushes));
    tokio::spawn(glagol_command_loop(shared, glagol_cmd_rx));
    Ok(())
}

async fn sync_loop(
    shared: Arc<SharedState>,
    glagol_state_rx: watch::Receiver<GlagolState>,
    glagol_cmd_tx: mpsc::UnboundedSender<GlagolCommand>,
) {
    let mut tick = tokio::time::interval(SYNC_INTERVAL);
    loop {
        tick.tick().await;
        let creds = match ensure_credentials(&shared.auth).await {
            Some(c) => c,
            None => {
                log(format_args!("yandex sync: no credentials available yet"));
                continue;
            }
        };
        match shared.backend.get_sync_info(&creds.auth_token).await {
            Ok(info) => {
                log(format_args!(
                    "yandex sync: /get_sync_info status={:?}",
                    info.status
                ));
                apply_equalizer_from_sync(&shared.deps.player, &info);
            }
            Err(err) => log(format_args!("yandex sync: /get_sync_info: {err:#}")),
        }
        match shared.backend.glagol_device_list(&creds.auth_token).await {
            Ok(list) => {
                log(format_args!(
                    "yandex sync: /glagol/device_list devices={}",
                    list.devices.len()
                ));
                if let Some(me) = find_our_device(&list.devices, &shared.identity.device_id) {
                    maybe_start_glagol(&shared, me, glagol_state_rx.clone(), glagol_cmd_tx.clone())
                        .await;
                }
            }
            Err(err) => log(format_args!("yandex sync: /glagol/device_list: {err:#}")),
        }
    }
}

async fn ensure_credentials(auth: &AuthManager) -> Option<Credentials> {
    if let Some(creds) = auth.credentials() {
        return Some(creds);
    }
    if let Err(err) = auth.refresh_active().await {
        log(format_args!("yandex auth: refresh failed: {err:#}"));
    }
    auth.credentials()
}

fn apply_equalizer_from_sync(player: &MediaPlayer, info: &crate::yandex::backend::SyncInfo) {
    let Some(bands) = info
        .device_config
        .as_ref()
        .and_then(|c| c.pointer("/equalizer/bands"))
        .and_then(|v| v.as_array())
    else {
        return;
    };
    if bands.len() != 5 {
        return;
    }
    let mut gains = [0.0f64; 5];
    for (i, b) in bands.iter().enumerate() {
        gains[i] = b.get("gain").and_then(|g| g.as_f64()).unwrap_or(0.0);
    }
    player.set_equalizer(gains, 0.0);
    log(format_args!("yandex sync: equalizer applied {gains:?}"));
}

fn find_our_device<'a>(devices: &'a [GlagolDevice], device_id: &str) -> Option<&'a GlagolDevice> {
    devices.iter().find(|d| d.id == device_id)
}

async fn maybe_start_glagol(
    shared: &Arc<SharedState>,
    device: &GlagolDevice,
    state_rx: watch::Receiver<GlagolState>,
    cmd_tx: mpsc::UnboundedSender<GlagolCommand>,
) {
    let mut started = shared.glagol_started.lock().await;
    if *started {
        return;
    }
    let Some(sec) = device.glagol.as_ref().and_then(|g| g.security.as_ref()) else {
        return;
    };
    if sec.server_certificate.is_empty() || sec.server_private_key.is_empty() {
        return;
    }
    let acceptor = match build_tls_acceptor(&sec.server_certificate, &sec.server_private_key) {
        Ok(a) => a,
        Err(err) => {
            log(format_args!("glagol: tls cert error: {err:#}"));
            return;
        }
    };
    let listener = match TcpListener::bind(format!("[::]:{DEFAULT_GLAGOL_PORT}")).await {
        Ok(l) => l,
        Err(_) => match TcpListener::bind(format!("0.0.0.0:{DEFAULT_GLAGOL_PORT}")).await {
            Ok(l) => l,
            Err(err) => {
                log(format_args!("glagol: bind :{DEFAULT_GLAGOL_PORT}: {err}"));
                return;
            }
        },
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
    tokio::spawn(async move {
        if let Err(err) = server.serve(listener, acceptor).await {
            log(format_args!("glagol: stopped: {err:#}"));
        }
    });

    if let Some(ipv4) = detect_local_ipv4() {
        let announcement = ServiceAnnouncement {
            device_id: shared.identity.device_id.clone(),
            platform: shared.identity.device_type.clone(),
            port: DEFAULT_GLAGOL_PORT,
            ipv4,
        };
        let (_tx, rx) = watch::channel(false);
        tokio::spawn(async move {
            let _keep_tx = _tx;
            if let Err(err) = mdns::serve(announcement, rx).await {
                log(format_args!("mdns: stopped: {err:#}"));
            }
        });
    }
    *started = true;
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
        let Some(creds) = ensure_credentials(&shared.auth).await else {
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
        match UniProxyHandle::connect(settings, shared.identity.clone(), creds).await {
            Ok((handle, session_id)) => {
                log(format_args!("yandex uniproxy: connected ({session_id})"));
                backoff = INITIAL_BACKOFF;
                let mut rx = handle.subscribe();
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
                    let _ = shared.stop_ring().await;
                    let s = shared.clone();
                    *shared.ring_task.lock().await =
                        Some(AbortOnDrop(tokio::spawn(ring_out(s, is_alarm))));
                }
                if directives
                    .iter()
                    .any(|d| matches!(d.name.as_str(), "audio_stop" | "player_pause"))
                {
                    let is_stop = directives.iter().any(|d| d.name == "audio_stop");
                    let _ = shared
                        .deps
                        .player
                        .carry_out(&crate::device::audio_stop_directive());
                    shared.set_current_player(None);
                    if is_stop {
                        shared.set_pending_next(None);
                    }
                    shared.deps.sounding.playing.store(false, Ordering::Relaxed);
                    shared.deps.ring.flash(Flash::PlayerPause);
                    shared.set_alice_state("IDLE");
                    log(format_args!("yandex player: stopped"));
                }
                for ended_id in directives.iter().filter_map(played_id) {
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

/// Rings a local timer or alarm until stopped by button, command word, or timeout.
async fn ring_out(shared: Arc<SharedState>, is_alarm: bool) {
    let _ringing = RingingGuard::new(shared.deps.sounding.clone());
    let _duck = shared.deps.ducker.hold();
    let _ring = shared.deps.ring.show(Show::Ringing);
    let what = if is_alarm { "an alarm" } else { "a timer" };
    log(format_args!("yandex ring: ringing {what}"));
    let Some(sound) = playback::ring_sound() else {
        log(format_args!("yandex ring: no ring sound"));
        return;
    };
    let gain = ring_gain(shared.deps.ducker.clone(), is_alarm);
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
        shared.deps.ring.flash(Flash::Cancel);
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
    let voice = match handle.start_voice_input(&creds.auth_token, shared.device_state()) {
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

    // 2. Drive `spot.phrase` so `utterance()` actually feeds PCM into `spot.audio`!
    let phrase_task = AbortOnDrop(tokio::spawn(async move {
        let _ = spot.phrase.await;
    }));

    // Stream PCM -> Ogg/Opus frames while watching server SpotterValidation & EOU.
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
        drop(ring_hold);
        shared.set_alice_state("IDLE");
        return;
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
                ..
            } if ref_message_id == voice_msg_id => {
                tts_stream_id = Some(stream_id as u32);
                ring_hold = Some(shared.deps.ring.show(Show::Speaking));
                shared.set_alice_state("SPEAKING");
                let (tx, rx) = mpsc::unbounded_channel();
                tts_tx = Some(tx);
                let ducker = shared.deps.ducker.clone();
                tts_task = Some(AbortOnDrop(tokio::spawn(play_stream(ducker, rx))));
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
            shared.device_state(),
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
                    ..
                } if ref_message_id == msg_id => {
                    tts_stream_id = Some(stream_id as u32);
                    let (tx, rx) = mpsc::unbounded_channel();
                    tts_tx = Some(tx);
                    let ducker = shared.deps.ducker.clone();
                    tts_task = Some(AbortOnDrop(tokio::spawn(play_stream(ducker, rx))));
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

async fn run_text_turn(shared: &Arc<SharedState>, text: &str) {
    let _answering = AnsweringGuard::new(shared.deps.sounding.clone());
    let Some(handle) = shared.session.read().await.clone() else {
        log(format_args!("yandex text: no active UniProxy session"));
        return;
    };
    let Some(creds) = shared.auth.credentials() else {
        return;
    };
    let mut events = handle.subscribe();
    let (msg_id, req_id) =
        match handle.send_text_input(&creds.auth_token, text, shared.device_state()) {
            Ok(ids) => ids,
            Err(err) => {
                log(format_args!("yandex text: send failed: {err:#}"));
                return;
            }
        };
    let _duck = shared.deps.ducker.hold();
    let mut ring_hold = Some(shared.deps.ring.show(Show::Thinking));
    shared.set_alice_state("THINKING");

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
            UniProxyEvent::DeferredResponse { response } if response.request_id == req_id => {
                if let Some(ans) = response.answer {
                    log(format_args!("yandex alice: {}", ans.text));
                }
            }
            UniProxyEvent::TtsStart {
                ref_message_id,
                stream_id,
                ..
            } if ref_message_id == msg_id => {
                tts_stream_id = Some(stream_id as u32);
                ring_hold = Some(shared.deps.ring.show(Show::Speaking));
                shared.set_alice_state("SPEAKING");
                let (tx, rx) = mpsc::unbounded_channel();
                tts_tx = Some(tx);
                let ducker = shared.deps.ducker.clone();
                tts_task = Some(AbortOnDrop(tokio::spawn(play_stream(ducker, rx))));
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
    execute_directives(shared, &directives, tts_task).await;
    drop(ring_hold);
    shared.set_alice_state("IDLE");
}

async fn glagol_command_loop(
    shared: Arc<SharedState>,
    mut cmds: mpsc::UnboundedReceiver<GlagolCommand>,
) {
    while let Some(cmd) = cmds.recv().await {
        match cmd {
            GlagolCommand::Ping => {}
            GlagolCommand::SendText(text) => {
                log(format_args!("glagol: sendText {text:?}"));
                run_text_turn(&shared, &text).await;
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
                run_text_turn(&shared, "продолжи").await;
            }
            GlagolCommand::Next => {
                run_text_turn(&shared, "следующий трек").await;
            }
            GlagolCommand::Prev => {
                run_text_turn(&shared, "предыдущий трек").await;
            }
            GlagolCommand::PlayMusic { id, kind } => {
                let phrase = format!("включи {kind} {id}");
                run_text_turn(&shared, &phrase).await;
            }
            other => {
                log(format_args!("glagol: unhandled command {other:?}"));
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
            let next_cb = extract_audio_callback(&directive, "on_finished");
            if let Some(Err(err)) = shared.deps.player.carry_out(&directive) {
                log(format_args!("yandex directive audio_play: {err:#}"));
            } else {
                shared.set_current_player(Some(ActivePlayer {
                    stream_id,
                    started: Instant::now(),
                    offset_ms,
                }));
                if next_cb.is_some() {
                    shared.set_pending_next(next_cb);
                }
                shared.deps.sounding.playing.store(true, Ordering::Relaxed);
                shared.deps.ring.flash(Flash::PlayerContinue);
                shared.set_alice_state("IDLE");
            }
        }
        DirectiveAction::AudioStop => {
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
        DirectiveAction::PlayerPause => {
            let _ = shared
                .deps
                .player
                .carry_out(&crate::device::audio_stop_directive());
            shared.set_current_player(None);
            shared.deps.sounding.playing.store(false, Ordering::Relaxed);
            shared.deps.ring.flash(Flash::PlayerPause);
            shared.set_alice_state("IDLE");
        }
        DirectiveAction::PlayerContinue => {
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
        DirectiveAction::ClearQueue => {
            shared.set_pending_next(None);
        }
        DirectiveAction::StackEngineGetNext(payload) => {
            shared.set_pending_next(Some(StackCallback {
                name: "@@mm_stack_engine_get_next".into(),
                payload,
            }));
        }
        DirectiveAction::BluetoothSet(on) => {
            let alias = shared.cfg.device_name.as_str();
            if let Err(err) = shared.deps.bluetooth.set_powered(on, Some(alias)) {
                log(format_args!("yandex directive bluetooth({on}): {err:#}"));
            } else if on {
                *shared.bt_ring_hold.lock().await =
                    Some(shared.deps.ring.show(Show::BluetoothPlaying));
            } else {
                *shared.bt_ring_hold.lock().await = None;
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
                        shared.unmap_schedule_id(&id, local_id);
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
                        shared.unmap_schedule_id(&id, local_id);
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
        DirectiveAction::DoNotDisturb(_) | DirectiveAction::LedAnimation(_) => {
            log(format_args!("yandex directive: {action:?}"));
        }
        DirectiveAction::Unknown { name, .. } => {
            log(format_args!("yandex directive unhandled: {name}"));
        }
    }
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

fn spawn_tts_player(ducker: &Arc<Ducker>) -> Option<playback::Player> {
    let gain = ducker.level().map(|level| {
        let (ducker, mut last) = (ducker.clone(), duck::gain(level));
        Box::new(move || {
            last = ducker.level().map_or(last, duck::gain);
            last
        }) as playback::Gain
    });
    playback::Player::spawn(gain)
        .map_err(|err| log(format_args!("yandex tts player: {err}")))
        .ok()
}

async fn play_stream(ducker: Arc<Ducker>, mut audio: mpsc::UnboundedReceiver<Vec<u8>>) {
    let Some(first) = audio.recv().await else {
        return;
    };
    let Some(mut player) = spawn_tts_player(&ducker) else {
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
    let Some(mut player) = spawn_tts_player(ducker) else {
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
            };
        });

        let dir = std::env::temp_dir().join(format!("stationd-rt-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("last_vendor_volume"), "6").unwrap();
        std::fs::write(dir.join("is_speaker_muted"), "0").unwrap();
        let acct_path = dir.join("account_storage.dat");
        let mut storage = AccountStorage::default();
        storage.upsert(
            AccountInfo {
                id: 42,
                x_token: "x-rt".into(),
                auth_token: "tok-rt".into(),
                refresh_token: "r-rt".into(),
                x_token_expires_at: u64::MAX,
                account_type: AccountType::Owner as i32,
            },
            true,
        );
        storage.save_atomic(&acct_path).unwrap();

        let mixer_val = Arc::new(AtomicU8::new(100));
        let volume = Arc::new(Volume::new(Box::new(FakeMixer(mixer_val.clone())), &dir));
        let tz = jiff::tz::TimeZone::get("UTC").unwrap();
        let schedule = Arc::new(Schedule::load(None, tz).unwrap().ringing_here(true));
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
            dir.join("bt.dat"),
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
            localization: "ru".into(),
            uuid: "0123456789abcdef0123456789abcdef".into(),
            chip_id: None,
        };
        let http = reqwest::Client::new();
        let auth = Arc::new(AuthManager::new(
            http.clone(),
            AuthEndpoints::default(),
            &identity.device_id,
            &acct_path,
        ));
        let backend = Arc::new(BackendClient::new(
            http,
            "http://127.0.0.1:1",
            identity.clone(),
            Arc::new(FakeSigner),
        ));
        let (glagol_state, glagol_rx) = watch::channel(GlagolState::default());
        let (glagol_updates, _) = broadcast::channel(16);

        let settings = UniProxySettings {
            url: format!("ws://{addr}/uni.ws"),
            ..UniProxySettings::default()
        };
        let (handle, _) =
            UniProxyHandle::connect(settings, identity.clone(), auth.credentials().unwrap())
                .await
                .unwrap();

        let (follow_tx, mut follow_rx) = mpsc::unbounded_channel();
        let mute = Arc::new(MicMute::default());
        let shared = Arc::new(SharedState {
            cfg: YandexConfig::default(),
            identity,
            auth,
            backend,
            deps: Arc::new(YandexDeps {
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
            }),
            session: RwLock::new(Some(handle)),
            glagol_state,
            glagol_updates,
            glagol_started: tokio::sync::Mutex::new(true),
            current_player: Mutex::new(None),
            pending_next: Mutex::new(None),
            yandex_schedule_ids: Mutex::new(HashMap::new()),
            ring_task: tokio::sync::Mutex::new(None),
            bt_ring_hold: tokio::sync::Mutex::new(None),
            follow_up_pending: AtomicBool::new(false),
        });

        run_text_turn(&shared, "громкость 8").await;
        assert_eq!(
            std::fs::read_to_string(dir.join("last_vendor_volume")).unwrap(),
            "16"
        );
        assert!((glagol_rx.borrow().volume - 0.8).abs() < 1e-6);

        // Verify timer_set -> schedule -> pause/resume -> cancel and alarm_add -> alarms_state iCal
        let timer_dir = crate::device::timer_set_directive("yt-1", 1000, 30, "чай");
        execute_directives(&shared, &[timer_dir], None).await;
        assert_eq!(shared.deps.schedule.list().len(), 1);
        execute_directives(
            &shared,
            &[crate::device::timer_pause_directive("yt-1")],
            None,
        )
        .await;
        assert!(shared.deps.schedule.list()[0].paused_left.is_some());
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

        let alarm_tz = jiff::tz::TimeZone::get("UTC").unwrap();
        let alarm_dir = crate::device::alarm_add_directive(
            "ya-1",
            jiff::civil::time(7, 30, 0, 0),
            &crate::device::AlarmDays::Weekdays(vec![1, 3, 5]),
            &alarm_tz,
            "Подъём",
        );
        execute_directives(&shared, &[alarm_dir], None).await;
        let state = shared.device_state();
        assert!(state.alarms_state.contains("BEGIN:VCALENDAR"));
        assert!(state.alarms_state.contains("BYDAY=MO,WE,FR"));
        execute_directives(
            &shared,
            &[crate::device::alarm_cancel_directive("ya-1")],
            None,
        )
        .await;
        assert!(shared.device_state().alarms_state.is_empty());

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
        assert!(follow_rx.try_recv().is_err());

        server.await.unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }
}
