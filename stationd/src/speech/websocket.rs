//! Streaming recognition over WebSocket: vosk-server and the sherpa-onnx
//! online and offline servers.

use std::collections::BTreeMap;

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async_with_config};

use super::MAX_TEXT_BYTES;
use super::convert::{float_bytes, pcm_bytes};
use crate::config::{WebsocketProvider, WsProtocol};
use crate::providers::ProviderError;

/// 0.2 s of audio per frame at 16 kHz.
const FRAME_SAMPLES: usize = 3_200;
/// sherpa-onnx's offline client sends the request in pieces of this size.
const OFFLINE_PIECE: usize = 10_240;

type Socket = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

fn transport(err: impl std::fmt::Display) -> ProviderError {
    ProviderError::Transport(err.to_string())
}

async fn connect(url: &str) -> Result<Socket, ProviderError> {
    let config = WebSocketConfig::default()
        .max_message_size(Some(MAX_TEXT_BYTES))
        .max_frame_size(Some(MAX_TEXT_BYTES));
    let (socket, _) = connect_async_with_config(url, Some(config), true)
        .await
        .map_err(transport)?;
    Ok(socket)
}

/// The messages that carry `pcm` in the server's shape, ending with the
/// one that asks for the final result.
fn requests(protocol: WsProtocol, rate: u32, pcm: &[i16]) -> Vec<Message> {
    match protocol {
        WsProtocol::Vosk => {
            let mut out = vec![Message::text(
                json!({"config": {"sample_rate": rate}}).to_string(),
            )];
            out.extend(
                pcm.chunks(FRAME_SAMPLES)
                    .map(|c| Message::binary(pcm_bytes(c).collect::<Vec<u8>>())),
            );
            out.push(Message::text(r#"{"eof" : 1}"#));
            out
        }
        WsProtocol::Sherpa => {
            let mut out: Vec<Message> = pcm
                .chunks(FRAME_SAMPLES)
                .map(|c| Message::binary(float_bytes(c)))
                .collect();
            out.push(Message::text("Done"));
            out
        }
        WsProtocol::SherpaOffline => {
            let samples = float_bytes(pcm);
            let mut all = rate.to_le_bytes().to_vec();
            all.extend(
                u32::try_from(samples.len())
                    .unwrap_or(u32::MAX)
                    .to_le_bytes(),
            );
            all.extend(samples);
            all.chunks(OFFLINE_PIECE)
                .map(|c| Message::binary(c.to_vec()))
                .collect()
        }
    }
}

/// Final text gathered from the server's results: Vosk sends one final
/// `text` per utterance among `partial`s; sherpa-onnx resends the whole
/// current `segment` each time; a plain string is a final result.
#[derive(Default)]
struct Transcript {
    finals: Vec<String>,
    segments: BTreeMap<u64, String>,
}

impl Transcript {
    fn add(&mut self, message: &str) {
        let Ok(value) = serde_json::from_str::<Value>(message) else {
            self.finals.push(message.trim().to_owned());
            return;
        };
        let text = value["text"].as_str().map(str::trim).unwrap_or_default();
        match value["segment"].as_u64() {
            Some(segment) => {
                self.segments.insert(segment, text.to_owned());
            }
            None if value.get("text").is_some() => self.finals.push(text.to_owned()),
            None if value.is_string() => self
                .finals
                .push(value.as_str().unwrap_or_default().trim().to_owned()),
            None => {}
        }
    }

    fn text(self) -> String {
        let parts: Vec<String> = self
            .finals
            .into_iter()
            .chain(self.segments.into_values())
            .filter(|t| !t.is_empty())
            .collect();
        parts.join(" ")
    }
}

/// Recognizes `pcm`, which is at the provider's `sample_rate`; the caller
/// bounds the time.
pub async fn transcribe(p: &WebsocketProvider, pcm: &[i16]) -> Result<String, ProviderError> {
    let socket = connect(&p.url).await?;
    let (mut tx, mut rx) = socket.split();
    let messages = requests(p.protocol, p.sample_rate, pcm);
    let send = async {
        for m in messages {
            tx.send(m).await.map_err(transport)?;
        }
        Ok::<_, ProviderError>(())
    };
    let receive = async {
        let mut transcript = Transcript::default();
        while let Some(message) = rx.next().await {
            match message.map_err(transport)? {
                Message::Text(text) => {
                    transcript.add(text.as_str());
                    // The offline server answers once, then waits for `Done`.
                    if p.protocol == WsProtocol::SherpaOffline {
                        break;
                    }
                }
                Message::Close(_) => break,
                _ => {}
            }
        }
        Ok::<_, ProviderError>(transcript)
    };
    let (sent, received) = tokio::join!(send, receive);
    sent?;
    let transcript = received?;
    let mut socket = tx.reunite(rx).map_err(transport)?;
    if p.protocol == WsProtocol::SherpaOffline {
        let _ = socket.send(Message::text("Done")).await;
    }
    let _ = socket.close(None).await;
    Ok(transcript.text())
}

/// Whether the server takes a WebSocket connection.
pub async fn probe(p: &WebsocketProvider) -> Result<String, ProviderError> {
    let mut socket = connect(&p.url).await?;
    let _ = socket.close(None).await;
    Ok("connected".into())
}

#[cfg(test)]
mod tests;
