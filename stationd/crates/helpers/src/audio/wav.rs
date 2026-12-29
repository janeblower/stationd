//! WAV files, and the raw samples inside them and in other answers.

use super::AudioError;

fn bad(why: impl std::fmt::Display) -> AudioError {
    AudioError::Format(why.to_string())
}

/// A 16-bit mono WAV file.
pub fn write(pcm: &[i16], rate: u32) -> Vec<u8> {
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

/// The rate and the audio of a WAV file: integer or float PCM, any channel
/// count.
pub fn read(bytes: &[u8]) -> Result<(u32, Vec<i16>), AudioError> {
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
            return Ok((rate, to_mono(data, sample, channels)));
        }
        let skip = (len + (len & 1)).min(body.len());
        rest = &body[skip..];
    }
    Err(bad("WAV without data"))
}

pub fn pcm_bytes(pcm: &[i16]) -> impl Iterator<Item = u8> + '_ {
    pcm.iter().flat_map(|s| s.to_le_bytes())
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wav_roundtrips() {
        let pcm = vec![0, 1000, -1000, i16::MAX];
        assert_eq!(read(&write(&pcm, 22_050)).unwrap(), (22_050, pcm));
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
        assert_eq!(read(&wav).unwrap(), (16_000, vec![16_383, -16_383]));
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
}
