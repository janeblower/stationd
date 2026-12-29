//! The recognizers on the speaker itself.

use std::collections::HashSet;
use std::path::Path;
use std::process::Stdio;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use stationd_core::{Block, Blocks, ProviderError, Transcript};
use stationd_helpers::child;
use stationd_helpers::journal::log;
use tokio::sync::{mpsc, oneshot};

use crate::api::transport;
use crate::vosk;

/// How long after the end of a phrase its text may come.
const PHRASE_WITHIN: Duration = Duration::from_secs(5);
/// The same for the words around a wake word, on each of the two servers.
const CHECK_WITHIN: Duration = Duration::from_millis(1_500);
/// The least score of a phrase that needs no second opinion.
const MIN_SCORE: f64 = -1.8;
/// The same for one made only of command words: it is short, and short phrases
/// score low even when right.
const MIN_COMMAND_SCORE: f64 = -3.5;
/// The command words of the stock recognizer, `word id` in a line.
const COMMAND_WORDS: &str = "/system/vendor/quasar/spotter_models/command/words.txt";
/// The models take seconds to load.
const LOAD_TIME: Duration = Duration::from_secs(60);

/// asr-golos, fast and with a score, and asr-tiny, slower and better at free
/// speech. Both are optional and live in folders beside the config.
pub struct Local {
    ports: Ports,
    installed: bool,
    since: Instant,
    commands: OnceLock<HashSet<String>>,
}

/// Each server takes one connection at a time.
struct Ports {
    phrases: u16,
    /// The same recognizer for wake words: their check never waits for a
    /// phrase.
    checks: u16,
    tiny: u16,
}

const PORTS: Ports = Ports {
    phrases: 2700,
    checks: 2701,
    tiny: 2702,
};

impl Local {
    /// Starts those that are installed in `dir` and keeps them running.
    pub(crate) fn start(dir: &Path) -> Self {
        let golos = dir.join("asr-golos/asr-golos64");
        let model = dir.join("asr-golos/model");
        // Built against the libraries of this folder.
        let loader = dir.join("lib64/ld-linux-aarch64.so.1");
        let tiny = dir.join("asr-tiny/asr-tiny");
        let mut installed = false;
        if golos.is_file() && loader.is_file() {
            installed = true;
            let ports = [PORTS.phrases, PORTS.checks].map(|p| p.to_string());
            child::keep("asr-golos", move || {
                let mut command = child::command(&golos);
                command.arg(&model).args(&ports).stdin(Stdio::null());
                command
            });
        }
        if tiny.is_file() {
            installed = true;
            let models = dir.join("asr-tiny");
            child::keep("asr-tiny", move || {
                let mut command = child::command(&tiny);
                command.arg(&models).arg(PORTS.tiny.to_string());
                command.stdin(Stdio::null());
                command
            });
        }
        Self {
            installed,
            ..Self::at(PORTS)
        }
    }

    fn at(ports: Ports) -> Self {
        Self {
            ports,
            installed: false,
            since: Instant::now(),
            commands: OnceLock::new(),
        }
    }

    pub(crate) fn golos(&self) -> bool {
        listening(self.ports.phrases)
    }

    pub(crate) fn tiny(&self) -> bool {
        listening(self.ports.tiny)
    }

    /// Whether any of them runs.
    pub fn up(&self) -> bool {
        self.installed && (self.golos() || self.tiny())
    }

    fn present(&self) -> Result<(), ProviderError> {
        match self.installed {
            true => Ok(()),
            false => Err(transport("no local recognizer")),
        }
    }

    /// Installed, given time to start, and silent.
    pub(crate) fn failed(&self) -> bool {
        self.installed && self.since.elapsed() > LOAD_TIME && !self.up()
    }

    /// Hears the phrase while it is said. Below the thresholds the error is
    /// `Unsure` with the text.
    pub async fn live(&self, audio: Blocks) -> Result<Transcript, ProviderError> {
        self.present()?;
        let (kept, golos) = hear_and_keep(self.ports.phrases, audio, PHRASE_WITHIN).await;
        if let Ok(heard) = &golos {
            let sure = self.trusts(heard);
            let word = if sure { "" } else { ", unsure" };
            let score = heard.score.unwrap_or_default();
            log(format_args!(
                "asr-golos: «{}», score {score:.2}{word}",
                heard.text
            ));
            if sure {
                return golos;
            }
        }
        let tiny = hear_again(self.ports.tiny, &kept, PHRASE_WITHIN).await;
        match (golos, tiny) {
            (_, Ok(tiny)) if !tiny.text.is_empty() => Ok(tiny),
            (Ok(golos), _) if !golos.text.is_empty() => Err(ProviderError::Unsure(golos.text)),
            (Err(err), Err(_)) => Err(err),
            _ => Err(ProviderError::NoSpeech),
        }
    }

    /// The words in the audio around a wake word.
    pub async fn confirm(&self, audio: Blocks) -> Result<String, String> {
        self.present().map_err(|e| e.to_string())?;
        let (kept, heard) = hear_and_keep(self.ports.checks, audio, CHECK_WITHIN).await;
        let err = match heard {
            Ok(heard) => return Ok(heard.text),
            Err(err) => err,
        };
        log(format_args!(
            "wake check: {err}, once more on the other port"
        ));
        let again = hear_again(self.ports.phrases, &kept, CHECK_WITHIN).await;
        again.map(|t| t.text).map_err(|e| e.to_string())
    }

    fn trusts(&self, heard: &Transcript) -> bool {
        let commands = self.commands.get_or_init(|| {
            command_words(&std::fs::read_to_string(COMMAND_WORDS).unwrap_or_default())
        });
        trusted(heard, commands)
    }
}

fn url(port: u16) -> String {
    format!("ws://127.0.0.1:{port}")
}

/// Recognizes `audio` while it comes, and keeps it for another recognizer.
async fn hear_and_keep(
    port: u16,
    mut audio: Blocks,
    within: Duration,
) -> (Vec<Block>, Result<Transcript, ProviderError>) {
    let (tx, copy) = mpsc::unbounded_channel();
    let (ended, end) = oneshot::channel::<()>();
    let keep = async move {
        let mut kept = Vec::new();
        while let Some(block) = audio.recv().await {
            kept.push(block.clone());
            // The recognizer may have failed already.
            let _ = tx.send(block);
        }
        drop(ended);
        kept
    };
    let url = url(port);
    let hear = async {
        tokio::select! {
            heard = vosk::live(&url, copy) => heard,
            () = async {
                let _ = end.await;
                tokio::time::sleep(within).await;
            } => Err(ProviderError::Timeout),
        }
    };
    tokio::join!(keep, hear)
}

async fn hear_again(
    port: u16,
    kept: &[Block],
    within: Duration,
) -> Result<Transcript, ProviderError> {
    let url = url(port);
    let pcm = kept.concat();
    tokio::time::timeout(within, vosk::transcribe(&url, &pcm))
        .await
        .unwrap_or(Err(ProviderError::Timeout))
}

/// Whether a server listens on `port`: asked of the kernel, since a connection
/// would take the only place there is.
fn listening(port: u16) -> bool {
    let sockets = std::fs::read_to_string("/proc/net/tcp").unwrap_or_default();
    listens(&sockets, port)
}

fn listens(sockets: &str, port: u16) -> bool {
    const LISTEN: &str = "0A";
    let local = format!(":{port:04X}");
    sockets.lines().any(|line| {
        let mut fields = line.split_whitespace().skip(1);
        let address = fields.next().unwrap_or_default();
        address.ends_with(&local) && fields.nth(1) == Some(LISTEN)
    })
}

fn command_words(list: &str) -> HashSet<String> {
    list.lines()
        .filter_map(|line| line.split_whitespace().next())
        .filter(|word| *word != "SIL")
        .map(str::to_owned)
        .collect()
}

fn trusted(heard: &Transcript, commands: &HashSet<String>) -> bool {
    let words: Vec<&str> = heard.text.split_whitespace().collect();
    if words.is_empty() {
        return false;
    }
    // A lone word with a low score is too often a piece, such as «включи».
    let command = words.len() >= 2 && words.iter().all(|w| commands.contains(*w));
    heard
        .score
        .is_none_or(|score| score >= MIN_SCORE || command && score >= MIN_COMMAND_SCORE)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::vosk::tests::server;

    /// No server is there: a connection is refused, on Windows after 2 s.
    const NOBODY: u16 = 1;

    fn local(phrases: u16, checks: u16, tiny: u16) -> Local {
        let ports = Ports {
            phrases,
            checks,
            tiny,
        };
        Local {
            installed: true,
            ..Local::at(ports)
        }
    }

    fn phrase() -> Blocks {
        let (tx, audio) = mpsc::unbounded_channel();
        for _ in 0..3 {
            tx.send(Arc::from([7i16; 1_600])).unwrap();
        }
        audio
    }

    #[test]
    fn two_command_words_are_trusted_at_a_lower_score() {
        let commands = command_words("SIL 0\nстоп 12\nвыключи 19\nсвет 20\nSIL 22\n");
        assert_eq!(commands.len(), 3);
        let trusted = |text: &str, score| {
            let text = text.to_owned();
            trusted(&Transcript { text, score }, &commands)
        };
        assert!(trusted("выключи все выключатели в доме", Some(-1.77)));
        assert!(!trusted("поставь всем красный цвет", Some(-1.81)));
        assert!(trusted("выключи свет", Some(-2.0)));
        assert!(!trusted("выключи свет", Some(-3.9)));
        assert!(
            !trusted("стоп", Some(-3.13)),
            "one word needs the usual score"
        );
        assert!(trusted("стоп", Some(-0.5)));
        assert!(trusted("привет", None));
        assert!(!trusted("", Some(0.0)));
    }

    #[tokio::test]
    async fn an_unsure_phrase_gets_a_second_opinion() {
        let (sure, _a) = server(&[r#"{"text": "включи свет", "score": -0.4}"#]).await;
        let (unsure, _b) = server(&[r#"{"text": "включи сверх", "score": -4.2}"#]).await;
        let (tiny, mut told) = server(&[r#"{"text": "включи свет в зале"}"#]).await;
        let (silent, _c) = server(&[r#"{"text": ""}"#]).await;
        let text = |heard: Result<Transcript, _>| heard.map(|t: Transcript| t.text);

        let heard = local(sure, NOBODY, tiny).live(phrase()).await;
        assert_eq!(text(heard), Ok("включи свет".into()));
        assert!(told.try_recv().is_err(), "nobody else was asked");
        let heard = local(unsure, NOBODY, tiny).live(phrase()).await;
        assert_eq!(text(heard), Ok("включи свет в зале".into()));
        let samples: usize = told.recv().await.unwrap().iter().sum();
        assert_eq!(samples, 4_800, "the whole phrase");
        let heard = local(unsure, NOBODY, silent).live(phrase()).await;
        assert_eq!(
            text(heard),
            Err(ProviderError::Unsure("включи сверх".into()))
        );
        let heard = local(silent, NOBODY, silent).live(phrase()).await;
        assert_eq!(text(heard), Err(ProviderError::NoSpeech));
    }

    #[tokio::test]
    async fn a_wake_word_is_checked_on_the_other_port_when_the_first_fails() {
        let (port, mut told) = server(&[r#"{"text": "алиса"}"#]).await;
        let heard = local(port, NOBODY, NOBODY).confirm(phrase()).await;
        assert_eq!(heard, Ok("алиса".into()));
        let samples: usize = told.recv().await.unwrap().iter().sum();
        assert_eq!(samples, 4_800);
    }

    #[test]
    fn listening_ports_are_read_from_the_kernel() {
        let sockets = "  sl  local_address rem_address   st tx_queue\n\
             0: 0100007F:0A8C 00000000:0000 0A 00000000:00000000\n\
             1: 0100007F:0A8E 0100007F:D431 01 00000000:00000000\n";
        assert!(listens(sockets, 2700));
        assert!(!listens(sockets, 2702), "a connection, not a server");
        assert!(!listens(sockets, 2701));
    }

    #[test]
    fn nothing_is_started_where_nothing_is_installed() {
        let dir = stationd_helpers::testing::temp_dir("local");
        assert!(!Local::start(&dir).failed());
        let _ = std::fs::remove_dir_all(dir);
    }
}
