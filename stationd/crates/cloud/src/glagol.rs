//! Glagol, the WebSocket on the LAN through which the app «Дом с Алисой»
//! and Home Assistant see and command the speaker.
//!
//! A client's frame has a `conversationToken`, an `id` and a `payload` with
//! the command. The answer, and every change, tells the state.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use futures_util::future::BoxFuture;
use futures_util::{SinkExt, StreamExt};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use serde::Deserialize;
use serde_json::{Value, json};
use stationd_core::Speaker;
use stationd_helpers::journal::log;
use stationd_helpers::lock;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::server::TlsStream;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;

use crate::backend::Certificate;
use crate::proto::new_id;
use crate::remote::{self, Remote};

pub const PORT: u16 = 1961;
const GOOD_FOR: Duration = Duration::from_secs(300);
/// If the cloud check fails transiently, keep an already-verified LAN token
/// alive for a grace window so Home Assistant / app control survives brief outages.
const OFFLINE_GRACE: Duration = Duration::from_secs(3600);
const BAD_FOR: Duration = Duration::from_secs(10);
const MAX_TOKENS: usize = 64;
const MAX_CLIENTS: usize = 16;
/// For TLS and WebSocket together, then again for the first good token.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// A client that does not read must not keep its slot.
const SEND_TIMEOUT: Duration = Duration::from_secs(10);
/// A client silent between two pings has left without closing.
const PING_EVERY: Duration = Duration::from_secs(30);
const ACCEPT_RETRY: Duration = Duration::from_secs(1);
const MAX_MESSAGE: usize = 64 * 1024;

type Client = WebSocketStream<TlsStream<TcpStream>>;
/// Outcome of checking a client token against the cloud.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Good,
    Bad,
    /// Network / transient failure: keep a previously-admitted token working.
    Unavailable,
}

/// Asks the cloud whether a client's token is good.
type Check = Box<dyn Fn(String) -> BoxFuture<'static, Verdict> + Send + Sync>;

#[derive(Clone, Copy)]
struct CachedToken {
    good: bool,
    until: Instant,
    last_good: Option<Instant>,
}

/// The answers of the cloud about tokens, kept for a while.
pub struct Tokens {
    check: Check,
    /// Whether each was good, until when that holds, and when it was last
    /// confirmed good by the cloud.
    known: Mutex<HashMap<String, CachedToken>>,
}

impl Tokens {
    pub fn new(check: Check) -> Self {
        Self {
            check,
            known: Mutex::default(),
        }
    }

    async fn good(&self, token: &str) -> bool {
        if token.is_empty() {
            return false;
        }
        let known = lock(&self.known).get(token).copied();
        if let Some(entry) = known
            && Instant::now() < entry.until
        {
            return entry.good;
        }
        let prev_good = known.and_then(|entry| entry.last_good);
        let verdict = (self.check)(token.to_owned()).await;
        let now = Instant::now();
        let entry = match verdict {
            Verdict::Good => CachedToken {
                good: true,
                until: now + GOOD_FOR,
                last_good: Some(now),
            },
            Verdict::Bad => CachedToken {
                good: false,
                until: now + BAD_FOR,
                last_good: None,
            },
            Verdict::Unavailable => {
                let good =
                    prev_good.is_some_and(|at| now.saturating_duration_since(at) < OFFLINE_GRACE);
                CachedToken {
                    good,
                    until: now + BAD_FOR,
                    last_good: prev_good,
                }
            }
        };
        let mut known = lock(&self.known);
        known.retain(|_, entry| now < entry.until);
        if known.len() >= MAX_TOKENS {
            let soonest = known.iter().min_by_key(|(_, entry)| entry.until);
            if let Some(token) = soonest.map(|(token, _)| token.clone()) {
                known.remove(&token);
            }
        }
        known.insert(token.to_owned(), entry);
        entry.good
    }
}

#[derive(Deserialize)]
struct Frame {
    #[serde(default, rename = "conversationToken")]
    token: String,
    #[serde(default)]
    id: String,
    #[serde(default)]
    payload: Value,
}

pub fn acceptor(certificate: &Certificate) -> Result<TlsAcceptor> {
    let certs: Vec<CertificateDer<'static>> =
        CertificateDer::pem_slice_iter(certificate.cert.as_bytes())
            .collect::<Result<_, _>>()
            .context("parse the certificate")?;
    let key = PrivateKeyDer::from_pem_slice(certificate.key.as_bytes()).context("parse its key")?;
    let config = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .context("set up TLS")?;
    Ok(TlsAcceptor::from(Arc::new(config)))
}

pub struct Server {
    pub firmware: String,
    pub speaker: Arc<dyn Speaker>,
    pub tokens: Tokens,
    pub command: Box<dyn Fn(Remote) + Send + Sync>,
    pub last_voice: Mutex<Option<Instant>>,
}

impl Server {
    /// Takes clients until dropped.
    pub async fn serve(self: Arc<Self>, listener: TcpListener, tls: TlsAcceptor) -> Result<()> {
        log(format_args!("glagol: on {}", listener.local_addr()?));
        let slots = Arc::new(Semaphore::new(MAX_CLIENTS));
        // They go with the server when Alice is switched off.
        let mut clients = JoinSet::new();
        loop {
            let (tcp, peer) = match listener.accept().await {
                Ok(accepted) => accepted,
                Err(err) => {
                    log(format_args!("glagol: accept: {err}"));
                    tokio::time::sleep(ACCEPT_RETRY).await;
                    continue;
                }
            };
            let Ok(slot) = slots.clone().try_acquire_owned() else {
                log(format_args!("glagol {peer}: too many clients"));
                continue;
            };
            let (server, tls) = (self.clone(), tls.clone());
            while clients.try_join_next().is_some() {}
            clients.spawn(async move {
                let _slot = slot;
                if let Err(err) = server.client(tls, tcp).await {
                    log(format_args!("glagol {peer}: {err:#}"));
                }
            });
        }
    }

    async fn client(&self, tls: TlsAcceptor, tcp: TcpStream) -> Result<()> {
        let mut ws = tokio::time::timeout(HANDSHAKE_TIMEOUT, handshake(tls, tcp))
            .await
            .context("handshake: timeout")??;
        let mut changed = self.speaker.changed();
        let mut admitted = false;
        let deadline = tokio::time::Instant::now() + HANDSHAKE_TIMEOUT;
        let mut ping = tokio::time::interval(PING_EVERY);
        ping.tick().await;
        let mut heard = true;
        loop {
            tokio::select! {
                message = ws.next() => {
                    heard = true;
                    let answer = match message.transpose()? {
                        None | Some(Message::Close(_)) => return Ok(()),
                        Some(Message::Text(text)) => {
                            let Ok(frame) = serde_json::from_str::<Frame>(&text) else {
                                continue;
                            };
                            let good = self.tokens.good(&frame.token).await;
                            admitted |= good;
                            self.answer(&frame, good)
                        }
                        Some(Message::Ping(payload)) => Message::Pong(payload),
                        Some(_) => continue,
                    };
                    send(&mut ws, answer).await?;
                }
                Ok(()) = changed.changed(), if admitted => {
                    send(&mut ws, text(self.told("SUCCESS"))).await?;
                }
                () = tokio::time::sleep_until(deadline), if !admitted => {
                    bail!("no good token in time");
                }
                _ = ping.tick() => {
                    if !std::mem::take(&mut heard) {
                        bail!("no pong");
                    }
                    send(&mut ws, Message::Ping(Vec::new().into())).await?;
                }
            }
        }
    }

    /// Carries the command out, if the token is good.
    fn answer(&self, frame: &Frame, good: bool) -> Message {
        let mut answer = match remote::parse(&frame.payload) {
            _ if !good => {
                json!({"id": new_id(), "sentTime": now_ms(), "status": "UNAUTHORIZED"})
            }
            Some(command) => {
                (self.command)(command);
                self.told("SUCCESS")
            }
            None => {
                log(format_args!(
                    "glagol: unsupported command {}",
                    frame.payload["command"]
                ));
                self.told("UNSUPPORTED")
            }
        };
        if !frame.id.is_empty() {
            answer["requestId"] = frame.id.as_str().into();
        }
        text(answer)
    }

    fn told(&self, status: &str) -> Value {
        let state = self.speaker.state();
        let mut last = lock(&self.last_voice);
        if matches!(
            state.phase,
            stationd_core::Phase::Listening
                | stationd_core::Phase::Thinking
                | stationd_core::Phase::Speaking
        ) {
            *last = Some(Instant::now());
        }
        let since = last.map_or(0, |at| at.elapsed().as_secs());
        drop(last);
        json!({
            "id": new_id(),
            "sentTime": now_ms(),
            "status": status,
            "softwareVersion": self.firmware,
            "state": remote::state(&state, since),
        })
    }
}

async fn handshake(tls: TlsAcceptor, tcp: TcpStream) -> Result<Client> {
    let tls = tls.accept(tcp).await.context("tls")?;
    let config = WebSocketConfig::default()
        .max_message_size(Some(MAX_MESSAGE))
        .max_frame_size(Some(MAX_MESSAGE));
    tokio_tungstenite::accept_async_with_config(tls, Some(config))
        .await
        .context("ws")
}

async fn send(ws: &mut Client, message: Message) -> Result<()> {
    tokio::time::timeout(SEND_TIMEOUT, ws.send(message))
        .await
        .context("send: timeout")??;
    Ok(())
}

fn text(value: Value) -> Message {
    Message::Text(value.to_string().into())
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use stationd_core::testing::Recorder;
    use stationd_core::{By, Now, Phase};
    use tokio::sync::mpsc;
    use tokio_tungstenite::{Connector, MaybeTlsStream};

    use super::*;

    type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

    struct Fixture {
        addr: std::net::SocketAddr,
        tls: Arc<rustls::ClientConfig>,
        speaker: Arc<Recorder>,
        commands: mpsc::UnboundedReceiver<Remote>,
        task: tokio::task::JoinHandle<Result<()>>,
    }

    impl Fixture {
        async fn new() -> Self {
            let _ = rustls::crypto::ring::default_provider().install_default();
            let made = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
            let certificate = Certificate {
                cert: made.cert.pem(),
                key: made.signing_key.serialize_pem(),
            };
            let speaker = Recorder::new();
            speaker.set(|state| {
                state.volume = 6;
                state.now = Some(Now {
                    id: "a".into(),
                    title: "Track A".into(),
                    subtitle: String::new(),
                    by: By::Skill,
                    playing: true,
                    position_ms: 1500,
                    duration_ms: Some(9000),
                    seekable: true,
                });
            });
            let (told, commands) = mpsc::unbounded_channel();
            let server = Arc::new(Server {
                firmware: "0.369".into(),
                speaker: speaker.clone(),
                tokens: Tokens::new(Box::new(|token| {
                    Box::pin(async move {
                        if token == "good" {
                            Verdict::Good
                        } else {
                            Verdict::Bad
                        }
                    })
                })),
                command: Box::new(move |command| told.send(command).unwrap()),
                last_voice: Mutex::default(),
            });
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let mut roots = rustls::RootCertStore::empty();
            roots.add(made.cert.der().clone()).unwrap();
            let tls = rustls::ClientConfig::builder()
                .with_root_certificates(roots)
                .with_no_client_auth();
            Self {
                addr,
                tls: Arc::new(tls),
                speaker,
                commands,
                task: tokio::spawn(server.serve(listener, acceptor(&certificate).unwrap())),
            }
        }

        async fn client(&self) -> Ws {
            let url = format!("wss://localhost:{}/", self.addr.port());
            let tcp = TcpStream::connect(self.addr).await.unwrap();
            let tls = Some(Connector::Rustls(self.tls.clone()));
            tokio_tungstenite::client_async_tls_with_config(url, tcp, None, tls)
                .await
                .unwrap()
                .0
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    async fn closed(mut tcp: TcpStream) -> bool {
        use tokio::io::AsyncReadExt;
        !matches!(tcp.read(&mut [0u8; 1]).await, Ok(n) if n > 0)
    }

    async fn told(ws: &mut Ws) -> Value {
        match ws.next().await.unwrap().unwrap() {
            Message::Text(text) => serde_json::from_str(&text).unwrap(),
            other => panic!("{other:?}"),
        }
    }

    async fn ask(ws: &mut Ws, token: &str, payload: Value) -> Value {
        let frame = json!({"conversationToken": token, "id": "r", "payload": payload});
        ws.send(text(frame)).await.unwrap();
        told(ws).await
    }

    #[tokio::test]
    async fn clients_over_the_cap_are_turned_away() {
        let f = Fixture::new().await;
        let connect = || TcpStream::connect(f.addr);
        let mut held = Vec::new();
        for _ in 0..MAX_CLIENTS {
            held.push(connect().await.unwrap());
        }
        let extra = closed(connect().await.unwrap());
        let by = Duration::from_secs(5);
        assert!(tokio::time::timeout(by, extra).await.unwrap());
    }

    #[tokio::test]
    async fn a_client_without_a_handshake_is_dropped() {
        let f = Fixture::new().await;
        let tcp = TcpStream::connect(f.addr).await.unwrap();
        tokio::time::pause();
        let started = tokio::time::Instant::now();
        assert!(closed(tcp).await);
        assert!(started.elapsed() < HANDSHAKE_TIMEOUT * 2);
    }

    #[tokio::test]
    async fn a_client_without_a_token_is_dropped() {
        let f = Fixture::new().await;
        let mut ws = f.client().await;
        tokio::time::pause();
        let started = tokio::time::Instant::now();
        while let Some(Ok(_)) = ws.next().await {}
        assert!(started.elapsed() < HANDSHAKE_TIMEOUT * 2);
    }

    #[tokio::test]
    async fn clients_go_with_the_server() {
        let f = Fixture::new().await;
        let mut ws = f.client().await;
        ask(&mut ws, "good", json!({"command": "ping"})).await;
        f.task.abort();
        let left = tokio::time::timeout(Duration::from_secs(5), ws.next()).await;
        assert!(!matches!(left.unwrap(), Some(Ok(_))));
    }

    #[tokio::test]
    async fn an_oversized_message_ends_the_connection() {
        let f = Fixture::new().await;
        let mut ws = f.client().await;
        let _ = ws
            .send(Message::Text("x".repeat(MAX_MESSAGE + 1).into()))
            .await;
        let answer = tokio::time::timeout(Duration::from_secs(5), ws.next()).await;
        assert!(!matches!(answer.unwrap(), Some(Ok(Message::Text(_)))));
    }

    #[tokio::test]
    async fn bad_tokens_are_remembered_within_a_bound() {
        let asked = Arc::new(AtomicUsize::new(0));
        let counted = asked.clone();
        let tokens = Tokens::new(Box::new(move |token| {
            counted.fetch_add(1, Ordering::Relaxed);
            Box::pin(async move {
                if token == "good" {
                    Verdict::Good
                } else {
                    Verdict::Bad
                }
            })
        }));
        assert!(tokens.good("good").await);
        for _ in 0..3 {
            assert!(!tokens.good("bad").await);
        }
        assert_eq!(asked.load(Ordering::Relaxed), 2);
        for i in 0..MAX_TOKENS * 2 {
            tokens.good(&format!("bad-{i}")).await;
        }
        let known = lock(&tokens.known);
        assert_eq!(known.len(), MAX_TOKENS);
        assert!(known.contains_key("good"), "bad ones go first");
    }

    #[tokio::test]
    async fn previously_good_token_survives_transient_cloud_outage() {
        let calls = Arc::new(AtomicUsize::new(0));
        let c = calls.clone();
        let tokens = Tokens::new(Box::new(move |_| {
            let n = c.fetch_add(1, Ordering::Relaxed);
            Box::pin(async move {
                match n {
                    0 => Verdict::Good,
                    _ => Verdict::Unavailable,
                }
            })
        }));
        assert!(tokens.good("lan").await);
        // Expire the 5-min cache entry to trigger a re-check while cloud is down.
        lock(&tokens.known).get_mut("lan").unwrap().until = Instant::now() - Duration::from_secs(1);
        assert!(tokens.good("lan").await, "stays admitted during outage");
        assert!(
            !tokens.good("stranger").await,
            "unknown token is still rejected"
        );
    }

    #[tokio::test]
    async fn only_a_good_token_commands_and_every_change_is_told() {
        let mut f = Fixture::new().await;
        let mut ws = f.client().await;
        let stop = json!({"command": "stop"});
        let refused = ask(&mut ws, "bad", stop).await;
        assert_eq!(refused["status"], "UNAUTHORIZED");
        assert!(refused["state"].is_null());

        let seen = ask(&mut ws, "good", json!({"command": "ping"})).await;
        assert_eq!(
            (&seen["status"], &seen["requestId"]),
            (&json!("SUCCESS"), &json!("r"))
        );
        assert_eq!(seen["state"]["volume"], 0.6);
        assert_eq!(seen["state"]["playerState"]["title"], "Track A");
        assert_eq!(seen["state"]["playerState"]["progress"], 1.5);

        ask(
            &mut ws,
            "good",
            json!({"command": "setVolume", "volume": 0.8}),
        )
        .await;
        assert_eq!(f.commands.recv().await, Some(Remote::Look));
        assert_eq!(f.commands.recv().await, Some(Remote::Volume(8)));
        let unknown = ask(&mut ws, "good", json!({"command": "setAlarm"})).await;
        assert_eq!(unknown["status"], "UNSUPPORTED");
        assert!(f.commands.try_recv().is_err());

        f.speaker.set(|state| {
            state.phase = Phase::Listening;
            state.now = None;
        });
        let changed = told(&mut ws).await;
        assert_eq!(changed["state"]["aliceState"], "LISTENING");
        assert_eq!(changed["state"]["playerState"], Value::Null);
    }
}
