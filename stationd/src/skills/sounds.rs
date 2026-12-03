//! Sleep sounds: noise generated here and served to the speaker's own player
//! over loopback. The script in `builtin/device` picks the sound, the user's
//! own URLs among them, and sets the sleep timer.
//!
//! The player decodes WAV (gstreamer `decodebin`), so the noise needs no
//! encoder and no downloaded audio.

use std::collections::BTreeMap;
use std::f32::consts::TAU;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, bail};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use crate::journal::log;

/// Generated sounds: path name and what the user calls it.
pub const NOISES: [(&str, &str); 5] = [
    ("rain", "дождь"),
    ("sea", "море"),
    ("white", "белый шум"),
    ("pink", "розовый шум"),
    ("brown", "коричневый шум"),
];

const RATE: u32 = 22_050;
/// Well below full scale: it is played to fall asleep to.
const LEVEL: f32 = 0.25;
const CHUNK_SAMPLES: usize = RATE as usize / 10;
const CHUNK_EVERY: Duration = Duration::from_millis(100);
/// Sent at once, so the player starts without waiting for real time.
const PREFILL_CHUNKS: usize = 20;
const MAX_HEAD_BYTES: usize = 4096;
const HEAD_TIMEOUT: Duration = Duration::from_secs(5);
/// A WAV header must state a length; this one lasts over 13 hours.
const WAV_DATA_BYTES: u32 = 0x7FFF_0000;

pub fn definitions(own: &BTreeMap<String, String>) -> Vec<Value> {
    let names: Vec<&str> = NOISES
        .iter()
        .map(|(_, n)| *n)
        .chain(own.keys().map(String::as_str))
        .collect();
    vec![
        json!({"type": "function", "function": {
            "name": "play_sound",
            "description": "Play a sleep sound on the speaker until stopped, or for minutes \
                            (a sleep timer). шум = белый шум.",
            "parameters": {"type": "object", "properties": {
                "sound": {"type": "string", "enum": names},
                "minutes": {"type": "integer", "description": "Stop after this many minutes, if said"}
            }, "required": ["sound"]}
        }}),
        json!({"type": "function", "function": {
            "name": "stop_sound",
            "description": "Stop the sleep sound now.",
            "parameters": {"type": "object", "properties": {}, "required": []}
        }}),
    ]
}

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

#[derive(Debug, Clone, Copy, PartialEq)]
enum Kind {
    Rain,
    Sea,
    White,
    Pink,
    Brown,
}

impl Kind {
    fn from_key(key: &str) -> Option<Self> {
        Some(match key {
            "rain" => Self::Rain,
            "sea" => Self::Sea,
            "white" => Self::White,
            "pink" => Self::Pink,
            "brown" => Self::Brown,
            _ => return None,
        })
    }
}

/// Noise generators: Paul Kellet's pink filter, a leaky integrator for
/// brown, random drops over pink for rain, and slow swells of brown for sea.
struct Noise {
    kind: Kind,
    rng: u64,
    pink: [f32; 3],
    brown: f32,
    drop: f32,
    t: u64,
}

impl Noise {
    fn new(kind: Kind, seed: u64) -> Self {
        Self {
            kind,
            rng: seed,
            pink: [0.0; 3],
            brown: 0.0,
            drop: 0.0,
            t: 0,
        }
    }

    fn white(&mut self) -> f32 {
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        (self.rng >> 40) as f32 / (1u64 << 23) as f32 - 1.0
    }

    fn pink(&mut self, w: f32) -> f32 {
        let p = &mut self.pink;
        p[0] = 0.997_65 * p[0] + w * 0.099_046;
        p[1] = 0.963 * p[1] + w * 0.296_516_4;
        p[2] = 0.57 * p[2] + w * 1.052_691_3;
        (p[0] + p[1] + p[2] + w * 0.184_8) * 0.25
    }

    fn brown(&mut self, w: f32) -> f32 {
        self.brown = (self.brown + 0.02 * w) / 1.02;
        self.brown * 3.5
    }

    fn sample(&mut self) -> f32 {
        let w = self.white();
        self.t += 1;
        match self.kind {
            Kind::White => w * 0.5,
            Kind::Pink => self.pink(w),
            Kind::Brown => self.brown(w),
            Kind::Rain => {
                let bed = self.pink(w) * 0.6;
                if self.white() > 0.998 {
                    self.drop = 0.3 + 0.4 * self.white().abs();
                }
                self.drop *= 0.996;
                bed + w * self.drop
            }
            Kind::Sea => {
                let wave_s = 9.0;
                let phase = self.t as f32 / (RATE as f32 * wave_s);
                let swell = 0.2 + 0.8 * (0.5 - 0.5 * (TAU * phase).cos());
                let surf = self.pink(w) * 0.3 * swell * swell;
                self.brown(w) * swell + surf
            }
        }
    }

    fn chunk(&mut self, samples: usize) -> Vec<i16> {
        (0..samples)
            .map(|_| {
                let s = (self.sample() * LEVEL).clamp(-1.0, 1.0);
                (s * f32::from(i16::MAX)) as i16
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rms(x: &[i16]) -> f64 {
        (x.iter().map(|s| f64::from(*s).powi(2)).sum::<f64>() / x.len() as f64).sqrt()
    }

    #[test]
    fn every_noise_is_audible_but_soft() {
        for (key, _) in NOISES {
            let kind = Kind::from_key(key).unwrap();
            let pcm = Noise::new(kind, 12345).chunk(RATE as usize * 20);
            let level = rms(&pcm);
            assert!((300.0..8000.0).contains(&level), "{key}: rms {level}");
            let peak = pcm.iter().map(|s| s.unsigned_abs()).max().unwrap();
            assert!(peak < i16::MAX as u16, "{key} clips");
        }
    }

    #[test]
    fn brown_noise_is_darker_than_white() {
        let diff = |kind| {
            let pcm = Noise::new(kind, 7).chunk(RATE as usize);
            let d: Vec<i16> = pcm.windows(2).map(|w| w[1].saturating_sub(w[0])).collect();
            rms(&d) / rms(&pcm)
        };
        assert!(diff(Kind::Brown) < diff(Kind::Pink));
        assert!(diff(Kind::Pink) < diff(Kind::White));
    }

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
