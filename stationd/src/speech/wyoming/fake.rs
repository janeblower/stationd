//! An in-process Wyoming server: describes itself, transcribes by counting
//! the audio it got, and speaks a tone in two chunks.

use serde_json::{Value, json};
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::sync::mpsc;

use super::{Event, read_event, write_event};

/// Every event the server received, in order.
pub type Seen = mpsc::UnboundedReceiver<Event>;

/// Answers as a Wyoming server on a free port until the test ends.
pub async fn serve() -> (String, Seen) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let (seen_tx, seen) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let seen_tx = seen_tx.clone();
            tokio::spawn(async move {
                let mut conn = BufReader::new(stream);
                let mut samples = 0;
                while let Ok(event) = read_event(&mut conn).await {
                    let _ = seen_tx.send(event.clone());
                    match event.kind.as_str() {
                        "describe" => {
                            let info = json!({
                                "asr": [{"name": "faster-whisper", "models": [{"name": "tiny"}]}],
                                "tts": [{"name": "piper", "voices": [
                                    {"name": "en_US-amy", "languages": ["en_US"]},
                                    {"name": "ru_RU-irina", "languages": ["ru_RU"]},
                                ]}],
                            });
                            write_event(&mut conn, "info", info, &[]).await.unwrap();
                        }
                        "audio-chunk" => samples += event.payload.len() / 2,
                        "audio-stop" => {
                            let text = json!({"text": format!(" {samples} samples ")});
                            write_event(&mut conn, "transcript", text, &[])
                                .await
                                .unwrap();
                        }
                        "synthesize" if event.data["text"] == "fail" => {
                            write_event(&mut conn, "error", json!({"text": "no voice"}), &[])
                                .await
                                .unwrap();
                        }
                        "synthesize" => speak(&mut conn).await,
                        _ => {}
                    }
                }
            });
        }
    });
    (address, seen)
}

/// 16-bit stereo at 22050 Hz, the second chunk with its data after the
/// header as newer servers send it.
async fn speak(conn: &mut BufReader<tokio::net::TcpStream>) {
    let format = json!({"rate": 22_050, "width": 2, "channels": 2});
    write_event(conn, "audio-start", format.clone(), &[])
        .await
        .unwrap();
    let stereo: Vec<u8> = [100i16, 300, -100, -300]
        .iter()
        .flat_map(|s| s.to_le_bytes())
        .collect();
    write_event(conn, "audio-chunk", format.clone(), &stereo)
        .await
        .unwrap();
    let data = format.to_string();
    let header = json!({"type": "audio-chunk", "data_length": data.len(),
                        "payload_length": stereo.len()});
    let mut raw = format!("{header}\n{data}").into_bytes();
    raw.extend_from_slice(&stereo);
    conn.write_all(&raw).await.unwrap();
    write_event(conn, "audio-stop", Value::Object(Default::default()), &[])
        .await
        .unwrap();
}
