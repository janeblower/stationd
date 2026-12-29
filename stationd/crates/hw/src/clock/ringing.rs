//! The ringing animation of the stock clock: zstd over frames of 48 bytes, a
//! flag, the brightness of 45 segments and the frame's length in ms
//! (big-endian u16). The segments go digit by digit, nine each: `a`–`g`, then
//! two more. Which ones those two and the last nine are is not known, and the
//! animation does not light them.

use std::io::Read;
use std::time::Duration;

use stationd_helpers::journal::log;

use super::{DARK, DIGITS, Face, SEGMENTS};

const PATTERN: &str = "/system/vendor/quasar/ledpatterns/clock/ringing.binscled.zst";
const FRAME_BYTES: usize = 48;
const PER_DIGIT: usize = 9;

/// Empty without the animation.
pub fn load() -> Vec<(Face, Duration)> {
    std::fs::File::open(PATTERN)
        .map_err(|err| err.to_string())
        .and_then(unpack)
        .and_then(|raw| parse(&raw).ok_or_else(|| "not whole frames".into()))
        .inspect_err(|err| log(format_args!("clock: {PATTERN}: {err}")))
        .unwrap_or_default()
}

fn unpack(packed: impl Read) -> Result<Vec<u8>, String> {
    let mut decoder =
        ruzstd::decoding::StreamingDecoder::new(packed).map_err(|err| err.to_string())?;
    let mut raw = Vec::new();
    decoder
        .read_to_end(&mut raw)
        .map_err(|err| err.to_string())?;
    Ok(raw)
}

fn parse(raw: &[u8]) -> Option<Vec<(Face, Duration)>> {
    let (frames, rest) = raw.as_chunks::<FRAME_BYTES>();
    rest.is_empty().then(|| frames.iter().map(frame).collect())
}

fn frame(raw: &[u8; FRAME_BYTES]) -> (Face, Duration) {
    let mut face = DARK;
    let digits = face.chunks_mut(SEGMENTS).take(DIGITS);
    for (digit, values) in digits.zip(raw[1..].chunks(PER_DIGIT)) {
        digit.copy_from_slice(&values[..SEGMENTS]);
    }
    let ms = u16::from_be_bytes([raw[46], raw[47]]);
    (face, Duration::from_millis(ms.into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::SEGMENT_NAMES;

    #[test]
    fn frames_light_the_segments_by_digit() {
        let mut raw = vec![0; 2 * FRAME_BYTES];
        // From the stock animation: the verticals either side of the colon.
        for i in [10, 11, 22, 23] {
            raw[1 + i] = 255;
        }
        raw[FRAME_BYTES + 47] = 20;
        let packed = ruzstd::encoding::compress_to_vec(
            raw.as_slice(),
            ruzstd::encoding::CompressionLevel::Fastest,
        );
        let frames = parse(&unpack(packed.as_slice()).unwrap()).unwrap();
        assert_eq!(frames.len(), 2);
        let lit: Vec<&str> = std::iter::zip(SEGMENT_NAMES, frames[0].0)
            .filter(|(_, v)| *v > 0)
            .map(|(name, _)| name)
            .collect();
        assert_eq!(lit, ["b2", "c2", "e3", "f3"]);
        assert_eq!(frames[1].1, Duration::from_millis(20));
        assert!(parse(&raw[1..]).is_none());
    }
}
