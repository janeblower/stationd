//! Unified native Yandex Station runtime (`yandex.enabled = true`).
//!
//! Takes the place of the stock programs:
//! - Loads hardware identity (`DeviceIdentity`) + OP-TEE `KeymasterClient` + `AuthManager`.
//! - Periodically syncs with `quasar.yandex.net` (`/get_sync_info`, `/glagol/device_list`)
//!   and refreshes OAuth credentials before expiry.
//! - Maintains a persistent `wss://uniproxy.alice.yandex.net/uni.ws` AAPI session
//!   with exponential-backoff reconnect and asynchronous `Push` directive execution.
//! - Drives voice turns from the local wake-word spotter or the Action button: streams live Ogg/Opus `VoiceInput`, obeys server
//!   `SpotterValidation` and `AsrResult.end_of_utt`, plays streaming `TtsSpeak`
//!   Ogg/Opus replies through `playback::Player`, and executes ordered `Directive`
//!   sequences (`tts_play_placeholder`, volume, player, timers/alarms, Bluetooth).
//! - Exposes local Glagol TLS WSS (`:1961`) + mDNS (`_yandexio._tcp.local`) once
//!   device certificates arrive from `/glagol/device_list`.

mod cloud;
mod commands;
mod execute;
mod follow;
mod native;
mod ringing;
mod sound;
mod state;
mod talk;
#[cfg(any(test, feature = "testing"))]
pub(crate) mod testing;
#[cfg(test)]
mod tests;
mod turn;
mod voice;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use anyhow::{Context, Result};
use futures_util::future::BoxFuture;
use tokio::sync::{broadcast, mpsc, watch};
use tokio::task::JoinHandle;

use crate::glagol::GlagolState;
use crate::keymaster::KeymasterClient;
use crate::legacy::YandexConfig;
use crate::legacy::auth::{AuthEndpoints, AuthManager};
use crate::legacy::backend::BackendClient;
use crate::legacy::identity::DeviceIdentity;
use cloud::{sync_loop, uniproxy_supervisor};
use commands::glagol_command_loop;
use follow::follow;
pub use native::Native;
use state::SharedState;
use stationd_core::legacy::device::{QUASAR_DATA, volume_now};
use stationd_core::legacy::schedule::Schedule;
use stationd_core::legacy::{Event, Sounding, Speaker, Spot};
use stationd_helpers::journal::log;
use stationd_helpers::legacy::http::http_client;
use stationd_hw::legacy::buttons::MicMute;
use stationd_hw::legacy::ring::Ring;
use stationd_player::legacy::bluetooth::BluetoothController;
use stationd_player::legacy::duck::Ducker;
use stationd_player::legacy::player::Player as MediaPlayer;
use stationd_player::legacy::volume::Volume;
use voice::voice_loop;

/// Aborts a spawned child task when dropped (e.g. when the parent voice turn
/// is interrupted by the play/pause button, mute button, or a new wake word).
pub(super) struct AbortOnDrop(JoinHandle<()>);

impl AbortOnDrop {
    pub(super) async fn wait(mut self) {
        let _ = (&mut self.0).await;
    }
}

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Keeps `sounding.answering` set for the lifetime of an active voice/text turn.
pub(super) struct AnsweringGuard(Arc<Sounding>);

impl AnsweringGuard {
    pub(super) fn new(sounding: Arc<Sounding>) -> Self {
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
pub(super) struct RingingGuard(Arc<Sounding>);

impl RingingGuard {
    pub(super) fn new(sounding: Arc<Sounding>) -> Self {
        sounding.ringing.store(true, Ordering::Relaxed);
        Self(sounding)
    }
}

impl Drop for RingingGuard {
    fn drop(&mut self) {
        self.0.ringing.store(false, Ordering::Relaxed);
    }
}

/// Turns a text into Ogg/Opus.
pub type Voice = Arc<dyn Fn(String) -> BoxFuture<'static, Result<Vec<u8>, String>> + Send + Sync>;

/// Hardware & platform dependencies wired into the native Yandex runtime.
pub struct YandexDeps {
    /// Voices the reminders the cloud could not, as Ogg/Opus.
    pub voice: Voice,
    pub speaker: Arc<dyn Speaker>,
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
    /// The phrases go along stationd's own chains, which also ring, speak
    /// the reminders and follow the player.
    pub pipeline: bool,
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

/// Starts the native Yandex runtime (sync, UniProxy, Glagol + mDNS), with
/// `native` a way in for the `alice` provider. `spots` come only if it takes
/// the phrases whole.
pub fn start(
    prepared: Prepared,
    deps: YandexDeps,
    native: &Native,
    spots: Option<mpsc::UnboundedReceiver<Spot>>,
    events: broadcast::Receiver<Event>,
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

    native.started(shared.clone());
    tokio::spawn(sync_loop(shared.clone(), glagol_state_rx, glagol_cmd_tx));
    tokio::spawn(uniproxy_supervisor(shared.clone()));
    match spots {
        Some(spots) => tokio::spawn(voice_loop(shared.clone(), spots, events)),
        None => tokio::spawn(follow(shared.clone(), events)),
    };
    tokio::spawn(glagol_command_loop(shared, glagol_cmd_rx));
}
