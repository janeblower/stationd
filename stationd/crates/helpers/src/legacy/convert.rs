//! Audio between the cascade's formats and what speech engines take and give.

use std::io::Cursor;

use serde::{Deserialize, Serialize};

pub use crate::audio::wav::write as wav;
use crate::audio::{AudioError, Decoder, OPUS_RATE, resample};
pub use crate::audio::{Sample, pcm_bytes, to_mono};

/// The rate recognizers are trained for.
pub const STT_RATE: u32 = 16_000;
/// Ogg packets before the audio: OpusHead and OpusTags.
const OPUS_HEADERS: usize = 2;

/// 16-bit mono PCM produced by a speech model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Speech {
    pub pcm: Vec<i16>,
    pub rate: u32,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioFormat {
    /// 16-bit PCM or 32-bit float WAV.
    #[default]
    Wav,
    /// Raw 16-bit mono PCM at the route's `pcm_rate`.
    Pcm,
    OggOpus,
}

fn bad(why: impl std::fmt::Display) -> AudioError {
    AudioError::Format(why.to_string())
}

/// An Ogg/Opus utterance as 16-bit mono PCM at `rate`.
pub fn ogg_to_pcm(ogg: &[u8], rate: u32) -> Result<Vec<i16>, AudioError> {
    let mut reader = ogg::PacketReader::new(Cursor::new(ogg));
    let mut decoder = Decoder::new().map_err(|e| bad(format!("opus decoder: {e}")))?;
    let mut pcm = Vec::new();
    let mut seen = 0;
    while let Some(packet) = reader
        .read_packet()
        .map_err(|e| bad(format!("utterance is not Ogg: {e}")))?
    {
        seen += 1;
        if seen > OPUS_HEADERS {
            let frame = decoder
                .decode(&packet.data)
                .map_err(|e| bad(format!("utterance: {e}")))?;
            pcm.extend(frame);
        }
    }
    Ok(resample(&pcm, OPUS_RATE, rate))
}

pub fn parse_wav(bytes: &[u8]) -> Result<Speech, AudioError> {
    crate::audio::wav::read(bytes).map(|(rate, pcm)| Speech { pcm, rate })
}

/// Samples in `[-1, 1]` as little-endian 32-bit floats, as sherpa-onnx takes them.
pub fn float_bytes(pcm: &[i16]) -> Vec<u8> {
    pcm.iter()
        .flat_map(|s| (f32::from(*s) / 32_768.0).to_le_bytes())
        .collect()
}

/// Audio an engine returned, in the `format` it was declared to have.
pub fn decode(bytes: &[u8], format: AudioFormat, pcm_rate: u32) -> Result<Speech, AudioError> {
    let speech = match format {
        AudioFormat::Wav => parse_wav(bytes)?,
        AudioFormat::Pcm => Speech {
            pcm: to_mono(bytes, Sample::I16, 1),
            rate: pcm_rate,
        },
        AudioFormat::OggOpus => Speech {
            pcm: ogg_to_pcm(bytes, OPUS_RATE)?,
            rate: OPUS_RATE,
        },
    };
    if speech.pcm.is_empty() {
        return Err(bad("empty audio"));
    }
    Ok(speech)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::encode_ogg_opus;

    #[test]
    fn ogg_opus_decodes_to_the_asked_rate() {
        let tone: Vec<i16> = (0..24_000)
            .map(|i| ((f64::from(i) * 0.05).sin() * 8_000.0) as i16)
            .collect();
        let ogg = encode_ogg_opus(&tone, 24_000, 1).unwrap();
        let pcm = ogg_to_pcm(&ogg, STT_RATE).unwrap();
        assert!((15_000..17_500).contains(&pcm.len()), "{}", pcm.len());
        assert!(pcm.iter().any(|s| s.unsigned_abs() > 2_000));
        assert!(ogg_to_pcm(b"nope", STT_RATE).is_err());
    }

    #[test]
    fn declared_formats_decode() {
        let pcm = decode(&[1, 0, 2, 0], AudioFormat::Pcm, 8_000).unwrap();
        assert_eq!((pcm.pcm, pcm.rate), (vec![1, 2], 8_000));
        assert!(decode(b"ID3...", AudioFormat::Wav, 8_000).is_err());
        assert!(decode(&[], AudioFormat::Pcm, 8_000).is_err());
    }
}
