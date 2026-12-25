//! Yandex Music client (`mediad` equivalent):
//! - AES-128-CTR stream decryptor matching `libquasar_gstreamer.so` `aesctrdec`
//!   (32-char hex key, 128-bit big-endian block counter starting at 0)
//! - Audio DSP chain: ReplayGain normalization, 5-band peaking biquad EQ,
//!   and smooth fade-in / fade-out
//! - Persistent WebSocket client for `wss://ws.api.music.yandex.net/quasar/websocket`
//! - Queue state tracker producing `AudioPlayer` state for UniProxy & Glagol.

use std::f64::consts::PI;
use std::io::{self, Read};
use std::time::Duration;

use aes::Aes128;
use aes::cipher::{BlockCipherEncrypt, KeyInit};
use anyhow::{Context, Result, bail, ensure};
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::{broadcast, mpsc};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;

use crate::journal::log;
use crate::proto::{AudioPlayer, CurrentlyPlaying};

pub const DEFAULT_MUSIC_WS_URL: &str = "wss://ws.api.music.yandex.net/quasar/websocket";
const PING_EVERY: Duration = Duration::from_secs(30);

/// AES-128-CTR decryptor matching Yandex's GStreamer `aesctrdec` plugin.
///
/// Key is 16 bytes (32 hex chars). Counter block for byte offset `offset` is:
/// `[0u8; 8] || (offset / 16).to_be_bytes()`.
#[derive(Clone)]
pub struct Aes128Ctr {
    cipher: Aes128,
    offset: u64,
}

impl Aes128Ctr {
    pub fn from_hex_key(hex_key: &str) -> Result<Self> {
        let key = parse_hex_16(hex_key)?;
        Ok(Self::new(&key, 0))
    }

    pub fn new(key: &[u8; 16], initial_offset: u64) -> Self {
        Self {
            cipher: Aes128::new(key.into()),
            offset: initial_offset,
        }
    }

    pub fn offset(&self) -> u64 {
        self.offset
    }

    pub fn seek(&mut self, byte_offset: u64) {
        self.offset = byte_offset;
    }

    /// Decrypts (or encrypts) `buf` in place and advances the byte offset.
    pub fn apply_keystream(&mut self, buf: &mut [u8]) {
        let mut pos = 0;
        while pos < buf.len() {
            let block_idx = self.offset / 16;
            let in_block = (self.offset % 16) as usize;
            let mut counter = [0u8; 16];
            counter[8..16].copy_from_slice(&block_idx.to_be_bytes());
            let mut block = counter.into();
            self.cipher.encrypt_block(&mut block);
            let ks: [u8; 16] = block.into();
            let take = (16 - in_block).min(buf.len() - pos);
            for i in 0..take {
                buf[pos + i] ^= ks[in_block + i];
            }
            pos += take;
            self.offset += take as u64;
        }
    }
}

/// `std::io::Read` adapter applying [`Aes128Ctr`] on the fly.
pub struct AesCtrReader<R> {
    inner: R,
    ctr: Aes128Ctr,
}

impl<R> AesCtrReader<R> {
    pub fn new(inner: R, ctr: Aes128Ctr) -> Self {
        Self { inner, ctr }
    }
}

impl<R: Read> Read for AesCtrReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        if n > 0 {
            self.ctr.apply_keystream(&mut buf[..n]);
        }
        Ok(n)
    }
}

pub fn parse_hex_16(hex: &str) -> Result<[u8; 16]> {
    let hex = hex.trim();
    ensure!(
        hex.len() == 32,
        "AES-128 key must be 32 hex chars, got {}",
        hex.len()
    );
    let mut out = [0u8; 16];
    for (slot, pair) in out.iter_mut().zip(hex.as_bytes().as_chunks::<2>().0) {
        let s = std::str::from_utf8(pair).context("non-utf8 hex key")?;
        *slot = u8::from_str_radix(s, 16).context("invalid hex byte in AES key")?;
    }
    Ok(out)
}

/// Center frequencies (Hz) of the 5-band Yandex Station equalizer.
pub const EQ_BAND_FREQS: [f64; 5] = [60.0, 230.0, 910.0, 3_600.0, 14_000.0];

#[derive(Clone, Copy, Default)]
struct Biquad {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
    z1: [f64; 2],
    z2: [f64; 2],
}

impl Biquad {
    fn peaking(sample_rate: f64, freq: f64, q: f64, gain_db: f64) -> Self {
        if gain_db.abs() < 1e-3 || freq >= sample_rate * 0.49 {
            return Self {
                b0: 1.0,
                ..Self::default()
            };
        }
        let a = 10f64.powf(gain_db / 40.0);
        let w0 = 2.0 * PI * freq / sample_rate;
        let alpha = w0.sin() / (2.0 * q);
        let cos_w0 = w0.cos();
        let a0 = 1.0 + alpha / a;
        Self {
            b0: (1.0 + alpha * a) / a0,
            b1: (-2.0 * cos_w0) / a0,
            b2: (1.0 - alpha * a) / a0,
            a1: (-2.0 * cos_w0) / a0,
            a2: (1.0 - alpha / a) / a0,
            z1: [0.0; 2],
            z2: [0.0; 2],
        }
    }

    fn process(&mut self, ch: usize, x: f64) -> f64 {
        let y = self.b0 * x + self.z1[ch];
        self.z1[ch] = self.b1 * x - self.a1 * y + self.z2[ch];
        self.z2[ch] = self.b2 * x - self.a2 * y;
        y
    }
}

/// 5-band stereo peaking equalizer + ReplayGain normalization + smooth fader.
pub struct DspChain {
    bands: [Biquad; 5],
    eq_active: bool,
    gain: f64,
    fade_total: u64,
    fade_pos: u64,
    fade_in: bool,
}

impl Default for DspChain {
    fn default() -> Self {
        Self::new(48_000, [0.0; 5], 0.0, 0)
    }
}

impl DspChain {
    pub fn new(
        sample_rate: u32,
        band_gains_db: [f64; 5],
        norm_gain_db: f64,
        fade_in_ms: u32,
    ) -> Self {
        let sr = f64::from(sample_rate.max(8_000));
        let eq_active = band_gains_db.iter().any(|g| g.abs() >= 1e-3);
        let bands = std::array::from_fn(|i| {
            Biquad::peaking(
                sr,
                EQ_BAND_FREQS[i],
                1.2,
                band_gains_db[i].clamp(-12.0, 12.0),
            )
        });
        let gain = 10f64.powf(norm_gain_db.clamp(-24.0, 12.0) / 20.0);
        let fade_total = u64::from(fade_in_ms) * u64::from(sample_rate) / 1000;
        Self {
            bands,
            eq_active,
            gain,
            fade_total,
            fade_pos: 0,
            fade_in: fade_total > 0,
        }
    }

    pub fn set_eq(&mut self, sample_rate: u32, band_gains_db: [f64; 5], preamp_db: f64) {
        let sr = f64::from(sample_rate.max(8_000));
        self.eq_active = band_gains_db.iter().any(|g| g.abs() >= 1e-3);
        self.bands = std::array::from_fn(|i| {
            Biquad::peaking(
                sr,
                EQ_BAND_FREQS[i],
                1.2,
                band_gains_db[i].clamp(-12.0, 12.0),
            )
        });
        self.gain = 10f64.powf(preamp_db.clamp(-24.0, 12.0) / 20.0);
    }

    /// Computes ReplayGain linear dB adjustment from Yandex `normalization`
    /// metadata (`integrated_loudness`, `true_peak`, target `-14.0 LUFS`).
    pub fn normalization_db(integrated_loudness: f64, true_peak: f64) -> f64 {
        const TARGET_LUFS: f64 = -14.0;
        let mut db = TARGET_LUFS - integrated_loudness;
        if true_peak > 0.0 {
            let max_db = -20.0 * true_peak.log10();
            db = db.min(max_db);
        }
        db.clamp(-18.0, 6.0)
    }

    /// Processes interleaved stereo `i16` samples in place.
    pub fn process_stereo(&mut self, interleaved: &mut [i16]) {
        let identity_gain = (self.gain - 1.0).abs() < 1e-4;
        if !self.eq_active && identity_gain && !self.fade_in {
            return;
        }
        for frame in interleaved.as_chunks_mut::<2>().0 {
            let fade = if self.fade_in {
                if self.fade_pos >= self.fade_total {
                    self.fade_in = false;
                    1.0
                } else {
                    let t = self.fade_pos as f64 / self.fade_total as f64;
                    self.fade_pos += 1;
                    // Smooth half-cosine ramp
                    0.5 - 0.5 * (PI * t).cos()
                }
            } else {
                1.0
            };
            let g = self.gain * fade;
            for (ch, sample) in frame.iter_mut().enumerate() {
                let mut x = f64::from(*sample) * g;
                if self.eq_active {
                    for b in &mut self.bands {
                        x = b.process(ch, x);
                    }
                }
                *sample = x.round().clamp(f64::from(i16::MIN), f64::from(i16::MAX)) as i16;
            }
        }
    }
}

/// Metadata for a track served by Yandex Music / `audio_play`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TrackItem {
    pub id: String,
    pub url: String,
    #[serde(default)]
    pub alt_urls: Vec<String>,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub subtitle: String,
    #[serde(default)]
    pub format: String,
    #[serde(default)]
    pub encryption_key: Option<String>,
    #[serde(default)]
    pub offset_ms: u64,
    #[serde(default)]
    pub duration_ms: u64,
    #[serde(default)]
    pub integrated_loudness: Option<f64>,
    #[serde(default)]
    pub true_peak: Option<f64>,
}

/// Playback state enum matching `NAlice.NAliceApi.TDeviceState.TAudioPlayer.TPlayerState`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[repr(i32)]
pub enum PlayState {
    Unknown = 0,
    #[default]
    Idle = 1,
    Playing = 2,
    Paused = 3,
    Buffering = 4,
    Stopped = 5,
    Finished = 6,
}

/// In-memory music queue state synchronized with UniProxy `TDeviceState` and Glagol.
#[derive(Debug, Default, Clone)]
pub struct MusicQueue {
    pub state: PlayState,
    pub current: Option<TrackItem>,
    pub next_prefetch: Option<TrackItem>,
    pub history: Vec<TrackItem>,
    pub position_ms: u64,
    pub shuffle: bool,
    pub repeat: String,
    pub speed: f32,
}

impl MusicQueue {
    pub fn set_current(&mut self, track: TrackItem) {
        if let Some(prev) = self.current.take() {
            self.history.push(prev);
            if self.history.len() > 20 {
                self.history.remove(0);
            }
        }
        self.position_ms = track.offset_ms;
        self.current = Some(track);
        self.state = PlayState::Playing;
    }

    pub fn advance_to_prefetch(&mut self) -> Option<TrackItem> {
        let next = self.next_prefetch.take()?;
        self.set_current(next.clone());
        Some(next)
    }

    pub fn to_proto_player(&self) -> AudioPlayer {
        AudioPlayer {
            player_state: Some(self.state as i32),
            offset_ms: Some(self.position_ms.min(i32::MAX as u64) as i32),
            currently_playing: self.current.as_ref().map(|t| CurrentlyPlaying {
                stream_id: Some(t.id.clone()),
            }),
        }
    }

    pub fn to_glagol_json(&self) -> Value {
        let Some(track) = &self.current else {
            return Value::Null;
        };
        serde_json::json!({
            "id": track.id,
            "title": track.title,
            "subtitle": track.subtitle,
            "duration": track.duration_ms as f64 / 1000.0,
            "progress": self.position_ms as f64 / 1000.0,
            "hasNext": self.next_prefetch.is_some(),
            "hasPrev": !self.history.is_empty(),
            "hasPause": self.state == PlayState::Playing,
            "hasPlay": self.state != PlayState::Playing,
            "type": "Track",
        })
    }
}

/// Incoming messages from `wss://ws.api.music.yandex.net/quasar/websocket`.
#[derive(Debug, Clone)]
pub enum MusicWsEvent {
    Connected,
    Disconnected(String),
    Message(Value),
}

/// Persistent WebSocket client for Yandex Music Quasar queue protocol.
#[derive(Clone)]
pub struct MusicWsClient {
    outbound: mpsc::UnboundedSender<String>,
    events: broadcast::Sender<MusicWsEvent>,
}

impl MusicWsClient {
    pub async fn connect(url: &str, oauth_token: &str, device_id: &str) -> Result<Self> {
        let mut req = url
            .into_client_request()
            .context("build Music WS request")?;
        req.headers_mut().insert(
            "Authorization",
            HeaderValue::from_str(&format!("OAuth {oauth_token}"))?,
        );
        req.headers_mut().insert(
            "X-Yandex-Music-Device",
            HeaderValue::from_str(&format!(
                "os=Linux; os_version=1.0; manufacturer=Yandex; model=yandexmicro; clid=; device_id={device_id}"
            ))?,
        );
        let (mut ws, _) = tokio_tungstenite::connect_async(req)
            .await
            .with_context(|| format!("connect {url}"))?;
        let (out_tx, mut out_rx) = mpsc::unbounded_channel::<String>();
        let (ev_tx, _) = broadcast::channel::<MusicWsEvent>(128);
        let loop_ev = ev_tx.clone();

        tokio::spawn(async move {
            let _ = loop_ev.send(MusicWsEvent::Connected);
            let mut ping = tokio::time::interval(PING_EVERY);
            ping.tick().await;
            let reason = loop {
                tokio::select! {
                    cmd = out_rx.recv() => {
                        let Some(text) = cmd else {
                            let _ = ws.close(None).await;
                            break "closed by client".into();
                        };
                        if let Err(err) = ws.send(Message::Text(text.into())).await {
                            break format!("send: {err}");
                        }
                    }
                    msg = ws.next() => match msg {
                        Some(Ok(Message::Text(t))) => {
                            if let Ok(v) = serde_json::from_str::<Value>(&t) {
                                let _ = loop_ev.send(MusicWsEvent::Message(v));
                            }
                        }
                        Some(Ok(Message::Ping(p))) => {
                            if let Err(err) = ws.send(Message::Pong(p)).await {
                                break format!("pong: {err}");
                            }
                        }
                        Some(Ok(Message::Close(_))) => break "server closed".into(),
                        Some(Ok(_)) => {}
                        Some(Err(err)) => break format!("read: {err}"),
                        None => break "eof".into(),
                    },
                    _ = ping.tick() => {
                        if let Err(err) = ws.send(Message::Ping(Vec::new().into())).await {
                            break format!("ping: {err}");
                        }
                    }
                }
            };
            log(format_args!("music ws: disconnected ({reason})"));
            let _ = loop_ev.send(MusicWsEvent::Disconnected(reason));
        });

        Ok(Self {
            outbound: out_tx,
            events: ev_tx,
        })
    }

    pub fn subscribe(&self) -> broadcast::Receiver<MusicWsEvent> {
        self.events.subscribe()
    }

    pub fn send_json(&self, value: &Value) -> Result<()> {
        let text = serde_json::to_string(value)?;
        self.outbound
            .send(text)
            .map_err(|_| anyhow::anyhow!("music ws closed"))
    }

    pub fn send_progress(&self, track_id: &str, played_sec: f64, total_sec: f64) -> Result<()> {
        self.send_json(&serde_json::json!({
            "type": "progress",
            "trackId": track_id,
            "playedSeconds": played_sec,
            "totalLengthSeconds": total_sec,
        }))
    }

    pub fn send_command(&self, action: &str, extra: Value) -> Result<()> {
        let mut obj = match extra {
            Value::Object(m) => m,
            _ => serde_json::Map::new(),
        };
        obj.insert("type".into(), Value::String(action.into()));
        self.send_json(&Value::Object(obj))
    }
}

/// Helper to keep `bail!` available cleanly.
#[allow(dead_code)]
fn _check() -> Result<()> {
    if false {
        bail!("unreachable");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    #[test]
    fn aes128_ctr_roundtrips_across_arbitrary_chunks_and_random_seek() {
        let key = "00112233445566778899aabbccddeeff";
        let plaintext: Vec<u8> = (0..1000).map(|i| (i * 37 % 256) as u8).collect();

        // Encrypt in one shot
        let mut ciphertext = plaintext.clone();
        Aes128Ctr::from_hex_key(key)
            .unwrap()
            .apply_keystream(&mut ciphertext);
        assert_ne!(ciphertext, plaintext);

        // Decrypt in odd-sized chunks via AesCtrReader (verifying unaligned block boundaries)
        let mut reader = AesCtrReader::new(
            io::Cursor::new(&ciphertext),
            Aes128Ctr::from_hex_key(key).unwrap(),
        );
        let mut decrypted = Vec::new();
        let mut buf = [0u8; 13];
        loop {
            let n = reader.read(&mut buf).unwrap();
            if n == 0 {
                break;
            }
            decrypted.extend_from_slice(&buf[..n]);
        }
        assert_eq!(decrypted, plaintext);

        // Random-access decrypt starting at offset 73 (mid-block!)
        let mut slice = ciphertext[73..150].to_vec();
        let mut seeked = Aes128Ctr::from_hex_key(key).unwrap();
        seeked.seek(73);
        seeked.apply_keystream(&mut slice);
        assert_eq!(slice, plaintext[73..150]);
    }

    #[test]
    fn dsp_chain_normalizes_fades_and_applies_5band_eq() {
        // Flat EQ + 0 dB gain + 0 fade is exact identity
        let mut dsp = DspChain::default();
        let orig = vec![1000i16, -1000, 4000, -4000];
        let mut buf = orig.clone();
        dsp.process_stereo(&mut buf);
        assert_eq!(buf, orig);

        // Fade-in starts at 0 and reaches full scale
        let mut fading = DspChain::new(48_000, [0.0; 5], 0.0, 10);
        let mut tone = vec![10_000i16; 960 * 2]; // 20 ms stereo
        fading.process_stereo(&mut tone);
        assert_eq!(tone[0], 0);
        assert!(tone[tone.len() - 1] >= 9_990);

        // ReplayGain calculation clamps safely
        let db = DspChain::normalization_db(-8.0, 0.9);
        assert!((db - (-6.0)).abs() < 0.01, "{db}");

        // 5-band boost changes energy on a 230 Hz tone
        let mut eq = DspChain::new(48_000, [0.0, 6.0, 0.0, 0.0, 0.0], 0.0, 0);
        let mut sine: Vec<i16> = (0..4800)
            .flat_map(|i| {
                let s = ((2.0 * PI * 230.0 * i as f64 / 48_000.0).sin() * 4000.0) as i16;
                [s, s]
            })
            .collect();
        eq.process_stereo(&mut sine);
        let peak = sine[2000..].iter().map(|s| s.unsigned_abs()).max().unwrap();
        assert!(peak > 6000, "230 Hz boosted: peak={peak}");
    }

    #[tokio::test]
    async fn music_ws_exchanges_auth_headers_and_queue_messages() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_hdr_async(
                tcp,
                |req: &tokio_tungstenite::tungstenite::handshake::server::Request, resp| {
                    assert_eq!(req.headers()["authorization"], "OAuth music-tok");
                    assert!(
                        req.headers()["x-yandex-music-device"]
                            .to_str()
                            .unwrap()
                            .contains("L00TEST0000001")
                    );
                    Ok(resp)
                },
            )
            .await
            .unwrap();

            let Message::Text(cmd) = ws.next().await.unwrap().unwrap() else {
                panic!()
            };
            let v: Value = serde_json::from_str(&cmd).unwrap();
            assert_eq!(v["type"], "progress");
            assert_eq!(v["trackId"], "tr-99");

            ws.send(Message::Text(
                serde_json::json!({"type": "nextTrack", "trackId": "tr-100"})
                    .to_string()
                    .into(),
            ))
            .await
            .unwrap();
        });

        let client = MusicWsClient::connect(
            &format!("ws://{addr}/quasar/websocket"),
            "music-tok",
            "L00TEST0000001",
        )
        .await
        .unwrap();
        let mut events = client.subscribe();
        client.send_progress("tr-99", 12.5, 180.0).unwrap();

        loop {
            if let MusicWsEvent::Message(v) = events.recv().await.unwrap() {
                assert_eq!(v["trackId"], "tr-100");
                break;
            }
        }
        server.await.unwrap();
    }
}
