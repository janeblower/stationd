//! Local Glagol WebSocket TLS server (`[::]:1961`) compatible with the
//! «Дом с Алисой» app and LAN integrations (e.g. Home Assistant YandexStation).
//!
//! Protocol summary:
//! - TLS server using the device certificate & private key from `devices.json`
//!   (`glagol.security.server_certificate` / `server_private_key`).
//! - Incoming JSON frames carry `conversationToken`, `id`, and `payload`
//!   (`command`: `ping`, `sendText`, `play`, `stop`, `next`,
//!   `prev`, `rewind`, `setVolume`, `update_state`); others are refused.
//! - Token is validated via [`TokenVerifier`] (with in-memory caching).
//! - Broadcasts updated [`GlagolState`] snapshots to all connected clients.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use futures_util::stream::SplitSink;
use futures_util::{SinkExt, StreamExt};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::net::TcpListener;
use tokio::sync::{Semaphore, broadcast, mpsc, watch};
use tokio_rustls::TlsAcceptor;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;

use stationd_helpers::journal::log;

pub const DEFAULT_GLAGOL_PORT: u16 = 1961;
const TOKEN_CACHE_TTL: Duration = Duration::from_secs(300);
const BAD_TOKEN_TTL: Duration = Duration::from_secs(10);
const TOKEN_CACHE_MAX: usize = 64;
const MAX_CLIENTS: usize = 16;
/// For TLS and WebSocket together, then again for the first valid token.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const SEND_TIMEOUT: Duration = Duration::from_secs(10);
/// A client silent between two pings has left without closing.
const PING_EVERY: Duration = Duration::from_secs(30);
const ACCEPT_RETRY: Duration = Duration::from_secs(1);
const MAX_MESSAGE_BYTES: usize = 64 * 1024;

/// Abstract Glagol `conversationToken` verifier (backed by `BackendClient::glagol_check_token`
/// in production, or a mock in tests).
pub trait TokenVerifier: Send + Sync {
    fn verify<'a>(&'a self, token: &'a str) -> Pin<Box<dyn Future<Output = bool> + Send + 'a>>;
}

/// Caching wrapper around any [`TokenVerifier`].
pub struct CachingVerifier {
    inner: Arc<dyn TokenVerifier>,
    /// Whether each token was valid, and until when that holds.
    cache: Mutex<HashMap<String, (bool, Instant)>>,
}

impl CachingVerifier {
    pub fn new(inner: Arc<dyn TokenVerifier>) -> Self {
        Self {
            inner,
            cache: Mutex::default(),
        }
    }

    pub async fn is_valid(&self, token: &str) -> bool {
        if token.is_empty() {
            return false;
        }
        {
            let guard = self.cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(&(ok, exp)) = guard.get(token)
                && Instant::now() < exp
            {
                return ok;
            }
        }
        let ok = self.inner.verify(token).await;
        let ttl = if ok { TOKEN_CACHE_TTL } else { BAD_TOKEN_TTL };
        let now = Instant::now();
        let mut guard = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        guard.retain(|_, (_, exp)| now < *exp);
        if guard.len() >= TOKEN_CACHE_MAX
            && let Some(oldest) = guard
                .iter()
                .min_by_key(|(_, (_, exp))| *exp)
                .map(|(t, _)| t.clone())
        {
            guard.remove(&oldest);
        }
        guard.insert(token.to_owned(), (ok, now + ttl));
        ok
    }
}

/// Live speaker state reported in Glagol responses and push broadcasts.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GlagolState {
    pub alice_state: String,
    pub playing: bool,
    pub volume: f64,
    pub player_state: Value,
    pub time_since_last_voice_activity: u64,
}

impl Default for GlagolState {
    fn default() -> Self {
        Self {
            alice_state: "IDLE".into(),
            playing: false,
            volume: 0.5,
            player_state: Value::Null,
            time_since_last_voice_activity: 0,
        }
    }
}

/// Parsed command received over Glagol `:1961`.
#[derive(Debug, Clone, PartialEq)]
pub enum GlagolCommand {
    Ping,
    SendText(String),
    Play,
    Stop,
    Next,
    Prev,
    Rewind(f64),
    Repeat(String),
    Shuffle(bool),
    StopAlarm,
    SetVolume(f64),
    ServerAction { name: String, payload: Value },
    UpdateState,
}

#[derive(Debug, Deserialize)]
struct IncomingFrame {
    #[serde(default, rename = "conversationToken")]
    conversation_token: String,
    #[serde(default)]
    id: String,
    #[serde(default)]
    payload: Value,
}

/// Builds a `tokio_rustls::TlsAcceptor` from PEM cert chain and PEM private key.
pub fn build_tls_acceptor(cert_pem: &str, key_pem: &str) -> Result<TlsAcceptor> {
    let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_slice_iter(cert_pem.as_bytes())
        .collect::<std::result::Result<Vec<_>, _>>()
        .context("parse Glagol PEM certificate")?;
    if certs.is_empty() {
        bail!("no certificate found in Glagol PEM");
    }
    let key = PrivateKeyDer::from_pem_slice(key_pem.as_bytes())
        .context("parse Glagol PEM private key")?;
    let cfg = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .context("build Glagol TLS ServerConfig")?;
    Ok(TlsAcceptor::from(Arc::new(cfg)))
}

type Client =
    tokio_tungstenite::WebSocketStream<tokio_rustls::server::TlsStream<tokio::net::TcpStream>>;

async fn handshake(acceptor: TlsAcceptor, tcp: tokio::net::TcpStream) -> Result<Client> {
    let tls = acceptor.accept(tcp).await.context("tls")?;
    let config = WebSocketConfig::default()
        .max_message_size(Some(MAX_MESSAGE_BYTES))
        .max_frame_size(Some(MAX_MESSAGE_BYTES));
    tokio_tungstenite::accept_async_with_config(tls, Some(config))
        .await
        .context("ws")
}

/// A client that does not read must not keep its slot.
async fn send(tx: &mut SplitSink<Client, Message>, message: Message) -> Result<()> {
    tokio::time::timeout(SEND_TIMEOUT, tx.send(message))
        .await
        .context("send timeout")??;
    Ok(())
}

/// Shared Glagol server context.
pub struct GlagolServer {
    pub software_version: String,
    pub verifier: Arc<CachingVerifier>,
    pub state: watch::Receiver<GlagolState>,
    pub commands: mpsc::UnboundedSender<GlagolCommand>,
    pub updates: broadcast::Sender<GlagolState>,
}

impl GlagolServer {
    /// Accepts TLS WebSocket connections on `listener` until cancelled.
    pub async fn serve(
        self: Arc<Self>,
        listener: TcpListener,
        acceptor: TlsAcceptor,
    ) -> Result<()> {
        let local = listener.local_addr()?;
        log(format_args!("glagol: listening on wss://{local}"));
        let slots = Arc::new(Semaphore::new(MAX_CLIENTS));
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
            let acceptor = acceptor.clone();
            let ctx = self.clone();
            tokio::spawn(async move {
                let _slot = slot;
                let ws = match tokio::time::timeout(HANDSHAKE_TIMEOUT, handshake(acceptor, tcp))
                    .await
                    .context("handshake timeout")
                    .flatten()
                {
                    Ok(ws) => ws,
                    Err(err) => return log(format_args!("glagol {peer}: {err:#}")),
                };
                if let Err(err) = ctx.handle_client(ws).await {
                    log(format_args!("glagol {peer}: {err:#}"));
                }
            });
        }
    }

    async fn handle_client(&self, ws: Client) -> Result<()> {
        let (mut tx, mut rx) = ws.split();
        let mut updates = self.updates.subscribe();
        let mut authorized = false;
        let deadline = tokio::time::Instant::now() + HANDSHAKE_TIMEOUT;
        let mut ping = tokio::time::interval(PING_EVERY);
        ping.tick().await;
        let mut heard = true;

        loop {
            tokio::select! {
                msg = rx.next() => {
                    let Some(msg) = msg else { return Ok(()) };
                    heard = true;
                    match msg? {
                        Message::Text(text) => {
                            let Ok(frame) = serde_json::from_str::<IncomingFrame>(&text) else {
                                continue;
                            };
                            if !self.verifier.is_valid(&frame.conversation_token).await {
                                let reply = serde_json::json!({
                                    "id": uuid::Uuid::new_v4().to_string(),
                                    "requestId": frame.id,
                                    "status": "UNAUTHORIZED",
                                    "sentTime": now_ms(),
                                });
                                send(&mut tx, Message::Text(reply.to_string().into())).await?;
                                continue;
                            }
                            authorized = true;
                            let status = match parse_command(&frame.payload) {
                                Some(GlagolCommand::Ping) => "SUCCESS",
                                Some(cmd) => {
                                    let _ = self.commands.send(cmd);
                                    "SUCCESS"
                                }
                                None => {
                                    let command = &frame.payload["command"];
                                    log(format_args!("glagol: unsupported command {command}"));
                                    "UNSUPPORTED"
                                }
                            };
                            let state = self.state.borrow().clone();
                            let reply = self.state_envelope(Some(&frame.id), status, &state);
                            send(&mut tx, Message::Text(reply.to_string().into())).await?;
                        }
                        Message::Ping(p) => {
                            send(&mut tx, Message::Pong(p)).await?;
                        }
                        Message::Close(_) => return Ok(()),
                        _ => {}
                    }
                }
                Ok(state) = updates.recv(), if authorized => {
                    let push = self.state_envelope(None, "SUCCESS", &state);
                    send(&mut tx, Message::Text(push.to_string().into())).await?;
                }
                () = tokio::time::sleep_until(deadline), if !authorized => {
                    bail!("no valid token in time");
                }
                _ = ping.tick() => {
                    if !std::mem::take(&mut heard) {
                        bail!("no pong");
                    }
                    send(&mut tx, Message::Ping(Vec::new().into())).await?;
                }
            }
        }
    }

    fn state_envelope(&self, request_id: Option<&str>, status: &str, state: &GlagolState) -> Value {
        let mut map = serde_json::Map::new();
        map.insert("id".into(), Value::String(uuid::Uuid::new_v4().to_string()));
        if let Some(req) = request_id
            && !req.is_empty()
        {
            map.insert("requestId".into(), Value::String(req.to_owned()));
        }
        map.insert("sentTime".into(), Value::from(now_ms()));
        map.insert("status".into(), Value::String(status.to_owned()));
        map.insert(
            "softwareVersion".into(),
            Value::String(self.software_version.clone()),
        );
        map.insert(
            "state".into(),
            serde_json::to_value(state).unwrap_or(Value::Null),
        );
        Value::Object(map)
    }
}

/// `None` for a command nothing here carries out.
pub fn parse_command(payload: &Value) -> Option<GlagolCommand> {
    let cmd = payload
        .get("command")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let cmd = match cmd {
        "ping" => GlagolCommand::Ping,
        "sendText" => GlagolCommand::SendText(
            payload
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
        ),
        "play" => GlagolCommand::Play,
        "stop" | "pause" => GlagolCommand::Stop,
        "next" => GlagolCommand::Next,
        "prev" => GlagolCommand::Prev,
        "rewind" => GlagolCommand::Rewind(
            payload
                .get("position")
                .and_then(Value::as_f64)
                .unwrap_or(0.0),
        ),
        "repeat" => GlagolCommand::Repeat(
            payload
                .get("mode")
                .and_then(Value::as_str)
                .unwrap_or("None")
                .to_owned(),
        ),
        "shuffle" => GlagolCommand::Shuffle(
            payload
                .get("mode")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        ),
        "stopAlarm" => GlagolCommand::StopAlarm,
        "setVolume" => GlagolCommand::SetVolume(
            payload
                .get("volume")
                .and_then(Value::as_f64)
                .unwrap_or(0.5)
                .clamp(0.0, 1.0),
        ),
        "serverAction" => GlagolCommand::ServerAction {
            name: payload
                .get("serverActionEventPayload")
                .and_then(|v| v.get("name"))
                .and_then(Value::as_str)
                .or_else(|| payload.get("name").and_then(Value::as_str))
                .unwrap_or_default()
                .to_owned(),
            payload: payload
                .get("serverActionEventPayload")
                .and_then(|v| v.get("payload"))
                .cloned()
                .unwrap_or(Value::Null),
        },
        "update_state" | "updateState" => GlagolCommand::UpdateState,
        _ => return None,
    };
    Some(cmd).filter(|c| !matches!(c, GlagolCommand::ServerAction { name, .. } if name.is_empty()))
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio_tungstenite::Connector;

    struct StaticToken(&'static str);

    impl TokenVerifier for StaticToken {
        fn verify<'a>(&'a self, token: &'a str) -> Pin<Box<dyn Future<Output = bool> + Send + 'a>> {
            let ok = token == self.0;
            Box::pin(async move { ok })
        }
    }

    struct Fixture {
        addr: std::net::SocketAddr,
        tls: Arc<rustls::ClientConfig>,
        state: watch::Sender<GlagolState>,
        updates: broadcast::Sender<GlagolState>,
        commands: mpsc::UnboundedReceiver<GlagolCommand>,
        task: tokio::task::JoinHandle<Result<()>>,
    }

    type Ws = tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >;

    impl Fixture {
        async fn new() -> Self {
            let _ = rustls::crypto::ring::default_provider().install_default();
            let certified = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
            let acceptor = build_tls_acceptor(
                &certified.cert.pem(),
                &certified.signing_key.serialize_pem(),
            )
            .unwrap();
            let (state, state_rx) = watch::channel(GlagolState {
                alice_state: "IDLE".into(),
                playing: true,
                volume: 0.6,
                player_state: serde_json::json!({"title": "Track A"}),
                time_since_last_voice_activity: 42,
            });
            let (cmd_tx, commands) = mpsc::unbounded_channel();
            let (updates, _) = broadcast::channel(16);
            let server = Arc::new(GlagolServer {
                software_version: "0.369.1.46".into(),
                verifier: Arc::new(CachingVerifier::new(Arc::new(StaticToken("valid-jwt")))),
                state: state_rx,
                commands: cmd_tx,
                updates: updates.clone(),
            });
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let mut roots = rustls::RootCertStore::empty();
            roots.add(certified.cert.der().clone()).unwrap();
            Self {
                addr,
                tls: Arc::new(
                    rustls::ClientConfig::builder()
                        .with_root_certificates(roots)
                        .with_no_client_auth(),
                ),
                state,
                updates,
                commands,
                task: tokio::spawn(server.serve(listener, acceptor)),
            }
        }

        async fn client(&self) -> Ws {
            let url = format!("wss://localhost:{}/", self.addr.port());
            let tcp = tokio::net::TcpStream::connect(self.addr).await.unwrap();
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

    async fn closed(mut tcp: tokio::net::TcpStream) -> bool {
        use tokio::io::AsyncReadExt;
        !matches!(tcp.read(&mut [0u8; 1]).await, Ok(n) if n > 0)
    }

    #[tokio::test]
    async fn clients_over_the_cap_are_turned_away() {
        let f = Fixture::new().await;
        let connect = || tokio::net::TcpStream::connect(f.addr);
        let mut held = Vec::new();
        for _ in 0..MAX_CLIENTS {
            held.push(connect().await.unwrap());
        }
        let extra = closed(connect().await.unwrap());
        assert!(
            tokio::time::timeout(Duration::from_secs(5), extra)
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn a_client_without_a_handshake_is_dropped() {
        let f = Fixture::new().await;
        let tcp = tokio::net::TcpStream::connect(f.addr).await.unwrap();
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
    async fn an_oversized_message_ends_the_connection() {
        let f = Fixture::new().await;
        let mut ws = f.client().await;
        let _ = ws
            .send(Message::Text("x".repeat(MAX_MESSAGE_BYTES + 1).into()))
            .await;
        let answer = tokio::time::timeout(Duration::from_secs(5), ws.next()).await;
        assert!(!matches!(answer.unwrap(), Some(Ok(Message::Text(_)))));
    }

    #[tokio::test]
    async fn bad_tokens_are_remembered_within_a_bound() {
        struct Counting(std::sync::atomic::AtomicUsize);
        impl TokenVerifier for Counting {
            fn verify<'a>(
                &'a self,
                token: &'a str,
            ) -> Pin<Box<dyn Future<Output = bool> + Send + 'a>> {
                self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                Box::pin(async move { token == "good" })
            }
        }
        let inner = Arc::new(Counting(Default::default()));
        let verifier = CachingVerifier::new(inner.clone());
        assert!(verifier.is_valid("good").await);
        for _ in 0..3 {
            assert!(!verifier.is_valid("bad").await);
        }
        assert_eq!(inner.0.load(std::sync::atomic::Ordering::Relaxed), 2);
        for i in 0..TOKEN_CACHE_MAX * 2 {
            verifier.is_valid(&format!("bad-{i}")).await;
        }
        let cache = verifier.cache.lock().unwrap();
        assert_eq!(cache.len(), TOKEN_CACHE_MAX);
        assert!(cache.contains_key("good"), "bad ones go first");
    }

    #[tokio::test]
    async fn glagol_wss_verifies_token_handles_commands_and_broadcasts_state() {
        let mut f = Fixture::new().await;
        let mut ws = f.client().await;

        // 1. Invalid token -> UNAUTHORIZED
        ws.send(Message::Text(
            serde_json::json!({
                "conversationToken": "bad",
                "id": "r1",
                "payload": {"command": "ping"}
            })
            .to_string()
            .into(),
        ))
        .await
        .unwrap();
        let Message::Text(resp) = ws.next().await.unwrap().unwrap() else {
            panic!()
        };
        let v: Value = serde_json::from_str(&resp).unwrap();
        assert_eq!(v["status"], "UNAUTHORIZED");

        // 2. Valid ping -> SUCCESS + state snapshot
        ws.send(Message::Text(
            serde_json::json!({
                "conversationToken": "valid-jwt",
                "id": "r2",
                "payload": {"command": "ping"}
            })
            .to_string()
            .into(),
        ))
        .await
        .unwrap();
        let Message::Text(resp) = ws.next().await.unwrap().unwrap() else {
            panic!()
        };
        let v: Value = serde_json::from_str(&resp).unwrap();
        assert_eq!(v["status"], "SUCCESS");
        assert_eq!(v["state"]["volume"], 0.6);
        assert_eq!(v["state"]["playerState"]["title"], "Track A");

        // 3. setVolume + sendText dispatched to command channel
        ws.send(Message::Text(
            serde_json::json!({
                "conversationToken": "valid-jwt",
                "id": "r3",
                "payload": {"command": "setVolume", "volume": 0.8}
            })
            .to_string()
            .into(),
        ))
        .await
        .unwrap();
        let _ = ws.next().await.unwrap().unwrap();
        assert_eq!(f.commands.recv().await, Some(GlagolCommand::SetVolume(0.8)));

        // 4. A command nothing carries out is not a success
        ws.send(Message::Text(
            serde_json::json!({
                "conversationToken": "valid-jwt",
                "id": "r4",
                "payload": {"command": "setAlarm"}
            })
            .to_string()
            .into(),
        ))
        .await
        .unwrap();
        let Message::Text(resp) = ws.next().await.unwrap().unwrap() else {
            panic!()
        };
        let v: Value = serde_json::from_str(&resp).unwrap();
        assert_eq!(v["status"], "UNSUPPORTED");
        assert!(f.commands.try_recv().is_err());

        // 5. Broadcast state push reaches authorized client
        let next_state = GlagolState {
            alice_state: "LISTENING".into(),
            playing: false,
            volume: 0.8,
            player_state: Value::Null,
            time_since_last_voice_activity: 0,
        };
        f.state.send_replace(next_state.clone());
        let _ = f.updates.send(next_state);
        let Message::Text(pushed) = ws.next().await.unwrap().unwrap() else {
            panic!()
        };
        let pv: Value = serde_json::from_str(&pushed).unwrap();
        assert_eq!(pv["state"]["aliceState"], "LISTENING");
    }
}
