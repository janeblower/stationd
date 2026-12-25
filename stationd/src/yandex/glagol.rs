//! Local Glagol WebSocket TLS server (`[::]:1961`) compatible with the
//! «Дом с Алисой» app and LAN integrations (e.g. Home Assistant YandexStation).
//!
//! Protocol summary:
//! - TLS server using the device certificate & private key from `devices.json`
//!   (`glagol.security.server_certificate` / `server_private_key`).
//! - Incoming JSON frames carry `conversationToken`, `id`, and `payload`
//!   (`command`: `ping`, `sendText`, `playMusic`, `play`, `stop`, `next`,
//!   `prev`, `rewind`, `setVolume`, `setAlarm`, `vinsRequest`, `update_state`).
//! - Token is validated via [`TokenVerifier`] (with in-memory caching).
//! - Broadcasts updated [`GlagolState`] snapshots to all connected clients.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use futures_util::{SinkExt, StreamExt};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::net::TcpListener;
use tokio::sync::{broadcast, mpsc, watch};
use tokio_rustls::TlsAcceptor;
use tokio_tungstenite::tungstenite::Message;

use crate::journal::log;

pub const DEFAULT_GLAGOL_PORT: u16 = 1961;
const TOKEN_CACHE_TTL: Duration = Duration::from_secs(300);

/// Abstract Glagol `conversationToken` verifier (backed by `BackendClient::glagol_check_token`
/// in production, or a mock in tests).
pub trait TokenVerifier: Send + Sync {
    fn verify<'a>(&'a self, token: &'a str) -> Pin<Box<dyn Future<Output = bool> + Send + 'a>>;
}

/// Caching wrapper around any [`TokenVerifier`].
pub struct CachingVerifier {
    inner: Arc<dyn TokenVerifier>,
    cache: Mutex<HashMap<String, Instant>>,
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
            if let Some(&exp) = guard.get(token)
                && Instant::now() < exp
            {
                return true;
            }
        }
        let ok = self.inner.verify(token).await;
        if ok {
            let mut guard = self.cache.lock().unwrap_or_else(|e| e.into_inner());
            guard.insert(token.to_owned(), Instant::now() + TOKEN_CACHE_TTL);
        }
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
    PlayMusic { id: String, kind: String },
    Play,
    Stop,
    Next,
    Prev,
    Rewind(f64),
    Repeat(String),
    Shuffle(bool),
    StopAlarm,
    SetVolume(f64),
    SetAlarm(Value),
    VinsRequest(Value),
    ServerAction { name: String, payload: Value },
    UpdateState(Value),
    Other { command: String, payload: Value },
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
        loop {
            let (tcp, peer) = listener.accept().await.context("glagol accept")?;
            let acceptor = acceptor.clone();
            let ctx = self.clone();
            tokio::spawn(async move {
                let tls = match acceptor.accept(tcp).await {
                    Ok(s) => s,
                    Err(err) => return log(format_args!("glagol {peer}: tls: {err}")),
                };
                let ws = match tokio_tungstenite::accept_async(tls).await {
                    Ok(s) => s,
                    Err(err) => return log(format_args!("glagol {peer}: ws: {err}")),
                };
                if let Err(err) = ctx.handle_client(ws).await {
                    log(format_args!("glagol {peer}: {err:#}"));
                }
            });
        }
    }

    async fn handle_client(
        &self,
        ws: tokio_tungstenite::WebSocketStream<
            tokio_rustls::server::TlsStream<tokio::net::TcpStream>,
        >,
    ) -> Result<()> {
        let (mut tx, mut rx) = ws.split();
        let mut updates = self.updates.subscribe();
        let mut authorized = false;

        loop {
            tokio::select! {
                msg = rx.next() => {
                    let Some(msg) = msg else { return Ok(()) };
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
                                tx.send(Message::Text(reply.to_string().into())).await?;
                                continue;
                            }
                            authorized = true;
                            let cmd = parse_command(&frame.payload);
                            if cmd != GlagolCommand::Ping {
                                let _ = self.commands.send(cmd);
                            }
                            let state = self.state.borrow().clone();
                            let reply = self.state_envelope(Some(&frame.id), "SUCCESS", &state);
                            tx.send(Message::Text(reply.to_string().into())).await?;
                        }
                        Message::Ping(p) => {
                            tx.send(Message::Pong(p)).await?;
                        }
                        Message::Close(_) => return Ok(()),
                        _ => {}
                    }
                }
                Ok(state) = updates.recv(), if authorized => {
                    let push = self.state_envelope(None, "SUCCESS", &state);
                    tx.send(Message::Text(push.to_string().into())).await?;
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

pub fn parse_command(payload: &Value) -> GlagolCommand {
    let cmd = payload
        .get("command")
        .and_then(Value::as_str)
        .unwrap_or_default();
    match cmd {
        "ping" => GlagolCommand::Ping,
        "sendText" => GlagolCommand::SendText(
            payload
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
        ),
        "playMusic" => GlagolCommand::PlayMusic {
            id: payload
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            kind: payload
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or("track")
                .to_owned(),
        },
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
        "setAlarm" => GlagolCommand::SetAlarm(payload.clone()),
        "vinsRequest" => GlagolCommand::VinsRequest(payload.clone()),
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
        "update_state" | "updateState" => GlagolCommand::UpdateState(payload.clone()),
        other => GlagolCommand::Other {
            command: other.to_owned(),
            payload: payload.clone(),
        },
    }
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

    #[tokio::test]
    async fn glagol_wss_verifies_token_handles_commands_and_broadcasts_state() {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let certified = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        let cert_pem = certified.cert.pem();
        let key_pem = certified.signing_key.serialize_pem();
        let acceptor = build_tls_acceptor(&cert_pem, &key_pem).unwrap();

        let (state_tx, state_rx) = watch::channel(GlagolState {
            alice_state: "IDLE".into(),
            playing: true,
            volume: 0.6,
            player_state: serde_json::json!({"title": "Track A"}),
            time_since_last_voice_activity: 42,
        });
        let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel();
        let (upd_tx, _) = broadcast::channel(16);

        let server = Arc::new(GlagolServer {
            software_version: "0.369.1.46".into(),
            verifier: Arc::new(CachingVerifier::new(Arc::new(StaticToken("valid-jwt")))),
            state: state_rx,
            commands: cmd_tx,
            updates: upd_tx.clone(),
        });

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv_task = tokio::spawn(server.serve(listener, acceptor));

        // Client trusting our self-signed test cert
        let mut roots = rustls::RootCertStore::empty();
        roots.add(certified.cert.der().clone()).unwrap();
        let client_tls = Arc::new(
            rustls::ClientConfig::builder()
                .with_root_certificates(roots)
                .with_no_client_auth(),
        );
        let url = format!("wss://localhost:{}/", addr.port());
        let tcp = tokio::net::TcpStream::connect(addr).await.unwrap();
        let (mut ws, _) = tokio_tungstenite::client_async_tls_with_config(
            url,
            tcp,
            None,
            Some(Connector::Rustls(client_tls)),
        )
        .await
        .unwrap();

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
        assert_eq!(cmd_rx.recv().await, Some(GlagolCommand::SetVolume(0.8)));

        // 4. Broadcast state push reaches authorized client
        let next_state = GlagolState {
            alice_state: "LISTENING".into(),
            playing: false,
            volume: 0.8,
            player_state: Value::Null,
            time_since_last_voice_activity: 0,
        };
        state_tx.send_replace(next_state.clone());
        let _ = upd_tx.send(next_state);
        let Message::Text(pushed) = ws.next().await.unwrap().unwrap() else {
            panic!()
        };
        let pv: Value = serde_json::from_str(&pushed).unwrap();
        assert_eq!(pv["state"]["aliceState"], "LISTENING");

        srv_task.abort();
    }
}
