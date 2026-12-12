//! Utterances kept as WAV next to what was recognized in them, to train the
//! speaker's offline recognizer on the speech it actually hears.

use std::fs::OpenOptions;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use serde::{Deserialize, Serialize};

use crate::journal::log;
use crate::speech::convert::{ogg_to_pcm, wav};

/// The rate the offline recognizer listens at.
pub const RATE: u32 = 16_000;
const MANIFEST: &str = "manifest.jsonl";
const MB: u64 = 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    /// Relative paths start at the config's directory.
    #[serde(default = "default_dir")]
    pub dir: String,
    /// Saving stops once the directory holds this much.
    #[serde(default = "default_max_mb")]
    pub max_mb: u64,
}

fn default_dir() -> String {
    "corpus".into()
}

fn default_max_mb() -> u64 {
    1024
}

/// What was heard in one utterance.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Utterance {
    pub message_id: String,
    pub request_id: Option<String>,
    pub at: String,
    /// The recognized text and its route, the offline recognizer's when
    /// `local_used`; `None` when recognition failed.
    pub text: Option<String>,
    pub route: Option<String>,
    pub local_text: Option<String>,
    pub local_score: Option<f64>,
    pub local_used: bool,
}

#[derive(Serialize)]
struct Line<'a> {
    #[serde(flatten)]
    utterance: &'a Utterance,
    wav: &'a str,
    duration_ms: u64,
}

pub struct Capture {
    dir: PathBuf,
    max_bytes: u64,
    /// Bytes in `dir`, counted at the first save.
    used: Mutex<Option<u64>>,
    full: AtomicBool,
}

impl Capture {
    pub fn new(settings: &Settings, config_dir: &Path) -> Arc<Self> {
        Arc::new(Self {
            dir: config_dir.join(&settings.dir),
            max_bytes: settings.max_mb.saturating_mul(MB),
            used: Mutex::new(None),
            full: AtomicBool::new(false),
        })
    }

    /// Saves off the request's path: a failure is only logged.
    pub fn keep(self: &Arc<Self>, ogg: Vec<u8>, utterance: Utterance) {
        let this = self.clone();
        tokio::task::spawn_blocking(move || match this.save(&ogg, &utterance) {
            Ok(true) => {}
            Ok(false) if !this.full.swap(true, Ordering::Relaxed) => log(format_args!(
                "capture: {} is full ({} MB), saving stopped",
                this.dir.display(),
                this.max_bytes / MB
            )),
            Ok(false) => {}
            Err(e) => log(format_args!("{}: not captured: {e}", utterance.message_id)),
        });
    }

    /// Writes the WAV and its manifest line; `Ok(false)` when they would
    /// not fit under the cap.
    pub fn save(&self, ogg: &[u8], utterance: &Utterance) -> io::Result<bool> {
        let mut used = self.used.lock().unwrap_or_else(PoisonError::into_inner);
        let total = match *used {
            Some(n) => n,
            None => *used.insert(dir_size(&self.dir)?),
        };
        if total >= self.max_bytes {
            return Ok(false);
        }
        let pcm = ogg_to_pcm(ogg, RATE).map_err(io::Error::other)?;
        let audio = wav(&pcm, RATE);
        let name = format!("{}.wav", safe(&utterance.message_id));
        let mut line = serde_json::to_string(&Line {
            utterance,
            wav: &name,
            duration_ms: pcm.len() as u64 * 1000 / u64::from(RATE),
        })?;
        line.push('\n');
        let size = (audio.len() + line.len()) as u64;
        if total + size > self.max_bytes {
            *used = Some(self.max_bytes);
            return Ok(false);
        }
        std::fs::create_dir_all(&self.dir)?;
        std::fs::write(self.dir.join(&name), audio)?;
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.dir.join(MANIFEST))?
            .write_all(line.as_bytes())?;
        *used = Some(total + size);
        Ok(true)
    }
}

pub(crate) fn dir_size(dir: &Path) -> io::Result<u64> {
    let entries = match std::fs::read_dir(dir) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
        other => other?,
    };
    Ok(entries
        .filter_map(Result::ok)
        .filter_map(|e| e.metadata().ok())
        .filter(|m| m.is_file())
        .map(|m| m.len())
        .sum())
}

fn safe(name: &str) -> String {
    name.chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::speech::TEST_CLIP;

    fn temp_dir() -> PathBuf {
        std::env::temp_dir().join(format!("stationd-capture-{}", uuid::Uuid::new_v4()))
    }

    fn utterance(id: &str) -> Utterance {
        Utterance {
            message_id: id.into(),
            request_id: Some("req-1".into()),
            at: "2026-12-07T09:58:00Z".into(),
            text: Some("Выключи свет в коридоре.".into()),
            route: Some("stt openrouter/whisper".into()),
            local_text: Some("выключи свет в коридоре".into()),
            local_score: Some(-0.9),
            local_used: false,
        }
    }

    #[test]
    fn saves_16_khz_wav_and_a_manifest_line() {
        let dir = temp_dir();
        let capture = Capture::new(
            &Settings {
                dir: dir.to_string_lossy().into(),
                max_mb: 10,
            },
            Path::new("unused"),
        );
        assert!(capture.save(TEST_CLIP, &utterance("m-1/../x")).unwrap());

        let audio = std::fs::read(dir.join("m-1x.wav")).unwrap();
        assert_eq!(&audio[..4], b"RIFF");
        assert_eq!(u32::from_le_bytes(audio[24..28].try_into().unwrap()), RATE);
        let manifest = std::fs::read_to_string(dir.join(MANIFEST)).unwrap();
        let line: serde_json::Value = serde_json::from_str(manifest.trim_end()).unwrap();
        let samples = (audio.len() - 44) as u64 / 2;
        assert_eq!(line["duration_ms"], samples * 1000 / u64::from(RATE));
        assert_eq!(line["wav"], "m-1x.wav");
        assert_eq!(line["message_id"], "m-1/../x");
        assert_eq!(line["request_id"], "req-1");
        assert_eq!(line["text"], "Выключи свет в коридоре.");
        assert_eq!(line["local_score"], -0.9);
        assert_eq!(line["local_used"], false);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stops_at_the_cap_counting_what_is_already_there() {
        let dir = temp_dir();
        std::fs::create_dir_all(&dir).unwrap();
        let settings = Settings {
            dir: dir.to_string_lossy().into(),
            max_mb: 1,
        };
        std::fs::write(dir.join("old.wav"), vec![0; (MB - 1000) as usize]).unwrap();
        let capture = Capture::new(&settings, Path::new(""));
        assert!(!capture.save(TEST_CLIP, &utterance("a")).unwrap());
        assert!(!dir.join("a.wav").exists());
        assert!(!dir.join(MANIFEST).exists());

        std::fs::remove_file(dir.join("old.wav")).unwrap();
        let capture = Capture::new(&settings, Path::new(""));
        assert!(capture.save(TEST_CLIP, &utterance("b")).unwrap());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn relative_dir_starts_at_the_config() {
        let capture = Capture::new(
            &serde_json::from_str("{}").unwrap(),
            Path::new("/data/opt/stationd"),
        );
        assert_eq!(capture.dir, Path::new("/data/opt/stationd/corpus"));
        assert_eq!(capture.max_bytes, 1024 * MB);
    }
}
