//! Recognition over a WebSocket while one speaks: vosk-server, asr-golos and
//! asr-tiny.

use futures_util::stream::{self, Stream};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use stationd_core::{Blocks, MIC_RATE, ProviderError, Transcript};
use stationd_helpers::audio::pcm_bytes;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async_with_config};

use crate::api::transport;

/// 0.2 s.
const FRAME_SAMPLES: usize = 3_200;
const MAX_TEXT: usize = 64 << 10;

type Socket = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

async fn connect(url: &str) -> Result<Socket, ProviderError> {
    let config = WebSocketConfig::default()
        .max_message_size(Some(MAX_TEXT))
        .max_frame_size(Some(MAX_TEXT));
    let connected = connect_async_with_config(url, Some(config), true).await;
    connected.map(|(socket, _)| socket).map_err(transport)
}

/// Whether a server is there.
pub(crate) async fn probe(url: &str) -> Result<(), ProviderError> {
    let _ = connect(url).await?.close(None).await;
    Ok(())
}

fn frame(pcm: &[i16]) -> Message {
    Message::binary(pcm_bytes(pcm).collect::<Vec<u8>>())
}

/// Recognizes `pcm`; the caller bounds the time.
pub(crate) async fn transcribe(url: &str, pcm: &[i16]) -> Result<Transcript, ProviderError> {
    let frames: Vec<Message> = pcm.chunks(FRAME_SAMPLES).map(frame).collect();
    exchange(url, stream::iter(frames)).await
}

/// Recognizes `audio` while it comes; its end asks for the result.
pub(crate) async fn live(url: &str, mut audio: Blocks) -> Result<Transcript, ProviderError> {
    let frames = stream::poll_fn(move |cx| audio.poll_recv(cx));
    exchange(url, frames.map(|block| frame(&block))).await
}

async fn exchange(
    url: &str,
    frames: impl Stream<Item = Message>,
) -> Result<Transcript, ProviderError> {
    let (mut tx, mut rx) = connect(url).await?.split();
    let send = async {
        let config = json!({"config": {"sample_rate": MIC_RATE}}).to_string();
        tx.send(Message::text(config)).await.map_err(transport)?;
        let mut frames = std::pin::pin!(frames);
        while let Some(frame) = frames.next().await {
            tx.send(frame).await.map_err(transport)?;
        }
        let end = Message::text(r#"{"eof" : 1}"#);
        tx.send(end).await.map_err(transport)
    };
    let receive = async {
        let mut heard = Transcript::default();
        while let Some(message) = rx.next().await {
            match message.map_err(transport)? {
                Message::Text(text) => add(&mut heard, text.as_str()),
                Message::Close(_) => break,
                _ => {}
            }
        }
        Ok(heard)
    };
    let ((), heard) = tokio::try_join!(send, receive)?;
    let _ = tx.close().await;
    Ok(heard)
}

/// A server sends one final `text` for each utterance, among `partial`s;
/// asr-golos adds its `score`.
fn add(heard: &mut Transcript, message: &str) {
    let Ok(message) = serde_json::from_str::<Value>(message) else {
        return;
    };
    let Some(text) = message["text"].as_str() else {
        return;
    };
    heard.score = message["score"].as_f64().or(heard.score);
    heard.text = format!("{} {}", heard.text, text.trim()).trim().to_owned();
}

#[cfg(test)]
pub(crate) mod tests;
