//! `uniproxy-tap LISTEN UPSTREAM OUT_DIR`
//!
//! Accepts aliced's Uniproxy WebSocket on LISTEN, relays it to UPSTREAM and writes
//! one JSONL trace per connection into OUT_DIR.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use anyhow::{Context, bail};
use futures_util::{SinkExt, StreamExt};
use serde_json::json;
use stationd::tap::{
    Direction, FrameKind, FrameRecord, forwarded_headers, offered_subprotocols, redacted_headers,
    upstream_url,
};
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::handshake::client::Response as ClientResponse;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::http::{HeaderValue, StatusCode};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

const MAX_FRAME: usize = 8 << 20;

type Upstream = WebSocketStream<MaybeTlsStream<TcpStream>>;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    rustls::crypto::ring::default_provider()
        .install_default()
        .map_err(|_| anyhow::anyhow!("rustls crypto provider already installed"))?;
    let args: Vec<String> = std::env::args().collect();
    let [_, listen, upstream, out_dir] = args.as_slice() else {
        bail!("usage: uniproxy-tap LISTEN UPSTREAM OUT_DIR");
    };
    tokio::fs::create_dir_all(out_dir)
        .await
        .with_context(|| format!("create {out_dir}"))?;
    let listener = TcpListener::bind(listen.as_str())
        .await
        .with_context(|| format!("bind {listen}"))?;
    eprintln!("listening on {listen}, upstream {upstream}");
    let upstream = Arc::new(upstream.clone());
    let out_dir = Arc::new(PathBuf::from(out_dir));
    let counter = Arc::new(AtomicU64::new(0));
    loop {
        let (stream, peer) = listener.accept().await.context("accept")?;
        let id = counter.fetch_add(1, Ordering::Relaxed);
        let (upstream, out_dir) = (upstream.clone(), out_dir.clone());
        tokio::spawn(async move {
            if let Err(err) = serve(stream, id, &upstream, &out_dir).await {
                eprintln!("connection {id} from {peer}: {err:#}");
            }
        });
    }
}

async fn serve(stream: TcpStream, id: u64, upstream: &str, out_dir: &Path) -> anyhow::Result<()> {
    let started = Instant::now();
    let mut upstream_ws: Option<Upstream> = None;
    let mut meta = serde_json::Value::Null;
    let callback = |req: &Request, mut resp: Response| -> Result<Response, ErrorResponse> {
        let url = upstream_url(upstream, req.uri().query());
        meta = json!({
            "conn": id,
            "path": req.uri().to_string(),
            "upstream": url,
            "headers": redacted_headers(req.headers()),
        });
        // The handshake callback is synchronous, but the selected subprotocol must
        // come from the upstream, so the upstream dial has to finish first.
        let dialed = tokio::task::block_in_place(|| {
            tokio::runtime::Handle::current().block_on(dial(&url, req))
        });
        match dialed {
            Ok((ws, upstream_resp)) => {
                if let Some(proto) = upstream_resp.headers().get("sec-websocket-protocol") {
                    resp.headers_mut()
                        .insert("sec-websocket-protocol", proto.clone());
                }
                upstream_ws = Some(ws);
                Ok(resp)
            }
            Err(err) => {
                eprintln!("connection {id}: upstream dial failed: {err:#}");
                let mut fail = ErrorResponse::new(Some("upstream unavailable".into()));
                *fail.status_mut() = StatusCode::BAD_GATEWAY;
                Err(fail)
            }
        }
    };
    let downstream = tokio_tungstenite::accept_hdr_async(stream, callback)
        .await
        .context("downstream handshake")?;
    let upstream_ws = upstream_ws.context("upstream missing after handshake")?;

    let (tx, rx) = mpsc::unbounded_channel::<String>();
    tx.send(meta.to_string())?;
    let path = out_dir.join(format!("trace-{}-{id}.jsonl", unix_secs()));
    let writer = tokio::spawn(write_trace(path, rx));

    let (down_tx, down_rx) = downstream.split();
    let (up_tx, up_rx) = upstream_ws.split();
    let to_server = relay(down_rx, up_tx, Direction::Client, started, tx.clone());
    let to_client = relay(up_rx, down_tx, Direction::Server, started, tx);
    let outcome = tokio::select! {
        r = to_server => r,
        r = to_client => r,
    };
    writer.await??;
    outcome
}

async fn dial(url: &str, req: &Request) -> anyhow::Result<(Upstream, ClientResponse)> {
    let mut request = url.into_client_request().context("upstream url")?;
    for (name, value) in forwarded_headers(req.headers()) {
        request.headers_mut().append(name, value);
    }
    let protocols = offered_subprotocols(req.headers()).join(", ");
    if !protocols.is_empty() {
        request
            .headers_mut()
            .insert("sec-websocket-protocol", HeaderValue::from_str(&protocols)?);
    }
    tokio_tungstenite::connect_async(request)
        .await
        .context("upstream connect")
}

async fn relay<R, W>(
    mut source: R,
    mut sink: W,
    dir: Direction,
    started: Instant,
    trace: mpsc::UnboundedSender<String>,
) -> anyhow::Result<()>
where
    R: futures_util::Stream<Item = Result<Message, tokio_tungstenite::tungstenite::Error>> + Unpin,
    W: futures_util::Sink<Message, Error = tokio_tungstenite::tungstenite::Error> + Unpin,
{
    while let Some(msg) = source.next().await {
        let msg = msg.with_context(|| format!("{dir:?} read"))?;
        let ms = started.elapsed().as_millis();
        let record = match &msg {
            Message::Text(text) => FrameRecord::new(ms, dir, FrameKind::Text, text.as_bytes()),
            Message::Binary(data) if data.len() <= MAX_FRAME => {
                FrameRecord::new(ms, dir, FrameKind::Binary, data)
            }
            Message::Binary(data) => bail!("{dir:?} frame too large: {}", data.len()),
            Message::Close(_) => FrameRecord::new(ms, dir, FrameKind::Close, &[]),
            Message::Ping(_) | Message::Pong(_) | Message::Frame(_) => continue,
        };
        trace.send(serde_json::to_string(&record)?)?;
        let closing = matches!(msg, Message::Close(_));
        sink.send(msg)
            .await
            .with_context(|| format!("{dir:?} write"))?;
        if closing {
            break;
        }
    }
    Ok(())
}

async fn write_trace(path: PathBuf, mut rx: mpsc::UnboundedReceiver<String>) -> anyhow::Result<()> {
    let mut file = tokio::fs::File::create(&path)
        .await
        .with_context(|| format!("create {}", path.display()))?;
    while let Some(line) = rx.recv().await {
        file.write_all(line.as_bytes()).await?;
        file.write_all(b"\n").await?;
        file.flush().await?;
    }
    Ok(())
}

fn unix_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or_default()
}
