//! `stationd LISTEN REPLY_PCM REPLY_TEXT`
//!
//! Local Uniproxy replacement. This stage answers every voice request with a
//! fixed phrase: REPLY_PCM is 16-bit mono PCM at 44.1 kHz, spoken as REPLY_TEXT.

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, bail};
use futures_util::{Sink, SinkExt, StreamExt};
use stationd::audio::{encode_ogg_opus, pcm_from_le_bytes};
use stationd::session::{Effect, Outbound, Reply, Session, UuidIds};
use stationd::wire::{audio_frame, decode_client, encode_server};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::tungstenite::{Error as WsError, Message};

const PCM_RATE: u32 = 44_100;
const PLACEHOLDER_TRANSCRIPT: &str = "тестовый запрос";

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let [_, listen, pcm_path, text] = args.as_slice() else {
        bail!("usage: stationd LISTEN REPLY_PCM REPLY_TEXT");
    };
    let pcm = std::fs::read(pcm_path).with_context(|| format!("read {pcm_path}"))?;
    let audio = encode_ogg_opus(&pcm_from_le_bytes(&pcm), PCM_RATE, rand_serial())?;
    let reply = Arc::new(Reply {
        text: text.clone(),
        audio,
    });
    let listener = TcpListener::bind(listen.as_str())
        .await
        .with_context(|| format!("bind {listen}"))?;
    eprintln!(
        "stationd listening on {listen}, reply {} bytes of Ogg/Opus",
        reply.audio.len()
    );
    loop {
        let (stream, peer) = listener.accept().await.context("accept")?;
        let reply = reply.clone();
        tokio::spawn(async move {
            match serve(stream, &reply).await {
                Ok(()) => eprintln!("{peer}: closed"),
                Err(err) => eprintln!("{peer}: {err:#}"),
            }
        });
    }
}

async fn serve(stream: TcpStream, reply: &Reply) -> anyhow::Result<()> {
    let ws = tokio_tungstenite::accept_async(stream)
        .await
        .context("handshake")?;
    let (mut tx, mut rx) = ws.split();
    let mut session = Session::new(UuidIds);
    while let Some(msg) = rx.next().await {
        let effects = match msg.context("read")? {
            Message::Binary(data) => match decode_client(&data) {
                Ok(frame) => session.on_frame(frame, now_micros()),
                Err(err) => {
                    eprintln!("undecodable frame ({} bytes): {err}", data.len());
                    Vec::new()
                }
            },
            Message::Text(text) => {
                let head: String = text.chars().take(120).collect();
                eprintln!("unexpected text frame: {head}");
                Vec::new()
            }
            Message::Close(_) => break,
            Message::Ping(_) | Message::Pong(_) | Message::Frame(_) => Vec::new(),
        };
        for effect in effects {
            match effect {
                Effect::Send(out) => send(&mut tx, out).await?,
                Effect::Answer(req) => {
                    eprintln!(
                        "voice request {} ({} audio bytes)",
                        req.message_id,
                        req.audio.len()
                    );
                    let mut out = session.recognized(&req.message_id, PLACEHOLDER_TRANSCRIPT);
                    out.extend(session.reply(&req.message_id, reply.clone()));
                    for o in out {
                        send(&mut tx, o).await?;
                    }
                }
                Effect::Cancel { message_id } => eprintln!("cancelled {message_id}"),
            }
        }
    }
    Ok(())
}

async fn send<S>(tx: &mut S, out: Outbound) -> anyhow::Result<()>
where
    S: Sink<Message, Error = WsError> + Unpin,
{
    let bytes = match out {
        Outbound::Proto(msg) => encode_server(&msg),
        Outbound::Audio { stream, data } => audio_frame(stream, &data),
    };
    tx.send(Message::Binary(bytes.into()))
        .await
        .context("write")
}

fn now_micros() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_micros() as u64)
        .unwrap_or_default()
}

fn rand_serial() -> u32 {
    uuid::Uuid::new_v4().as_u128() as u32
}
