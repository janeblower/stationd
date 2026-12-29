//! maind's ringing animation for the clock, `ringing.binscled.zst`: zstd
//! over frames of 48 bytes — a flag, the 45 LEDs' brightness, and the
//! frame's length in ms (big-endian u16). The LEDs go digit by digit, nine
//! each: `a`–`g`, then two more. The stock animation lights only the
//! verticals (`b c e f`), from the colon outwards; which LEDs the two after
//! `g` and the last nine are is not known, so they are left dark.

use std::io::Read;
use std::time::{Duration, Instant};

use tokio::sync::watch;

use crate::legacy::ring::Show;
use stationd_helpers::journal::log;

pub const PATTERN: &str = "/system/vendor/quasar/ledpatterns/clock/ringing.binscled.zst";
const FRAME_BYTES: usize = 48;
const LEDS: usize = 45;
const PER_DIGIT: usize = 9;
const SEGMENTS: &str = "abcdefg";

pub type Frame = (Vec<(String, u8)>, Duration);

/// The LED at `index` in a frame, if known.
fn location(index: usize) -> Option<String> {
    let (digit, part) = (index / PER_DIGIT, index % PER_DIGIT);
    let segment = SEGMENTS.chars().nth(part)?;
    (digit < 4).then(|| format!("{segment}{}", digit + 1))
}

/// The frames of a decompressed pattern.
pub fn parse(raw: &[u8]) -> Option<Vec<Frame>> {
    let (chunks, rest) = raw.as_chunks::<FRAME_BYTES>();
    if !rest.is_empty() || chunks.is_empty() {
        return None;
    }
    Some(
        chunks
            .iter()
            .map(|f| {
                let leds = f[1..=LEDS]
                    .iter()
                    .enumerate()
                    .filter_map(|(i, &v)| location(i).map(|l| (l, v)))
                    .collect();
                let ms = u16::from_be_bytes([f[46], f[47]]);
                (leds, Duration::from_millis(ms.into()))
            })
            .collect(),
    )
}

/// The stock animation, or `None` (logged) without it.
pub fn load() -> Option<Vec<Frame>> {
    let read = || -> std::io::Result<Vec<u8>> {
        let file = std::fs::File::open(PATTERN)?;
        let mut decoder = ruzstd::decoding::StreamingDecoder::new(file)
            .map_err(|e| std::io::Error::other(e.to_string()))?;
        let mut raw = Vec::new();
        decoder.read_to_end(&mut raw)?;
        Ok(raw)
    };
    let frames = read().ok().and_then(|raw| parse(&raw));
    if frames.is_none() {
        log(format_args!("clock: no ringing animation in {PATTERN}"));
    }
    frames
}

/// Plays `frames` round and round while the ring shows «ringing»; blocks,
/// as each LED write waits for the chips' I2C.
pub fn play(frames: &[Frame], shown: &watch::Receiver<(u64, Show)>, led: &str) {
    let mut lit: Vec<(String, u8)> = Vec::new();
    'ringing: loop {
        for (leds, length) in frames {
            if shown.borrow().1 != Show::Ringing {
                break 'ringing;
            }
            let started = Instant::now();
            for (location, value) in leds {
                if lit.iter().any(|(l, v)| l == location && v == value) {
                    continue;
                }
                let path = format!("{led}{location}/brightness");
                if let Err(err) = std::fs::write(&path, value.to_string()) {
                    log(format_args!("clock: {path}: {err}"));
                    break 'ringing;
                }
            }
            lit.clone_from(leds);
            std::thread::sleep(length.saturating_sub(started.elapsed()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_light_the_segments_by_digit() {
        let mut raw = vec![0; 2 * FRAME_BYTES];
        // From the stock pattern: the verticals either side of the colon.
        for i in [10, 11, 22, 23] {
            raw[1 + i] = 255;
        }
        raw[47] = 20;
        raw[FRAME_BYTES + 47] = 20;
        let frames = parse(&raw).unwrap();
        assert_eq!(frames.len(), 2);
        let lit: Vec<&str> = frames[0]
            .0
            .iter()
            .filter(|(_, v)| *v > 0)
            .map(|(l, _)| l.as_str())
            .collect();
        assert_eq!(lit, ["b2", "c2", "e3", "f3"]);
        assert_eq!(frames[0].0.len(), 28);
        assert_eq!(frames[1].1, Duration::from_millis(20));
        assert!(parse(&raw[1..]).is_none());
    }

    #[test]
    fn a_compressed_pattern_decodes() {
        let raw = vec![0; FRAME_BYTES];
        let packed = ruzstd::encoding::compress_to_vec(
            raw.as_slice(),
            ruzstd::encoding::CompressionLevel::Fastest,
        );
        let mut decoder = ruzstd::decoding::StreamingDecoder::new(packed.as_slice()).unwrap();
        let mut back = Vec::new();
        decoder.read_to_end(&mut back).unwrap();
        assert_eq!(parse(&back).unwrap().len(), 1);
    }
}
