use std::net::TcpStream;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use tungstenite::protocol::WebSocketConfig;
use tungstenite::{Message, accept_with_config};

const RATE: u64 = 16_000;
const MAX_BYTES: usize = 60 * RATE as usize * 2;
const MAX_MESSAGE: usize = 1 << 20;
const IO_TIMEOUT: Duration = Duration::from_secs(10);

pub fn samples(bytes: &[u8]) -> Vec<i16> {
    bytes
        .as_chunks()
        .0
        .iter()
        .map(|&sample| i16::from_le_bytes(sample))
        .collect()
}

/// Answers one phrase of the Vosk protocol: 16-bit PCM in binary messages,
/// then `{"eof": 1}`.
pub fn serve(stream: TcpStream, recognize: impl Fn(&[i16]) -> Result<String>) -> Result<()> {
    stream.set_read_timeout(Some(IO_TIMEOUT))?;
    stream.set_write_timeout(Some(IO_TIMEOUT))?;
    let config = WebSocketConfig::default()
        .max_message_size(Some(MAX_MESSAGE))
        .max_frame_size(Some(MAX_MESSAGE));
    let mut socket = accept_with_config(stream, Some(config)).context("handshake")?;
    let mut audio = Vec::new();
    loop {
        match socket.read()? {
            Message::Binary(pcm) => {
                ensure!(audio.len() + pcm.len() <= MAX_BYTES, "phrase too long");
                audio.extend_from_slice(&pcm);
            }
            Message::Text(text) => {
                let request: Value = serde_json::from_str(&text).context("request")?;
                if let Some(rate) = request["config"]["sample_rate"].as_f64() {
                    ensure!(rate == RATE as f64, "only {RATE} Hz audio is supported");
                }
                if request.get("eof").is_some() {
                    break;
                }
            }
            // The panel's check only connects.
            Message::Close(_) => return Ok(()),
            _ => {}
        }
    }
    let start = Instant::now();
    let pcm = samples(&audio);
    let text = recognize(&pcm)?;
    eprintln!(
        "asr-tiny: {:.2} s audio, {} ms",
        pcm.len() as f64 / RATE as f64,
        start.elapsed().as_millis()
    );
    socket.send(Message::text(json!({ "text": text }).to_string()))?;
    socket.close(None)?;
    // Until the client's half of the close, or its hanging up.
    while socket.read().is_ok() {}
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;

    use tungstenite::WebSocket;

    use super::*;

    /// A client of a server that answers with the samples it got.
    fn client() -> (WebSocket<TcpStream>, std::thread::JoinHandle<Result<()>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server =
            std::thread::spawn(move || serve(listener.accept()?.0, |pcm| Ok(format!("«{pcm:?}»"))));
        let stream = TcpStream::connect(address).unwrap();
        let (socket, _) = tungstenite::client(format!("ws://{address}"), stream).unwrap();
        (socket, server)
    }

    #[test]
    fn answers_once_after_eof_and_closes() {
        let (mut socket, server) = client();
        for message in [
            Message::text(r#"{"config":{"sample_rate":16000}}"#),
            // A sample split between two messages.
            Message::binary(vec![1, 0, 2]),
            Message::binary(vec![0, 255, 255]),
            Message::text(r#"{"eof" : 1}"#),
        ] {
            socket.send(message).unwrap();
        }
        let answer = socket.read().unwrap().into_text().unwrap();
        let answer: Value = serde_json::from_str(&answer).unwrap();
        assert_eq!(answer, json!({"text": "«[1, 2, -1]»"}));
        assert!(socket.read().unwrap().is_close());
        assert!(socket.read().is_err());
        server.join().unwrap().unwrap();
    }

    #[test]
    fn refuses_another_rate_and_endless_audio() {
        let (mut socket, server) = client();
        socket
            .send(Message::text(r#"{"config":{"sample_rate":8000}}"#))
            .unwrap();
        assert!(server.join().unwrap().is_err());

        let (mut socket, server) = client();
        for _ in 0..=MAX_BYTES / 1_000_000 {
            if socket.send(Message::binary(vec![0; 1_000_000])).is_err() {
                break;
            }
        }
        assert!(server.join().unwrap().is_err());
    }

    #[test]
    fn a_check_that_only_connects_is_no_error() {
        let (mut socket, server) = client();
        socket.close(None).unwrap();
        while socket.read().is_ok() {}
        server.join().unwrap().unwrap();
    }
}
