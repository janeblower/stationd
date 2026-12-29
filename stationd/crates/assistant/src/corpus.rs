//! Phrases kept as WAV next to what was recognized in them, to train the
//! speaker's own recognizer on the speech it hears.

use std::fs::OpenOptions;
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde::Serialize;
use stationd_core::{MIC_RATE, Phrase};
use stationd_helpers::audio::wav;
use stationd_helpers::fs::dir_size;
use stationd_helpers::journal::log;
use stationd_helpers::lock;

const MANIFEST: &str = "manifest.jsonl";
const MAX_BYTES: u64 = 1024 * 1024 * 1024;

/// A line of the manifest, without its file.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub(crate) struct Utterance {
    pub message_id: String,
    pub at: String,
    /// `None` when recognition failed.
    pub text: Option<String>,
    pub route: Option<String>,
    /// What the speaker's own recognizer heard, used or not.
    pub local_text: Option<String>,
    pub local_used: bool,
}

#[derive(Serialize)]
struct Line<'a> {
    #[serde(flatten)]
    utterance: &'a Utterance,
    wav: &'a str,
    duration_ms: usize,
}

pub(crate) struct Corpus {
    dir: PathBuf,
    max_bytes: u64,
    /// Bytes in `dir`, counted at the first phrase.
    used: Mutex<Option<u64>>,
}

impl Corpus {
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            max_bytes: MAX_BYTES,
            used: Mutex::default(),
        }
    }

    /// Saves beside the turn; a failure is only logged.
    pub fn keep(self: &Arc<Self>, phrase: Arc<Phrase>, utterance: Utterance) {
        let this = self.clone();
        tokio::task::spawn_blocking(move || {
            if let Err(err) = this.save(&phrase.pcm, &utterance) {
                log(format_args!("{}: not kept: {err}", utterance.message_id));
            }
        });
    }

    fn save(&self, pcm: &[i16], utterance: &Utterance) -> io::Result<()> {
        let mut used = lock(&self.used);
        let total = match *used {
            Some(n) => n,
            None => *used.insert(dir_size(&self.dir)?),
        };
        let audio = wav::write(pcm, MIC_RATE);
        let name = format!("{}.wav", utterance.message_id);
        let mut line = serde_json::to_string(&Line {
            utterance,
            wav: &name,
            duration_ms: pcm.len() * 1000 / MIC_RATE as usize,
        })?;
        line.push('\n');
        let size = (audio.len() + line.len()) as u64;
        if total + size > self.max_bytes {
            return Err(io::Error::other(format!(
                "{} is full, {} MB",
                self.dir.display(),
                self.max_bytes >> 20
            )));
        }
        std::fs::create_dir_all(&self.dir)?;
        std::fs::write(self.dir.join(&name), audio)?;
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.dir.join(MANIFEST))?
            .write_all(line.as_bytes())?;
        *used = Some(total + size);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use stationd_helpers::testing::temp_dir;

    #[test]
    fn a_phrase_is_kept_with_a_line_up_to_the_cap_with_what_is_there() {
        let dir = temp_dir("corpus");
        std::fs::write(dir.join("old.wav"), [0; 1000]).unwrap();
        let corpus = Corpus {
            max_bytes: 5000,
            ..Corpus::new(dir.clone())
        };
        let utterance = |id: &str| Utterance {
            message_id: id.into(),
            text: Some("Выключи свет.".into()),
            ..Utterance::default()
        };
        corpus.save(&[1; 1600], &utterance("a")).unwrap();
        assert!(corpus.save(&[1; 1600], &utterance("b")).is_err());
        assert!(!dir.join("b.wav").exists());

        let audio = std::fs::read(dir.join("a.wav")).unwrap();
        assert_eq!(wav::read(&audio).unwrap(), (16_000, vec![1; 1600]));
        let manifest = std::fs::read_to_string(dir.join(MANIFEST)).unwrap();
        let line: serde_json::Value = serde_json::from_str(manifest.trim_end()).unwrap();
        assert_eq!(line["duration_ms"], 100);
        assert_eq!(line["wav"], "a.wav");
        assert_eq!(line["text"], json!("Выключи свет."));
        assert_eq!(line["local_used"], false);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
