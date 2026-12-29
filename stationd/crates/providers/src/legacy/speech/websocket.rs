//! Streaming recognition over WebSocket: vosk-server and the sherpa-onnx
//! online and offline servers.

use std::collections::BTreeMap;
use std::sync::Arc;

use futures_util::{SinkExt, Stream, StreamExt};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async_with_config};

use super::MAX_TEXT_BYTES;
use crate::legacy::config::{WebsocketProvider, WsProtocol};
use crate::legacy::providers;
use stationd_core::legacy::ProviderError;
use stationd_helpers::legacy::convert::{float_bytes, pcm_bytes};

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
    if protocol == WsProtocol::SherpaOffline {
        let samples = float_bytes(pcm);
        let mut all = rate.to_le_bytes().to_vec();
        all.extend(
            u32::try_from(samples.len())
                .unwrap_or(u32::MAX)
                .to_le_bytes(),
        );
        all.extend(samples);
        return all
            .chunks(OFFLINE_PIECE)
            .map(|c| Message::binary(c.to_vec()))
            .collect();
    }
    head(protocol, rate)
        .into_iter()
        .chain(pcm.chunks(FRAME_SAMPLES).map(|c| frame(protocol, c)))
        .chain([tail(protocol)])
        .collect()
}

fn head(protocol: WsProtocol, rate: u32) -> Option<Message> {
    (protocol == WsProtocol::Vosk)
        .then(|| Message::text(json!({"config": {"sample_rate": rate}}).to_string()))
}

fn frame(protocol: WsProtocol, pcm: &[i16]) -> Message {
    match protocol {
        WsProtocol::Vosk => Message::binary(pcm_bytes(pcm).collect::<Vec<u8>>()),
        _ => Message::binary(float_bytes(pcm)),
    }
}

fn tail(protocol: WsProtocol) -> Message {
    match protocol {
        WsProtocol::Vosk => Message::text(r#"{"eof" : 1}"#),
        _ => Message::text("Done"),
    }
}

/// Final text gathered from the server's results: Vosk sends one final
/// `text` per utterance among `partial`s; sherpa-onnx resends the whole
/// current `segment` each time; a plain string is a final result.
/// asr-golos adds its `score` to the final result.
#[derive(Default)]
struct Transcript {
    finals: Vec<String>,
    segments: BTreeMap<u64, String>,
    score: Option<f64>,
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
            None if value.get("text").is_some() => {
                self.finals.push(text.to_owned());
                self.score = value["score"].as_f64().or(self.score);
            }
            None if value.is_string() => self
                .finals
                .push(value.as_str().unwrap_or_default().trim().to_owned()),
            None => {}
        }
    }

    fn text(self) -> providers::Transcript {
        let parts: Vec<String> = self
            .finals
            .into_iter()
            .chain(self.segments.into_values())
            .filter(|t| !t.is_empty())
            .collect();
        providers::Transcript {
            score: self.score,
            ..parts.join(" ").into()
        }
    }
}

/// Recognizes `pcm`, which is at the provider's `sample_rate`; the caller
/// bounds the time.
pub async fn transcribe(p: &WebsocketProvider, pcm: &[i16]) -> Result<String, ProviderError> {
    let messages = requests(p.protocol, p.sample_rate, pcm);
    Ok(exchange(p, futures_util::stream::iter(messages))
        .await?
        .text)
}

/// Whether `p` takes speech at `rate` while it is said.
pub fn streams(p: &WebsocketProvider, rate: u32) -> bool {
    p.protocol != WsProtocol::SherpaOffline && p.sample_rate == rate
}

/// Recognizes the speech sent on `audio` while it is said, at the
/// provider's `sample_rate`; the end of `audio` asks for the result.
pub async fn transcribe_live(
    p: &WebsocketProvider,
    mut audio: mpsc::UnboundedReceiver<Arc<[i16]>>,
) -> Result<providers::Transcript, ProviderError> {
    let protocol = p.protocol;
    let frames = futures_util::stream::poll_fn(move |cx| audio.poll_recv(cx))
        .map(move |block| frame(protocol, &block));
    let messages = futures_util::stream::iter(head(protocol, p.sample_rate))
        .chain(frames)
        .chain(futures_util::stream::once(async move { tail(protocol) }));
    exchange(p, messages).await
}

async fn exchange(
    p: &WebsocketProvider,
    messages: impl Stream<Item = Message>,
) -> Result<providers::Transcript, ProviderError> {
    let socket = connect(&p.url).await?;
    let (mut tx, mut rx) = socket.split();
    let send = async {
        let mut messages = std::pin::pin!(messages);
        while let Some(m) = messages.next().await {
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

/// Recognizes the short `audio` on `check_url` within `within`, and once
/// more on `url` if that fails: the wake word check must not hang on one
/// server, nor wait behind a phrase on the other.
pub async fn transcribe_check(
    p: &WebsocketProvider,
    mut audio: mpsc::UnboundedReceiver<Arc<[i16]>>,
    within: std::time::Duration,
) -> Result<providers::Transcript, ProviderError> {
    let (tx, first) = mpsc::unbounded_channel();
    let kept = async {
        let tx = tx;
        let mut kept = Vec::new();
        while let Some(block) = audio.recv().await {
            kept.push(block.clone());
            // The first server may have failed already.
            let _ = tx.send(block);
        }
        kept
    };
    let on = |url: &str| WebsocketProvider {
        url: url.to_owned(),
        ..p.clone()
    };
    let check = on(p.check_url.as_deref().unwrap_or(&p.url));
    let tried = tokio::time::timeout(within, transcribe_live(&check, first));
    let (kept, tried) = tokio::join!(kept, tried);
    let err = match tried {
        Ok(Ok(heard)) => return Ok(heard),
        Ok(Err(err)) => err,
        Err(_) => ProviderError::Transport("timed out".into()),
    };
    stationd_helpers::journal::log(format_args!(
        "wake check: {}: {err}, again on {}",
        check.url, p.url
    ));
    let (tx, again) = mpsc::unbounded_channel();
    kept.into_iter().for_each(|block| {
        let _ = tx.send(block);
    });
    drop(tx);
    tokio::time::timeout(within, transcribe_live(&on(&p.url), again))
        .await
        .map_err(|_| ProviderError::Transport("timed out".into()))?
}

/// Whether the server takes a WebSocket connection.
pub async fn probe(p: &WebsocketProvider) -> Result<String, ProviderError> {
    let mut socket = connect(&p.url).await?;
    let _ = socket.close(None).await;
    Ok("connected".into())
}

#[cfg(test)]
mod tests;
