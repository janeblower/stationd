//! Raw microphone clips around each wake word, to run through the stock
//! chain and the own one later. stationd asks for a clip with a file; the
//! capture, a process of its own, keeps the last seconds and writes them.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

#[cfg(test)]
use super::CUCUMBER_PRESET;
use super::{CHANNELS, IN_RATE, Preset};
use crate::journal::log;

/// In tmpfs: a clip is 15 MB, too much to wear the flash with.
pub const DIR: &str = "/tmp/stationd/mic-clips";
const WANTED: &str = "wanted";
const SECONDS: usize = 10;
/// Of them after the wake word: the phrase it starts.
const SECONDS_AFTER: usize = 4;
const BYTES_PER_SECOND: usize = IN_RATE as usize * CHANNELS * 2;
const BYTES: usize = SECONDS * BYTES_PER_SECOND;
const MB: u64 = 1024 * 1024;

static LIMIT: OnceLock<u64> = OnceLock::new();

/// Makes [`request`] work, until [`DIR`] holds `limit_mb`.
pub fn enable(limit_mb: u64) {
    match std::fs::create_dir_all(DIR) {
        Ok(()) => {
            let _ = LIMIT.set(limit_mb.saturating_mul(MB));
            log(format_args!("mic clips: up to {limit_mb} MB in {DIR}"));
        }
        Err(err) => log(format_args!("mic clips: {DIR}: {err}")),
    }
}

/// Asks the capture for a clip around now, if clips are on.
pub fn request() {
    if let Some(limit) = LIMIT.get() {
        request_in(Path::new(DIR), *limit);
    }
}

fn request_in(dir: &Path, limit: u64) {
    let used = crate::capture::dir_size(dir).unwrap_or(u64::MAX);
    if used.saturating_add(BYTES as u64) > limit {
        return;
    }
    let at = jiff::Timestamp::now().strftime("%Y%m%d-%H%M%S");
    if let Err(err) = std::fs::write(dir.join(WANTED), at.to_string()) {
        log(format_args!("mic clips: {err}"));
    }
}

/// The capture's side: the last [`SECONDS`] of raw frames while the
/// folder exists.
pub struct Ring {
    dir: PathBuf,
    channels: u16,
    rate: u32,
    bytes_per_sec: usize,
    total_bytes: usize,
    raw: Vec<u8>,
    at: usize,
    pushed: usize,
    /// The clip to write and the bytes still to come before it.
    due: Option<(String, usize)>,
}

impl Ring {
    #[cfg(test)]
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self::for_preset(dir, &CUCUMBER_PRESET)
    }

    pub fn for_preset(dir: impl Into<PathBuf>, preset: &Preset) -> Self {
        let channels = preset.channels() as u16;
        let rate = preset.in_rate;
        let bytes_per_sec = rate as usize * usize::from(channels) * 2;
        Self {
            dir: dir.into(),
            channels,
            rate,
            bytes_per_sec,
            total_bytes: SECONDS * bytes_per_sec,
            raw: Vec::new(),
            at: 0,
            pushed: 0,
            due: None,
        }
    }

    pub fn push(&mut self, chunk: &[u8]) {
        let second =
            self.pushed / self.bytes_per_sec != (self.pushed + chunk.len()) / self.bytes_per_sec;
        self.pushed += chunk.len();
        if second || self.pushed == chunk.len() {
            let on = self.dir.is_dir();
            if on && self.raw.is_empty() {
                self.raw = vec![0; self.total_bytes];
                self.at = 0;
            } else if !on {
                self.raw = Vec::new();
                self.due = None;
            }
        }
        if self.raw.is_empty() {
            return;
        }
        let (head, tail) = chunk.split_at(chunk.len().min(self.total_bytes - self.at));
        self.raw[self.at..self.at + head.len()].copy_from_slice(head);
        self.raw[..tail.len()].copy_from_slice(tail);
        self.at = (self.at + chunk.len()) % self.total_bytes;
        match &mut self.due {
            Some((_, left)) if *left > chunk.len() => *left -= chunk.len(),
            Some(_) => {
                if let Some((name, _)) = self.due.take() {
                    self.write(name);
                }
            }
            None => {
                let wanted = self.dir.join(WANTED);
                if let Ok(name) = std::fs::read_to_string(&wanted) {
                    let _ = std::fs::remove_file(&wanted);
                    let name = name
                        .chars()
                        .filter(|c| c.is_alphanumeric() || *c == '-')
                        .collect();
                    self.due = Some((name, SECONDS_AFTER * self.bytes_per_sec));
                }
            }
        }
    }

    /// Off the capture's thread: 15 MB take a while even in tmpfs.
    fn write(&self, name: String) {
        let mut wav = header_for(self.total_bytes as u32, self.channels, self.rate);
        wav.extend_from_slice(&self.raw[self.at..]);
        wav.extend_from_slice(&self.raw[..self.at]);
        let path = self.dir.join(format!("{name}.wav"));
        std::thread::spawn(move || match std::fs::write(&path, wav) {
            Ok(()) => log(format_args!("capture: kept {}", path.display())),
            Err(err) => log(format_args!("capture: {}: {err}", path.display())),
        });
    }
}

#[cfg(test)]
pub(super) fn header(data_len: u32) -> Vec<u8> {
    header_for(
        data_len,
        CUCUMBER_PRESET.channels() as u16,
        CUCUMBER_PRESET.in_rate,
    )
}

pub(super) fn header_for(data_len: u32, channels: u16, rate: u32) -> Vec<u8> {
    let frame = channels * 2;
    let mut out = Vec::with_capacity(44 + data_len as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(data_len + 36).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&(rate * u32::from(frame)).to_le_bytes());
    out.extend_from_slice(&frame.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    out
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    fn temp_dir() -> PathBuf {
        std::env::temp_dir().join(format!("stationd-clips-{}", uuid::Uuid::new_v4()))
    }

    #[test]
    fn a_wanted_clip_ends_four_seconds_later() {
        let dir = temp_dir();
        let mut ring = Ring::new(&dir);
        let second = |fill: u8| vec![fill; BYTES_PER_SECOND];
        ring.push(&second(1));
        assert!(ring.raw.is_empty(), "no folder, no ring");

        std::fs::create_dir_all(&dir).unwrap();
        for n in 2..=8 {
            ring.push(&second(n));
        }
        request_in(&dir, 16 * MB);
        for n in 9..=13 {
            ring.push(&second(n));
        }
        assert!(!dir.join(WANTED).exists());

        let started = Instant::now();
        let clip = loop {
            let found = std::fs::read_dir(&dir)
                .unwrap()
                .filter_map(Result::ok)
                .find_map(|e| {
                    let name = e.file_name().into_string().unwrap();
                    (name.ends_with(".wav") && e.metadata().unwrap().len() == 44 + BYTES as u64)
                        .then(|| e.path())
                });
            match found {
                Some(path) => break std::fs::read(path).unwrap(),
                None if started.elapsed() > Duration::from_secs(20) => panic!("no clip"),
                None => std::thread::sleep(Duration::from_millis(20)),
            }
        };
        assert_eq!(&clip[..4], b"RIFF");
        assert_eq!(u16::from_le_bytes([clip[22], clip[23]]), 8);
        assert_eq!(u32::from_le_bytes(clip[24..28].try_into().unwrap()), 96_000);
        // Asked for after second 8, heard over second 9: the ten up to 13.
        assert_eq!(clip[44], 4);
        assert_eq!(clip[clip.len() - 1], 13);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn nothing_is_wanted_past_the_limit() {
        let dir = temp_dir();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("old.wav"), vec![0; 2 * MB as usize]).unwrap();
        request_in(&dir, 16 * MB);
        assert!(!dir.join(WANTED).exists());
        request_in(&dir, 17 * MB);
        assert!(dir.join(WANTED).exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
