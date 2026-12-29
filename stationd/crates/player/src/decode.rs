//! AAC, MP3 and MP4 to PCM.

use std::io::{ErrorKind, Read};

use anyhow::{Context, Result};
use stationd_helpers::journal::log;
use symphonia::core::codecs::audio::{AudioDecoder, AudioDecoderOptions};
use symphonia::core::errors::Error;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, FormatReader, TrackType};
use symphonia::core::io::{MediaSourceStream, ReadOnlySource};
use symphonia::core::meta::MetadataOptions;
use symphonia::core::units::TimeBase;

/// Undecodable packets in a row that end a stream.
const BAD_PACKETS: u32 = 50;

/// The sound of one packet.
pub(crate) struct Piece {
    /// Interleaved over `channels`, which are never 0.
    pub pcm: Vec<i16>,
    pub rate: u32,
    pub channels: usize,
    /// Where it is in the stream, if the format tells.
    pub at_ms: Option<u64>,
}

/// Reads the first audio track of a source that cannot seek.
pub(crate) struct Decoder {
    format: Box<dyn FormatReader>,
    decoder: Box<dyn AudioDecoder>,
    track: u32,
    time_base: Option<TimeBase>,
}

impl Decoder {
    pub fn new(source: impl Read + Send + Sync + 'static) -> Result<Self> {
        let source =
            MediaSourceStream::new(Box::new(ReadOnlySource::new(source)), Default::default());
        let format = symphonia::default::get_probe().probe(
            &Hint::new(),
            source,
            FormatOptions::default(),
            MetadataOptions::default(),
        )?;
        let track = format
            .default_track(TrackType::Audio)
            .context("no audio track")?;
        let codec = track.codec_params.as_ref().and_then(|p| p.audio());
        let decoder = symphonia::default::get_codecs().make_audio_decoder(
            codec.context("no audio codec")?,
            &AudioDecoderOptions::default(),
        )?;
        Ok(Self {
            track: track.id,
            time_base: track.time_base,
            format,
            decoder,
        })
    }

    /// The next piece that is not before `from_ms`; `None` at the end, also
    /// of a source cut short.
    pub fn next(&mut self, from_ms: u64) -> Result<Option<Piece>> {
        let mut bad = 0;
        loop {
            let packet = match self.format.next_packet() {
                Ok(Some(packet)) => packet,
                Ok(None) => return Ok(None),
                Err(Error::IoError(err)) if err.kind() == ErrorKind::UnexpectedEof => {
                    return Ok(None);
                }
                Err(err) => return Err(err.into()),
            };
            let time = self.time_base.and_then(|tb| tb.calc_time(packet.pts));
            let at_ms = time.map(|t| (t.as_secs_f64() * 1000.0) as u64);
            // Skipped packets are downloaded all the same.
            if packet.track_id != self.track || at_ms.is_some_and(|at| at < from_ms) {
                continue;
            }
            match self.decoder.decode(&packet) {
                Ok(sound) => {
                    let mut pcm = Vec::new();
                    sound.copy_to_vec_interleaved::<i16>(&mut pcm);
                    return Ok(Some(Piece {
                        pcm,
                        rate: sound.spec().rate(),
                        channels: sound.spec().channels().count().max(1),
                        at_ms,
                    }));
                }
                Err(Error::DecodeError(err)) if bad < BAD_PACKETS => {
                    bad += 1;
                    log(format_args!("player: {err}"));
                }
                Err(err) => return Err(err.into()),
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::io::Cursor;

    use super::*;

    /// About `seconds` of 48 kHz mono MP3 silence, in frames of 24 ms.
    pub(crate) fn mp3(seconds: usize) -> Vec<u8> {
        let mut frame = vec![0xFF, 0xFB, 0x94, 0xC0];
        frame.resize(384, 0);
        frame.repeat(seconds * 1000 / 24)
    }

    #[test]
    fn pieces_before_the_start_are_skipped() {
        let mut decoder = Decoder::new(Cursor::new(mp3(4))).unwrap();
        let (mut frames, mut first, mut last) = (0, None, 0);
        while let Some(piece) = decoder.next(1_000).unwrap() {
            frames += piece.pcm.len() / piece.channels;
            last = piece.at_ms.unwrap();
            first.get_or_insert(last);
        }
        assert!((1_000..1_030).contains(&first.unwrap()), "{first:?}");
        assert!((3_800..=4_000).contains(&last), "{last}");
        assert!((142_000..=145_000).contains(&frames), "{frames}");
        assert!(Decoder::new(Cursor::new(b"not an mp3".to_vec())).is_err());
    }
}
