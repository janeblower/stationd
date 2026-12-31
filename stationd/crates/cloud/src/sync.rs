//! Keeps the speaker known to the app: its settings, and the way to it on
//! the LAN.

use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result};
use serde_json::Value;
use stationd_helpers::fs::write_atomic;
use stationd_helpers::journal::log;
use tokio::net::TcpListener;
use tokio::task::JoinSet;

use crate::auth::{Credentials, Refused};
use crate::backend::Certificate;
use crate::glagol::{self, Server, Tokens, Verdict};
use crate::live::Live;
use crate::mdns::{self, ServiceAnnouncement};

const EVERY: Duration = Duration::from_secs(30 * 60);
const RETRY: Duration = Duration::from_secs(2);
const RETRY_MAX: Duration = Duration::from_secs(5 * 60);
const MDNS_RETRY: Duration = Duration::from_secs(30);
const CERT_FILE: &str = "glagol-cert.json";

pub async fn keep(live: Arc<Live>) {
    let mut server = JoinSet::new();
    let mut retry = RETRY;
    let mut first = true;
    // Start Glagol immediately from a cached certificate even before internet
    // comes up so LAN control works offline.
    if let Some(cert) = load_cert(&live.dir) {
        server.spawn(serve(live.clone(), cert));
    }
    loop {
        let pause = match sync(&live, &mut server, first).await {
            Ok(()) => {
                first = false;
                retry = RETRY;
                EVERY
            }
            Err(err) => {
                let pause = retry;
                retry = (retry * 2).min(RETRY_MAX);
                log(format_args!(
                    "alice: sync: {err:#}, again in {}s",
                    pause.as_secs()
                ));
                pause
            }
        };
        tokio::select! {
            () = tokio::time::sleep(pause) => {}
            Some(_) = server.join_next(), if !server.is_empty() => {
                // Glagol/mDNS exited unexpectedly; restart soon instead of waiting 30 min.
                tokio::time::sleep(RETRY).await;
            }
        }
    }
}

async fn sync(live: &Arc<Live>, server: &mut JoinSet<()>, first: bool) -> Result<()> {
    let credentials = live.auth.fresh().await;
    let credentials =
        credentials.map_err(|status| anyhow::anyhow!("no account: {}", status.key()))?;
    let settings = settings(live, &credentials, first).await;
    while server.try_join_next().is_some() {}
    if server.is_empty()
        && let Some(certificate) = live.backend.certificate(&credentials.token).await?
    {
        save_cert(&live.dir, &certificate);
        server.spawn(serve(live.clone(), certificate));
    } else if let Ok(Some(certificate)) = live.backend.certificate(&credentials.token).await {
        save_cert(&live.dir, &certificate);
    }
    settings
}

fn load_cert(dir: &Path) -> Option<Certificate> {
    let bytes = std::fs::read(dir.join(CERT_FILE)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn save_cert(dir: &Path, cert: &Certificate) {
    if let Ok(bytes) = serde_json::to_vec(cert) {
        let _ = write_atomic(&dir.join(CERT_FILE), &bytes, true);
    }
}

async fn settings(live: &Live, credentials: &Credentials, first: bool) -> Result<()> {
    match live.backend.device_config(&credentials.token).await {
        Ok(config) => {
            if first && let Value::Object(known) = &config {
                let names: Vec<&str> = known.keys().map(String::as_str).collect();
                log(format_args!("alice: settings in the app: {names:?}"));
            }
            live.apply(&config);
            Ok(())
        }
        Err(err) => {
            if err.is::<Refused>() {
                live.auth.refused(credentials.token.clone()).await;
            }
            Err(err)
        }
    }
}

/// Glagol and the word of it, until either fails.
async fn serve(live: Arc<Live>, certificate: Certificate) {
    let tokens = live.clone();
    let server = Server {
        firmware: live.identity.firmware.clone(),
        speaker: live.speaker.clone(),
        tokens: Tokens::new(Box::new(move |client| {
            let live = tokens.clone();
            Box::pin(async move {
                let Some(ours) = live.auth.credentials() else {
                    return Verdict::Unavailable;
                };
                match live.backend.admits(&ours.token, &client).await {
                    Ok(true) => Verdict::Good,
                    Ok(false) => Verdict::Bad,
                    Err(err) => {
                        if err.is::<Refused>() {
                            live.auth.refused(ours.token).await;
                        }
                        Verdict::Unavailable
                    }
                }
            })
        })),
        command: {
            let live = live.clone();
            Box::new(move |command| live.command(command))
        },
        last_voice: Mutex::default(),
    };
    let served = async {
        let tls = glagol::acceptor(&certificate)?;
        Arc::new(server).serve(bind().await?, tls).await
    };
    tokio::select! {
        served = served => {
            if let Err(err) = served {
                log(format_args!("glagol: {err:#}"));
            }
        }
        () = announce(&live) => {}
    }
}

async fn bind() -> Result<TcpListener> {
    if let Ok(both) = TcpListener::bind(("::", glagol::PORT)).await {
        return Ok(both);
    }
    TcpListener::bind(("0.0.0.0", glagol::PORT))
        .await
        .with_context(|| format!("bind :{}", glagol::PORT))
}

/// Tells the LAN of Glagol, anew when the speaker's address changes.
async fn announce(live: &Live) {
    loop {
        if let Some(ipv4) = local_ipv4() {
            let service = ServiceAnnouncement {
                device_id: live.identity.device_id.clone(),
                platform: live.identity.model.clone(),
                port: glagol::PORT,
                ipv4,
            };
            match mdns::serve(service, local_ipv4).await {
                Ok(()) => continue,
                Err(err) => log(format_args!("mdns: {err:#}")),
            }
        }
        tokio::time::sleep(MDNS_RETRY).await;
    }
}

/// Nothing is sent: only the route is looked up. Falls back to RFC1918 LAN
/// targets so isolated LANs without a default internet route still advertise.
fn local_ipv4() -> Option<Ipv4Addr> {
    const TARGETS: [&str; 5] = [
        "8.8.8.8:80",
        "1.1.1.1:80",
        "192.168.0.1:80",
        "10.0.0.1:80",
        "172.16.0.1:80",
    ];
    for target in TARGETS {
        let Ok(socket) = UdpSocket::bind("0.0.0.0:0") else {
            return None;
        };
        if socket.connect(target).is_ok()
            && let Ok(SocketAddr::V4(v4)) = socket.local_addr()
            && !v4.ip().is_loopback()
            && !v4.ip().is_unspecified()
        {
            return Some(*v4.ip());
        }
    }
    None
}
