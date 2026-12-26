//! The microphone stream of yio_audio (:9850) and the last seconds of it.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use prost::Message;

use super::frame::{self, Envelope};

pub const SAMPLE_RATE: u32 = 16_000;
/// The channel with echo cancellation and gain; on Station Midi it is
/// `vqe_gain` (from `request_all` or `vqe-capture`), on Station Lite stock
/// maind also serves `vqe_0`.
const CHANNEL: &str = "vqe_gain";
const FALLBACK_CHANNEL: &str = "vqe_0";
const TYPE_IO_CHANNEL_REQUEST: i32 = 159;
const TYPE_IO_AUDIO_CHANNELS_DATA: i32 = 158;
/// Blocks come every 32 ms; a longer pause (the mute button, a maind
/// restart) means the kept audio no longer ends now.
const MAX_GAP: Duration = Duration::from_millis(200);
pub const KEEP: Duration = Duration::from_secs(2);

/// `IOChannelRequest{request_all: {}}`.
pub fn subscribe() -> Vec<u8> {
    frame::encode(TYPE_IO_CHANNEL_REQUEST, &[0x12, 0x00])
}

#[derive(Clone, PartialEq, Message)]
struct ChannelsData {
    #[prost(message, repeated, tag = "1")]
    channels: Vec<ChannelData>,
}

#[derive(Clone, PartialEq, Message)]
struct ChannelData {
    #[prost(int32, tag = "1")]
    kind: i32,
    #[prost(string, tag = "2")]
    name: String,
    #[prost(bytes = "vec", tag = "3")]
    data: Vec<u8>,
    #[prost(int32, tag = "7")]
    sample_rate: i32,
    #[prost(int32, tag = "8")]
    format: i32,
}

/// `vqe_gain` among the outputs of the speaker's library.
const KIND_VQE_GAIN: i32 = 9;
const FORMAT_S16: i32 = 1;

/// A frame with one block of [`CHANNEL`], as vqe-capture sends it.
pub fn block(samples: &[i16]) -> Vec<u8> {
    let data = ChannelsData {
        channels: vec![ChannelData {
            kind: KIND_VQE_GAIN,
            name: CHANNEL.into(),
            data: samples.iter().flat_map(|s| s.to_le_bytes()).collect(),
            sample_rate: SAMPLE_RATE as i32,
            format: FORMAT_S16,
        }],
    };
    frame::encode(TYPE_IO_AUDIO_CHANNELS_DATA, &data.encode_to_vec())
}

/// The `vqe_gain` samples of one block; `None` for frames without audio.
pub fn samples(env: &Envelope) -> Result<Option<Vec<i16>>, String> {
    if env.kind != TYPE_IO_AUDIO_CHANNELS_DATA {
        return Ok(None);
    }
    let data = ChannelsData::decode(env.payload.as_slice()).map_err(|err| err.to_string())?;
    let Some(ch) = data
        .channels
        .iter()
        .find(|c| c.name == CHANNEL)
        .or_else(|| data.channels.iter().find(|c| c.name == FALLBACK_CHANNEL))
    else {
        return Ok(None);
    };
    if ch.sample_rate != SAMPLE_RATE as i32 {
        return Err(format!("{} at {} Hz", ch.name, ch.sample_rate));
    }
    Ok(Some(
        ch.data
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&b| i16::from_le_bytes(b))
            .collect(),
    ))
}

/// The last [`KEEP`] of the stream, 16 kHz mono.
#[derive(Debug, Default)]
pub struct Ring {
    samples: VecDeque<i16>,
    last: Option<Instant>,
}

impl Ring {
    /// Appends a block that arrived at `now`; true when a gap dropped the
    /// audio kept before it.
    pub fn push(&mut self, block: &[i16], now: Instant) -> bool {
        let gap = self.last.is_some_and(|t| now - t > MAX_GAP);
        if gap {
            self.samples.clear();
        }
        self.samples.extend(block);
        let keep = samples_in(KEEP);
        if self.samples.len() > keep {
            self.samples.drain(..self.samples.len() - keep);
        }
        self.last = Some(now);
        gap
    }

    pub fn clear(&mut self) {
        self.samples.clear();
        self.last = None;
    }

    /// How much audio up to `now` is kept; none if the stream has stalled.
    pub fn available(&self, now: Instant) -> Duration {
        match self.last {
            Some(t) if now.saturating_duration_since(t) <= MAX_GAP => {
                Duration::from_secs_f64(self.samples.len() as f64 / SAMPLE_RATE as f64)
            }
            _ => Duration::ZERO,
        }
    }

    /// The last `span` of kept audio, or all of it if less is kept.
    pub fn tail(&self, span: Duration) -> Vec<i16> {
        let n = samples_in(span).min(self.samples.len());
        self.samples
            .range(self.samples.len() - n..)
            .copied()
            .collect()
    }
}

fn samples_in(span: Duration) -> usize {
    (span.as_millis() as usize) * SAMPLE_RATE as usize / 1000
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subscribes_to_all_channels() {
        assert_eq!(
            subscribe(),
            hex::decode("09000000e20f021200e80f9f01").unwrap()
        );
    }

    #[tokio::test]
    async fn picks_vqe_gain_from_a_block() {
        // One request_all block: 12 channels of a real capture, 1 s in.
        let mut data: &[u8] = include_bytes!("fixtures/audio_all.bin");
        let env = frame::read(&mut data).await.unwrap().unwrap();
        let got = samples(&env).unwrap().unwrap();
        assert_eq!(got.len(), 512);
        assert_eq!((&got[..4], got[511]), (&[14, 50, 18, 2][..], -20));
    }

    #[tokio::test]
    async fn reads_vqe_capture() {
        // vqe-capture's block 1 s into a recording, served instead of maind.
        let mut data: &[u8] = include_bytes!("fixtures/vqe_capture.bin");
        let env = frame::read(&mut data).await.unwrap().unwrap();
        let got = samples(&env).unwrap().unwrap();
        assert_eq!(got.len(), 512);
        assert_eq!((&got[..4], got[511]), (&[84, -18, 3, 36][..], 12));
        assert!(data.is_empty());
        assert_eq!(block(&got), include_bytes!("fixtures/vqe_capture.bin"));
    }

    #[test]
    fn skips_frames_without_audio() {
        let info = frame::encode(233, &[0x0a, 0x01, b'y']);
        let env = Envelope::decode(&info[4..]).unwrap();
        assert_eq!(samples(&env), Ok(None));
    }

    #[test]
    fn keeps_two_seconds() {
        let mut ring = Ring::default();
        let t = Instant::now();
        for i in 0..100u32 {
            let block = [i as i16; 512];
            assert!(!ring.push(&block, t + Duration::from_millis(32 * i as u64)));
        }
        let now = t + Duration::from_millis(32 * 99);
        assert_eq!(ring.available(now), KEEP);
        let tail = ring.tail(Duration::from_millis(64));
        assert_eq!(tail.len(), 1024);
        assert!(tail[..512].iter().all(|&s| s == 98) && tail[512..].iter().all(|&s| s == 99));
        assert_eq!(ring.tail(Duration::from_secs(5)).len(), 32_000);
        assert_eq!(ring.available(now + Duration::from_secs(1)), Duration::ZERO);
    }

    #[test]
    fn a_gap_drops_the_old_audio() {
        let mut ring = Ring::default();
        let t = Instant::now();
        ring.push(&[1; 512], t);
        assert!(ring.push(&[2; 512], t + Duration::from_millis(500)));
        assert_eq!(ring.tail(Duration::from_secs(2)), vec![2; 512]);
    }
}
