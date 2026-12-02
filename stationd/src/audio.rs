//! Speech audio conversion: PCM → Ogg/Opus, the only format aliced plays from
//! a TTS stream.

use std::ptr::NonNull;

use ogg::{PacketWriteEndInfo, PacketWriter};
use unsafe_libopus::{
    OPUS_APPLICATION_VOIP, OPUS_GET_LOOKAHEAD_REQUEST, OPUS_OK, OPUS_SET_BITRATE_REQUEST,
    OPUS_SET_SIGNAL_REQUEST, OPUS_SIGNAL_VOICE, OpusDecoder, OpusEncoder, opus_decode,
    opus_decoder_create, opus_decoder_destroy, opus_encode, opus_encoder_create, opus_encoder_ctl,
    opus_encoder_destroy,
};

/// Opus works on 48 kHz internally; Ogg granule positions are always in 48 kHz samples.
pub const OPUS_RATE: u32 = 48_000;
/// 20 ms frames.
pub const FRAME_SAMPLES: usize = 960;
const BITRATE: i32 = 32_000;
const MAX_PACKET: usize = 4_000;
const VENDOR: &[u8] = b"stationd";

#[derive(Debug, thiserror::Error)]
pub enum AudioError {
    #[error("opus error {0}")]
    Opus(i32),
    #[error("ogg write failed: {0}")]
    Ogg(#[from] std::io::Error),
}

/// Mono Opus encoder at 48 kHz.
pub struct Encoder(NonNull<OpusEncoder>);

// SAFETY: the encoder state is plain heap memory owned exclusively by this handle;
// libopus keeps no thread-local or global references to it.
unsafe impl Send for Encoder {}

impl Encoder {
    pub fn new() -> Result<Self, AudioError> {
        let mut err = 0;
        // SAFETY: valid rate/channels/application; `err` outlives the call.
        let raw =
            unsafe { opus_encoder_create(OPUS_RATE as i32, 1, OPUS_APPLICATION_VOIP, &mut err) };
        let enc = NonNull::new(raw).ok_or(AudioError::Opus(err))?;
        let enc = Self(enc);
        enc.ctl(OPUS_SET_BITRATE_REQUEST, BITRATE)?;
        enc.ctl(OPUS_SET_SIGNAL_REQUEST, OPUS_SIGNAL_VOICE)?;
        Ok(enc)
    }

    fn ctl(&self, request: i32, value: i32) -> Result<(), AudioError> {
        // SAFETY: the pointer is a live encoder; request takes one i32 argument.
        let rc = unsafe { opus_encoder_ctl!(self.0.as_ptr(), request, value) };
        if rc == OPUS_OK {
            Ok(())
        } else {
            Err(AudioError::Opus(rc))
        }
    }

    /// Samples the decoder must drop from the start (Ogg Opus pre-skip).
    pub fn lookahead(&self) -> Result<u16, AudioError> {
        let mut value = 0i32;
        // SAFETY: live encoder; the request writes one i32 through the reference.
        let rc =
            unsafe { opus_encoder_ctl!(self.0.as_ptr(), OPUS_GET_LOOKAHEAD_REQUEST, &mut value) };
        if rc != OPUS_OK {
            return Err(AudioError::Opus(rc));
        }
        u16::try_from(value).map_err(|_| AudioError::Opus(value))
    }

    pub fn encode(&mut self, frame: &[i16; FRAME_SAMPLES]) -> Result<Vec<u8>, AudioError> {
        let mut out = vec![0u8; MAX_PACKET];
        // SAFETY: `frame` holds FRAME_SAMPLES mono samples and `out` has MAX_PACKET bytes.
        let len = unsafe {
            opus_encode(
                self.0.as_ptr(),
                frame.as_ptr(),
                FRAME_SAMPLES as i32,
                out.as_mut_ptr(),
                MAX_PACKET as i32,
            )
        };
        let len = usize::try_from(len).map_err(|_| AudioError::Opus(len))?;
        out.truncate(len);
        Ok(out)
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        // SAFETY: created by opus_encoder_create and destroyed exactly once.
        unsafe { opus_encoder_destroy(self.0.as_ptr()) }
    }
}

/// Mono Opus decoder at 48 kHz.
pub struct Decoder(NonNull<OpusDecoder>);

// SAFETY: same ownership argument as for `Encoder`.
unsafe impl Send for Decoder {}

impl Decoder {
    pub fn new() -> Result<Self, AudioError> {
        let mut err = 0;
        // SAFETY: valid rate/channels; `err` outlives the call.
        let raw = unsafe { opus_decoder_create(OPUS_RATE as i32, 1, &mut err) };
        NonNull::new(raw).map(Self).ok_or(AudioError::Opus(err))
    }

    /// Decodes one packet into 48 kHz mono samples.
    pub fn decode(&mut self, packet: &[u8]) -> Result<Vec<i16>, AudioError> {
        // 120 ms is the longest Opus packet.
        let max = OPUS_RATE as usize * 120 / 1000;
        let mut pcm = vec![0i16; max];
        let len = i32::try_from(packet.len()).map_err(|_| AudioError::Opus(-1))?;
        // SAFETY: `packet` has `len` bytes; `pcm` has room for `max` samples.
        let n = unsafe {
            opus_decode(
                self.0.as_ptr(),
                packet.as_ptr(),
                len,
                pcm.as_mut_ptr(),
                max as i32,
                0,
            )
        };
        let n = usize::try_from(n).map_err(|_| AudioError::Opus(n))?;
        pcm.truncate(n);
        Ok(pcm)
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: created by opus_decoder_create and destroyed exactly once.
        unsafe { opus_decoder_destroy(self.0.as_ptr()) }
    }
}

/// Linear-interpolation resampler, adequate for speech.
pub fn resample(input: &[i16], from: u32, to: u32) -> Vec<i16> {
    if from == to || input.is_empty() {
        return input.to_vec();
    }
    let out_len = (input.len() as u64 * u64::from(to) / u64::from(from)) as usize;
    let step = f64::from(from) / f64::from(to);
    (0..out_len)
        .map(|i| {
            let pos = i as f64 * step;
            let idx = pos as usize;
            let frac = pos - idx as f64;
            let a = f64::from(input[idx]);
            let b = f64::from(*input.get(idx + 1).unwrap_or(&input[idx]));
            (a + (b - a) * frac).round() as i16
        })
        .collect()
}

/// Converts little-endian 16-bit PCM bytes to samples; a trailing odd byte is dropped.
pub fn pcm_from_le_bytes(bytes: &[u8]) -> Vec<i16> {
    bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|b| i16::from_le_bytes(*b))
        .collect()
}

/// Encodes mono PCM at `rate` into a complete Ogg/Opus stream.
pub fn encode_ogg_opus(pcm: &[i16], rate: u32, serial: u32) -> Result<Vec<u8>, AudioError> {
    let samples = resample(pcm, rate, OPUS_RATE);
    let mut encoder = Encoder::new()?;
    let pre_skip = encoder.lookahead()?;
    let mut writer = PacketWriter::new(Vec::new());
    writer.write_packet(opus_head(pre_skip), serial, PacketWriteEndInfo::EndPage, 0)?;
    writer.write_packet(opus_tags(), serial, PacketWriteEndInfo::EndPage, 0)?;

    let frames = samples.len().div_ceil(FRAME_SAMPLES).max(1);
    let mut frame = [0i16; FRAME_SAMPLES];
    for i in 0..frames {
        let chunk = samples
            .get(i * FRAME_SAMPLES..)
            .map(|rest| &rest[..rest.len().min(FRAME_SAMPLES)])
            .unwrap_or_default();
        frame.fill(0);
        frame[..chunk.len()].copy_from_slice(chunk);
        let packet = encoder.encode(&frame)?;
        let last = i + 1 == frames;
        let granule = if last {
            u64::from(pre_skip) + samples.len() as u64
        } else {
            u64::from(pre_skip) + ((i + 1) * FRAME_SAMPLES) as u64
        };
        let info = if last {
            PacketWriteEndInfo::EndStream
        } else {
            PacketWriteEndInfo::NormalPacket
        };
        writer.write_packet(packet, serial, info, granule)?;
    }
    Ok(writer.into_inner())
}

fn opus_head(pre_skip: u16) -> Vec<u8> {
    let mut head = b"OpusHead".to_vec();
    head.push(1);
    head.push(1);
    head.extend_from_slice(&pre_skip.to_le_bytes());
    head.extend_from_slice(&OPUS_RATE.to_le_bytes());
    head.extend_from_slice(&0i16.to_le_bytes());
    head.push(0);
    head
}

fn opus_tags() -> Vec<u8> {
    let mut tags = b"OpusTags".to_vec();
    tags.extend_from_slice(&(VENDOR.len() as u32).to_le_bytes());
    tags.extend_from_slice(VENDOR);
    tags.extend_from_slice(&0u32.to_le_bytes());
    tags
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn sine(rate: u32, freq: f64, seconds: f64) -> Vec<i16> {
        let n = (f64::from(rate) * seconds) as usize;
        (0..n)
            .map(|i| {
                let t = i as f64 / f64::from(rate);
                ((2.0 * std::f64::consts::PI * freq * t).sin() * 8000.0) as i16
            })
            .collect()
    }

    fn packets(ogg: &[u8]) -> Vec<ogg::Packet> {
        let mut reader = ogg::PacketReader::new(Cursor::new(ogg));
        std::iter::from_fn(|| reader.read_packet().unwrap()).collect()
    }

    fn rms(x: &[i16]) -> f64 {
        (x.iter().map(|&s| f64::from(s).powi(2)).sum::<f64>() / x.len() as f64).sqrt()
    }

    #[test]
    fn resample_scales_length_and_keeps_level() {
        let input = sine(44_100, 300.0, 1.0);
        let out = resample(&input, 44_100, 48_000);
        assert_eq!(out.len(), 48_000);
        assert!((rms(&out) - rms(&input)).abs() < rms(&input) * 0.02);
        assert_eq!(resample(&input, 48_000, 48_000), input);
        assert!(resample(&[], 44_100, 48_000).is_empty());
    }

    #[test]
    fn pcm_bytes_are_little_endian() {
        assert_eq!(pcm_from_le_bytes(&[0x01, 0x00, 0xff, 0xff, 0x07]), [1, -1]);
    }

    #[test]
    fn ogg_stream_has_opus_headers_and_final_granule() {
        let pcm = sine(44_100, 440.0, 0.5);
        let ogg = encode_ogg_opus(&pcm, 44_100, 7).unwrap();
        let pkts = packets(&ogg);
        assert!(pkts[0].data.starts_with(b"OpusHead"));
        assert!(pkts[0].first_in_stream());
        assert!(pkts[1].data.starts_with(b"OpusTags"));
        let last = pkts.last().unwrap();
        assert!(last.last_in_stream());
        let pre_skip = u64::from(u16::from_le_bytes([pkts[0].data[10], pkts[0].data[11]]));
        assert_eq!(last.absgp_page(), pre_skip + 24_000);
        assert_eq!(pkts.len() - 2, 24_000usize.div_ceil(FRAME_SAMPLES));
    }

    #[test]
    fn encoded_audio_decodes_back_to_similar_signal() {
        let pcm = sine(48_000, 440.0, 1.0);
        let ogg = encode_ogg_opus(&pcm, 48_000, 1).unwrap();
        let mut decoder = Decoder::new().unwrap();
        let decoded: Vec<i16> = packets(&ogg)[2..]
            .iter()
            .flat_map(|p| decoder.decode(&p.data).unwrap())
            .collect();
        assert_eq!(
            decoded.len(),
            48_000usize.div_ceil(FRAME_SAMPLES) * FRAME_SAMPLES
        );
        let steady = &decoded[4_800..43_200];
        assert!(
            (rms(steady) - rms(&pcm)).abs() < rms(&pcm) * 0.25,
            "{}",
            rms(steady)
        );
    }

    #[test]
    fn empty_input_still_produces_a_valid_stream() {
        let pkts = packets(&encode_ogg_opus(&[], 44_100, 3).unwrap());
        assert_eq!(pkts.len(), 3);
        assert!(pkts[2].last_in_stream());
    }
}
