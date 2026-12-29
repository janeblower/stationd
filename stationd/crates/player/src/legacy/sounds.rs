//! The noise generator and its stream server: noise made here and served
//! to the speaker's own player over loopback, for sleep sounds.
//!
//! The player decodes WAV (gstreamer `decodebin`), so the noise needs no
//! encoder and no downloaded audio.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, bail};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use crate::noise::{Kind, Noise, RATE};
use stationd_helpers::journal::log;

const CHUNK_SAMPLES: usize = RATE as usize / 10;
const CHUNK_EVERY: Duration = Duration::from_millis(100);
/// Sent at once, so the player starts without waiting for real time.
const PREFILL_CHUNKS: usize = 20;
const MAX_HEAD_BYTES: usize = 4096;
const HEAD_TIMEOUT: Duration = Duration::from_secs(5);
/// A WAV header must state a length; this one lasts over 13 hours.
const WAV_DATA_BYTES: u32 = 0x7FFF_0000;

/// Serves `/<noise>.wav` endlessly to whoever connects.
pub async fn serve(listener: TcpListener) {
    loop {
        let Ok((stream, _)) = listener.accept().await else {
            continue;
        };
        tokio::spawn(async move {
            if let Err(err) = stream_noise(stream).await {
                log(format_args!("sounds: {err:#}"));
            }
        });
    }
}

async fn stream_noise(mut stream: TcpStream) -> anyhow::Result<()> {
    let path = tokio::time::timeout(HEAD_TIMEOUT, request_path(&mut stream))
        .await
        .context("request timed out")??;
    let key = path.trim_start_matches('/').trim_end_matches(".wav");
    let Some(kind) = Kind::from_key(key) else {
        stream
            .write_all(b"HTTP/1.0 404 Not Found\r\nContent-Length: 0\r\n\r\n")
            .await?;
        return Ok(());
    };
    stream
        .write_all(
            b"HTTP/1.0 200 OK\r\nContent-Type: audio/wav\r\nCache-Control: no-store\r\n\
              Connection: close\r\n\r\n",
        )
        .await?;
    stream.write_all(&wav_header()).await?;
    let mut noise = Noise::new(kind, seed());
    let mut every = tokio::time::interval(CHUNK_EVERY);
    every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut sent = 0;
    loop {
        if sent >= PREFILL_CHUNKS {
            every.tick().await;
        }
        let bytes: Vec<u8> = noise
            .chunk(CHUNK_SAMPLES)
            .iter()
            .flat_map(|s| s.to_le_bytes())
            .collect();
        if stream.write_all(&bytes).await.is_err() {
            // The player went away: stopped, or replaced by another stream.
            return Ok(());
        }
        sent += 1;
    }
}

async fn request_path(stream: &mut TcpStream) -> anyhow::Result<String> {
    let mut head = Vec::new();
    let mut buf = [0u8; 512];
    while !head.windows(4).any(|w| w == b"\r\n\r\n") {
        let n = stream.read(&mut buf).await?;
        if n == 0 || head.len() + n > MAX_HEAD_BYTES {
            bail!("bad request");
        }
        head.extend_from_slice(&buf[..n]);
    }
    let head = String::from_utf8_lossy(&head);
    let mut words = head.split_whitespace();
    match (words.next(), words.next()) {
        (Some("GET"), Some(path)) => Ok(path.split('?').next().unwrap_or_default().to_owned()),
        _ => bail!("bad request"),
    }
}

fn seed() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(1, |d| d.as_nanos() as u64)
        | 1
}

fn wav_header() -> Vec<u8> {
    let mut h = Vec::with_capacity(44);
    h.extend_from_slice(b"RIFF");
    h.extend_from_slice(&(WAV_DATA_BYTES + 36).to_le_bytes());
    h.extend_from_slice(b"WAVEfmt ");
    h.extend_from_slice(&16u32.to_le_bytes());
    h.extend_from_slice(&1u16.to_le_bytes());
    h.extend_from_slice(&1u16.to_le_bytes());
    h.extend_from_slice(&RATE.to_le_bytes());
    h.extend_from_slice(&(RATE * 2).to_le_bytes());
    h.extend_from_slice(&2u16.to_le_bytes());
    h.extend_from_slice(&16u16.to_le_bytes());
    h.extend_from_slice(b"data");
    h.extend_from_slice(&WAV_DATA_BYTES.to_le_bytes());
    h
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wav_header_describes_mono_16_bit() {
        let h = wav_header();
        assert_eq!(h.len(), 44);
        assert_eq!(&h[..4], b"RIFF");
        assert_eq!(u32::from_le_bytes(h[24..28].try_into().unwrap()), RATE);
        assert_eq!(u16::from_le_bytes(h[22..24].try_into().unwrap()), 1);
    }

    #[tokio::test]
    async fn the_server_streams_wav_and_refuses_unknown_paths() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(serve(listener));
        let get = |path: &'static str| async move {
            let mut s = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
            s.write_all(format!("GET {path} HTTP/1.1\r\nHost: x\r\n\r\n").as_bytes())
                .await
                .unwrap();
            let mut buf = vec![0u8; 64 * 1024];
            let mut got = Vec::new();
            while got.len() < 32 * 1024 {
                let n = s.read(&mut buf).await.unwrap();
                if n == 0 {
                    break;
                }
                got.extend_from_slice(&buf[..n]);
            }
            got
        };
        let wav = get("/rain.wav").await;
        let text = String::from_utf8_lossy(&wav[..64]);
        assert!(text.starts_with("HTTP/1.0 200"), "{text}");
        let body = wav.windows(4).position(|w| w == b"RIFF").unwrap();
        assert!(wav.len() - body > 16 * 1024);
        let missing = get("/x.wav").await;
        assert!(String::from_utf8_lossy(&missing).starts_with("HTTP/1.0 404"));
    }
}
