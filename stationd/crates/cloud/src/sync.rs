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
const SERVE_RETRY: Duration = Duration::from_secs(30);
const CERT_FILE: &str = "glagol-cert.json";

/// Glagol as it runs, and under which certificate.
#[derive(Default)]
struct Running {
    task: JoinSet<()>,
    certificate: Option<Certificate>,
}

impl Running {
    async fn start(&mut self, live: &Arc<Live>, certificate: Certificate) {
        // The port must be free first.
        self.task.shutdown().await;
        self.task.spawn(serve(live.clone(), certificate.clone()));
        self.certificate = Some(certificate);
    }
}

pub async fn keep(live: Arc<Live>) {
    let mut glagol = Running::default();
    let mut retry = RETRY;
    let mut first = true;
    // For the LAN nothing else of the cloud is needed.
    if let Some(certificate) = load_cert(&live.dir) {
        glagol.start(&live, certificate).await;
    }
    loop {
        let pause = match sync(&live, &mut glagol, first).await {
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
        tokio::time::sleep(pause).await;
    }
}

async fn sync(live: &Arc<Live>, glagol: &mut Running, first: bool) -> Result<()> {
    let credentials = live.auth.fresh().await;
    let credentials =
        credentials.map_err(|status| anyhow::anyhow!("no account: {}", status.key()))?;
    let settings = settings(live, &credentials, first).await;
    let certificate = live.backend.certificate(&credentials.token).await?;
    if let Some(certificate) = certificate.filter(|c| glagol.certificate.as_ref() != Some(c)) {
        save_cert(&live.dir, &certificate);
        glagol.start(live, certificate).await;
    }
    settings
}

fn load_cert(dir: &Path) -> Option<Certificate> {
    let text = std::fs::read(dir.join(CERT_FILE)).ok()?;
    serde_json::from_slice(&text).ok()
}

fn save_cert(dir: &Path, certificate: &Certificate) {
    let saved = serde_json::to_vec(certificate)
        .map_err(Into::into)
        .and_then(|text| write_atomic(&dir.join(CERT_FILE), &text, true));
    if let Err(err) = saved {
        log(format_args!("glagol: save the certificate: {err}"));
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

/// Glagol and the word of it, for ever.
async fn serve(live: Arc<Live>, certificate: Certificate) {
    loop {
        serve_once(&live, &certificate).await;
        tokio::time::sleep(SERVE_RETRY).await;
    }
}

/// Until either fails.
async fn serve_once(live: &Arc<Live>, certificate: &Certificate) {
    let tokens = live.clone();
    let server = Server {
        firmware: live.identity.firmware.clone(),
        speaker: live.speaker.clone(),
        tokens: Tokens::new(Box::new(move |client| {
            let live = tokens.clone();
            Box::pin(async move {
                let Some(ours) = live.auth.credentials() else {
                    return Verdict::Unknown;
                };
                match live.backend.admits(&ours.token, &client).await {
                    Ok(true) => Verdict::Good,
                    Ok(false) => Verdict::Bad,
                    Err(err) if err.is::<Refused>() => Verdict::Bad,
                    Err(_) => Verdict::Unknown,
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
        let tls = glagol::acceptor(certificate)?;
        Arc::new(server).serve(bind().await?, tls).await
    };
    tokio::select! {
        served = served => {
            if let Err(err) = served {
                log(format_args!("glagol: {err:#}"));
            }
        }
        () = announce(live) => {}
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

/// Nothing is sent: only the route is looked up.
fn local_ipv4() -> Option<Ipv4Addr> {
    let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("8.8.8.8:80").ok()?;
    match socket.local_addr().ok()? {
        SocketAddr::V4(v4) => Some(*v4.ip()),
        SocketAddr::V6(_) => None,
    }
}
