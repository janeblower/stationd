//! Audio between the cascade's formats and what speech engines take and give.

use std::io::Cursor;

use serde::{Deserialize, Serialize};

use crate::audio::{AudioError, Decoder, OPUS_RATE, resample};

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

/// A 16-bit mono WAV file.
pub fn wav(pcm: &[i16], rate: u32) -> Vec<u8> {
    let data_len = u32::try_from(pcm.len() * 2).unwrap_or(u32::MAX);
    let mut out = Vec::with_capacity(44 + pcm.len() * 2);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&data_len.saturating_add(36).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&rate.saturating_mul(2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    out.extend(pcm_bytes(pcm));
    out
}

pub fn pcm_bytes(pcm: &[i16]) -> impl Iterator<Item = u8> + '_ {
    pcm.iter().flat_map(|s| s.to_le_bytes())
}

/// Samples in `[-1, 1]` as little-endian 32-bit floats, as sherpa-onnx takes them.
pub fn float_bytes(pcm: &[i16]) -> Vec<u8> {
    pcm.iter()
        .flat_map(|s| (f32::from(*s) / 32_768.0).to_le_bytes())
        .collect()
}

/// Sample encodings engines answer with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sample {
    U8,
    I16,
    I24,
    I32,
    F32,
}

impl Sample {
    pub fn from_width(width: u64) -> Result<Self, AudioError> {
        match width {
            1 => Ok(Self::U8),
            2 => Ok(Self::I16),
            3 => Ok(Self::I24),
            4 => Ok(Self::I32),
            _ => Err(bad(format!("unsupported sample width {width}"))),
        }
    }

    fn width(self) -> usize {
        match self {
            Self::U8 => 1,
            Self::I16 => 2,
            Self::I24 => 3,
            Self::I32 | Self::F32 => 4,
        }
    }

    fn decode(self, b: &[u8]) -> i32 {
        match (self, b) {
            (Self::U8, [x]) => (i32::from(*x) - 128) << 8,
            (Self::I16, [a, b]) => i32::from(i16::from_le_bytes([*a, *b])),
            (Self::I24, [a, b, c]) => i32::from_le_bytes([0, *a, *b, *c]) >> 16,
            (Self::I32, [a, b, c, d]) => i32::from_le_bytes([*a, *b, *c, *d]) >> 16,
            (Self::F32, [a, b, c, d]) => (f32::from_le_bytes([*a, *b, *c, *d]) * 32_767.0) as i32,
            _ => 0,
        }
    }
}

/// Interleaved frames as 16-bit mono, channels averaged; a trailing
/// partial frame is dropped.
pub fn to_mono(bytes: &[u8], sample: Sample, channels: usize) -> Vec<i16> {
    let frame = sample.width() * channels.max(1);
    bytes
        .chunks_exact(frame)
        .map(|f| {
            let sum: i32 = f
                .chunks_exact(sample.width())
                .map(|s| sample.decode(s))
                .sum();
            let mean = sum / i32::try_from(channels.max(1)).unwrap_or(1);
            mean.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16
        })
        .collect()
}

/// The audio of a WAV file: integer or float PCM, any channel count.
pub fn parse_wav(bytes: &[u8]) -> Result<Speech, AudioError> {
    if bytes.len() < 12 || &bytes[..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err(bad("audio is not WAV"));
    }
    let mut rest = &bytes[12..];
    let mut format = None;
    while rest.len() >= 8 {
        let id = &rest[..4];
        let size = u32::from_le_bytes([rest[4], rest[5], rest[6], rest[7]]);
        let body = &rest[8..];
        // Streamed WAV leaves the data size at 0 or the maximum.
        let len = usize::try_from(size).map_or(body.len(), |n| n.min(body.len()));
        if id == b"fmt " && len >= 16 {
            let tag = u16::from_le_bytes([body[0], body[1]]);
            let channels = usize::from(u16::from_le_bytes([body[2], body[3]]));
            let rate = u32::from_le_bytes([body[4], body[5], body[6], body[7]]);
            let bits = u16::from_le_bytes([body[14], body[15]]);
            // WAVE_FORMAT_EXTENSIBLE keeps the real tag in its sub-format.
            let tag = if tag == 0xfffe && len >= 26 {
                u16::from_le_bytes([body[24], body[25]])
            } else {
                tag
            };
            let sample = match (tag, bits) {
                (3, 32) => Sample::F32,
                (1, b) => Sample::from_width(u64::from(b / 8))?,
                _ => return Err(bad(format!("unsupported WAV format {tag}/{bits} bit"))),
            };
            format = Some((sample, channels, rate));
        } else if id == b"data" {
            let (sample, channels, rate) = format.ok_or_else(|| bad("WAV data before fmt"))?;
            let data = if size == 0 { body } else { &body[..len] };
            if rate == 0 {
                return Err(bad("WAV rate is 0"));
            }
            return Ok(Speech {
                pcm: to_mono(data, sample, channels),
                rate,
            });
        }
        let skip = (len + (len & 1)).min(body.len());
        rest = &body[skip..];
    }
    Err(bad("WAV without data"))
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
    fn wav_roundtrips() {
        let pcm = vec![0, 1000, -1000, i16::MAX];
        let speech = parse_wav(&wav(&pcm, 22_050)).unwrap();
        assert_eq!((speech.pcm, speech.rate), (pcm, 22_050));
    }

    #[test]
    fn float_stereo_wav_is_mixed_down() {
        let mut wav = b"RIFF\0\0\0\0WAVEfmt ".to_vec();
        wav.extend(16u32.to_le_bytes());
        wav.extend(3u16.to_le_bytes());
        wav.extend(2u16.to_le_bytes());
        wav.extend(16_000u32.to_le_bytes());
        wav.extend(128_000u32.to_le_bytes());
        wav.extend(8u16.to_le_bytes());
        wav.extend(32u16.to_le_bytes());
        wav.extend(b"LIST");
        wav.extend(3u32.to_le_bytes());
        wav.extend([0, 0, 0, 0]);
        wav.extend(b"data");
        wav.extend(u32::MAX.to_le_bytes());
        for s in [0.5f32, 0.5, -1.0, 0.0] {
            wav.extend(s.to_le_bytes());
        }
        let speech = parse_wav(&wav).unwrap();
        assert_eq!(speech.rate, 16_000);
        assert_eq!(speech.pcm, [16_383, -16_383]);
    }

    #[test]
    fn mono_conversion_handles_widths() {
        assert_eq!(to_mono(&[0x80, 0xff], Sample::U8, 1), [0, 127 << 8]);
        assert_eq!(
            to_mono(&[0, 0, 0x40, 0, 0, 0xc0], Sample::I24, 1),
            [0x4000, -0x4000]
        );
        assert_eq!(to_mono(&[1, 0, 3, 0, 9], Sample::I16, 2), [2]);
    }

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
