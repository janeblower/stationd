//! Ogg/Opus to PCM as the bytes arrive.

use super::{AudioError, Decoder};

const PAGE_HEADER: usize = 27;
/// A shorter segment ends its packet.
const FULL_SEGMENT: u8 = 255;

/// Takes an Ogg/Opus stream in pieces of any size and gives 48 kHz mono.
/// Checksums are not checked: a damaged packet costs only itself.
#[derive(Default)]
pub struct OggReader {
    pending: Vec<u8>,
    packet: Vec<u8>,
    decoder: Option<Decoder>,
    /// Samples the encoder put before the sound.
    skip: usize,
}

impl OggReader {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds bytes and returns the sound they completed.
    pub fn push(&mut self, bytes: &[u8]) -> Result<Vec<i16>, AudioError> {
        self.pending.extend_from_slice(bytes);
        let mut pcm = Vec::new();
        for packet in self.packets()? {
            if packet.starts_with(b"OpusHead") {
                self.skip = packet
                    .get(10..12)
                    .map_or(0, |b| usize::from(u16::from_le_bytes([b[0], b[1]])));
                self.decoder = Some(Decoder::new()?);
            } else if !packet.starts_with(b"OpusTags")
                && let Some(decoder) = &mut self.decoder
                && let Ok(mut samples) = decoder.decode(&packet)
            {
                let drop = self.skip.min(samples.len());
                samples.drain(..drop);
                self.skip -= drop;
                pcm.append(&mut samples);
            }
        }
        Ok(pcm)
    }

    /// The packets whose last page has come whole.
    fn packets(&mut self) -> Result<Vec<Vec<u8>>, AudioError> {
        let mut packets = Vec::new();
        let mut at = 0;
        while let Some(page) = self.pending.get(at..).filter(|p| p.len() >= PAGE_HEADER) {
            if !page.starts_with(b"OggS") {
                return Err(AudioError::Format("not an Ogg stream".into()));
            }
            let start = PAGE_HEADER + usize::from(page[PAGE_HEADER - 1]);
            let Some(lacing) = page.get(PAGE_HEADER..start) else {
                break;
            };
            let size = start + lacing.iter().map(|&l| usize::from(l)).sum::<usize>();
            let Some(mut body) = page.get(start..size) else {
                break;
            };
            for &len in lacing {
                let (segment, rest) = body.split_at(usize::from(len));
                self.packet.extend_from_slice(segment);
                body = rest;
                if len < FULL_SEGMENT {
                    packets.push(std::mem::take(&mut self.packet));
                }
            }
            at += size;
        }
        self.pending.drain(..at);
        Ok(packets)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::{FRAME_SAMPLES, encode_ogg_opus};

    fn tone() -> Vec<i16> {
        (0..24_000)
            .map(|i| ((f64::from(i) * 0.05).sin() * 8_000.0) as i16)
            .collect()
    }

    #[test]
    fn pieces_of_any_size_give_the_same_sound() {
        let ogg = encode_ogg_opus(&tone(), 48_000, 1).unwrap();
        let whole = OggReader::new().push(&ogg).unwrap();
        assert!((23_000..25_000).contains(&whole.len()), "{}", whole.len());
        assert!(whole.iter().any(|s| s.unsigned_abs() > 4_000));
        for size in [1, 100, 4_096] {
            let mut reader = OggReader::new();
            let pcm: Vec<i16> = ogg
                .chunks(size)
                .flat_map(|c| reader.push(c).unwrap())
                .collect();
            assert_eq!(pcm, whole, "pieces of {size}");
        }
    }

    #[test]
    fn a_broken_packet_is_skipped_and_foreign_bytes_are_an_error() {
        let mut ogg = Vec::new();
        let mut writer = ogg::PacketWriter::new(&mut ogg);
        let mut encoder = crate::audio::Encoder::new().unwrap();
        let mut head = b"OpusHead\x01\x01\0\0\x80\xbb\0\0\0\0\0".to_vec();
        head[10] = 0;
        let good = encoder.encode(&[100; FRAME_SAMPLES]).unwrap();
        // A code 3 packet that says it holds no frames.
        for packet in [head, b"OpusTags".to_vec(), good.clone(), vec![3, 0], good] {
            writer
                .write_packet(packet, 1, ogg::PacketWriteEndInfo::EndPage, 0)
                .unwrap();
        }
        drop(writer);
        let pcm = OggReader::new().push(&ogg).unwrap();
        assert_eq!(pcm.len(), 2 * FRAME_SAMPLES);
        assert!(OggReader::new().push(&[b'x'; 64]).is_err());
    }

    /// The firmware's cues are in stereo.
    #[test]
    fn a_stereo_stream_becomes_the_mean_of_its_sides() {
        use unsafe_libopus::{
            OPUS_APPLICATION_AUDIO, opus_encode, opus_encoder_create, opus_encoder_destroy,
        };
        let sides: Vec<i16> = tone().iter().flat_map(|&s| [s, s / 2]).collect();
        let mut ogg = Vec::new();
        let mut writer = ogg::PacketWriter::new(&mut ogg);
        let mut write = |packet: Vec<u8>| {
            let end = ogg::PacketWriteEndInfo::EndPage;
            writer.write_packet(packet, 1, end, 0).unwrap();
        };
        write(b"OpusHead\x01\x02\0\0\x80\xbb\0\0\0\0\0".to_vec());
        let mut err = 0;
        // SAFETY: valid rate, channels and application; `err` outlives the call.
        let encoder = unsafe { opus_encoder_create(48_000, 2, OPUS_APPLICATION_AUDIO, &mut err) };
        assert!(!encoder.is_null());
        for frame in sides.as_chunks::<{ 2 * FRAME_SAMPLES }>().0 {
            let mut packet = vec![0; 4_000];
            // SAFETY: a live encoder, a whole stereo frame and room for 4000 bytes.
            let len = unsafe {
                let size = FRAME_SAMPLES as i32;
                opus_encode(encoder, frame.as_ptr(), size, packet.as_mut_ptr(), 4_000)
            };
            packet.truncate(usize::try_from(len).unwrap());
            write(packet);
        }
        // SAFETY: created above and not used after this.
        unsafe { opus_encoder_destroy(encoder) };

        let pcm = OggReader::new().push(&ogg).unwrap();
        assert_eq!(pcm.len(), 24_000);
        let peak = pcm[4_800..].iter().map(|s| s.unsigned_abs()).max().unwrap();
        assert!((5_500..6_500).contains(&peak), "{peak}, not 6000");
    }
}
