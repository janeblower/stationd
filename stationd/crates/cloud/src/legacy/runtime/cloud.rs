//! Keeps the speaker known to the cloud: sync, Glagol and mDNS, the UniProxy session.

use std::future::Future;
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use anyhow::{Context, Result};
use tokio::net::TcpListener;
use tokio::sync::{broadcast, mpsc, watch};

use super::AbortOnDrop;
use super::execute::execute_directives;
use super::state::SharedState;
use crate::glagol::{
    CachingVerifier, DEFAULT_GLAGOL_PORT, GlagolCommand, GlagolServer, GlagolState, TokenVerifier,
    build_tls_acceptor,
};
use crate::legacy::auth::{AuthManager, TokenRefused};
use crate::legacy::backend::{BackendClient, GlagolDevice};
use crate::legacy::identity::DeviceIdentity;
use crate::legacy::uniproxy::{UniProxyEvent, UniProxyHandle, UniProxySettings};
use crate::mdns::{self, ServiceAnnouncement};
use stationd_helpers::journal::log;

const SYNC_INTERVAL: Duration = Duration::from_secs(30 * 60);
const SYNC_RETRY_MAX: Duration = Duration::from_secs(5 * 60);
const MDNS_RETRY: Duration = Duration::from_secs(30);
const INITIAL_BACKOFF: Duration = Duration::from_secs(2);
const MAX_BACKOFF: Duration = Duration::from_secs(30);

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

pub(super) async fn sync_loop(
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

fn apply_sync_settings(shared: &SharedState, info: &crate::legacy::backend::SyncInfo) {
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
        // Do Not Disturb schedule / toggle (supports overnight HH:MM windows)
        if let Ok(mut dnd) = shared.dnd.lock()
            && dnd.apply_device_config(cfg)
        {
            log(format_args!(
                "yandex sync: dnd schedule={:?}",
                dnd.schedule()
            ));
        }
        // Alice Pro LED skin
        if let Some(pro) = cfg
            .pointer("/alicePro/enabled")
            .or_else(|| cfg.get("alicePro"))
            .or_else(|| cfg.get("alice_pro_subscription"))
            .and_then(|v| v.as_bool())
        {
            shared.alice_pro.store(pro, Ordering::Relaxed);
            log(format_args!("yandex sync: alice_pro={pro}"));
        }
        // Child-lock touch buttons toggle
        if let Some(blocked) = cfg
            .get("buttonClickProhibited")
            .or_else(|| cfg.get("buttonsBlocked"))
            .or_else(|| cfg.get("button_click_prohibited"))
            .and_then(|v| v.as_bool())
        {
            stationd_hw::legacy::platform::set_buttons_blocked(blocked);
            log(format_args!("yandex sync: buttons_blocked={blocked}"));
        }
    }
}

pub(super) fn fit_5_bands(gains: &[f64]) -> [f64; 5] {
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

pub(super) async fn uniproxy_supervisor(shared: Arc<SharedState>) {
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
