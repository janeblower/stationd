//! Text recognized by the speaker's own offline recognizer.
//!
//! aliced never sends that text to the server, but maind logs it, a few
//! dozen milliseconds before aliced asks for the answer:
//!
//! ```text
//! [local_recognizer.cpp:197] LocalRecognizedPhrase: [что за окном]
//! [local_recognizer.cpp:198] Stats: {..."acoustic_score":-0.0682002,...
//! [local_request.cpp:222] operator() Vins.VoiceInput, messageId=0ec227ae-..., requestId=...
//! ```
//!
//! so following the log gives the text for free and about a second sooner
//! than cloud speech recognition.
//!
//! A phrase maind's own grammars answer, such as «сделай потише», never
//! reaches aliced; only the log tells of it:
//!
//! ```text
//! [local_stack.cpp:313] Response directives=[sound_quiter]; outputSpeech=
//! ```

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use tokio::sync::Notify;

const PHRASE: &str = "LocalRecognizedPhrase: [";
const SCORE: &str = "\"acoustic_score\":";
const REQUEST: &str = "Vins.VoiceInput, messageId=";
const ANSWERED: &str = "Response directives=[";
/// How a phrase recognized on the speaker shows in the log.
pub const ROUTE: &str = "local asr";
/// Phrases nobody asked for are dropped after this.
const KEEP: Duration = Duration::from_secs(60);
const POLL: Duration = Duration::from_millis(30);

/// One phrase the offline recognizer heard.
#[derive(Debug, Clone, PartialEq)]
pub struct Heard {
    pub text: String,
    /// Closer to zero is more confident.
    pub score: Option<f64>,
}

/// What a maind log line completes.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// A phrase and the request it belongs to.
    Heard(String, Heard),
    /// The last request, answered by maind itself with these directives.
    Answered(String, Heard, String),
}

/// Pairs maind log lines into requests and their phrases.
#[derive(Debug, Default)]
pub struct LogParser {
    pending: Option<Heard>,
    last: Option<(String, Heard)>,
}

impl LogParser {
    pub fn line(&mut self, line: &str) -> Option<Event> {
        if let Some(rest) = after(line, PHRASE) {
            let text = rest.rsplit_once(']').map_or(rest, |(text, _)| text);
            self.pending = Some(Heard {
                text: text.trim().to_owned(),
                score: None,
            });
        } else if let Some(rest) = after(line, SCORE) {
            let number: String = rest
                .chars()
                .take_while(|c| c.is_ascii_digit() || matches!(c, '-' | '+' | '.' | 'e' | 'E'))
                .collect();
            if let Some(heard) = &mut self.pending {
                heard.score = heard.score.or(number.parse().ok());
            }
        } else if let Some(rest) = after(line, REQUEST) {
            let id = rest.split([',', ' ']).next().unwrap_or_default();
            let heard = self.pending.take()?;
            if id.is_empty() {
                return None;
            }
            self.last = Some((id.to_owned(), heard.clone()));
            return Some(Event::Heard(id.to_owned(), heard));
        } else if let Some(rest) = after(line, ANSWERED) {
            let directives = rest.split_once(']').map_or(rest, |(d, _)| d).trim();
            if directives.is_empty() {
                return None;
            }
            let (id, heard) = self.last.take()?;
            return Some(Event::Answered(id, heard, directives.to_owned()));
        }
        None
    }
}

/// Words of the recognizer's `words.txt`, which lists `word id` per line.
pub fn command_words(list: &str) -> HashSet<String> {
    list.lines()
        .filter_map(|line| line.split_whitespace().next())
        .filter(|word| *word != "SIL")
        .map(str::to_owned)
        .collect()
}

/// Whether `heard` is trustworthy enough to skip cloud recognition: it
/// scores at least `min_score`, or `command_min_score` if it is two or more
/// command words.
pub fn accepts(
    heard: &Heard,
    (min_score, command_min_score): (f64, f64),
    commands: &HashSet<String>,
) -> bool {
    let Some(score) = heard.score else {
        return !heard.text.is_empty();
    };
    let words: Vec<&str> = heard.text.split_whitespace().collect();
    // A lone word at a low score is too often a fragment, such as «включи».
    let command = words.len() >= 2 && words.iter().all(|w| commands.contains(*w));
    !words.is_empty() && (score >= min_score || command && score >= command_min_score)
}

fn after<'a>(line: &'a str, marker: &str) -> Option<&'a str> {
    line.find(marker).map(|at| &line[at + marker.len()..])
}

/// Phrases by request id, filled from the log as it grows.
#[derive(Debug, Default)]
pub struct LocalAsr {
    heard: Mutex<HashMap<String, (Heard, Instant)>>,
    arrived: Notify,
}

impl LocalAsr {
    /// Starts following `log` on a background thread.
    pub fn follow(log: impl Into<PathBuf>) -> Arc<Self> {
        let asr = Arc::new(Self::default());
        let shared = asr.clone();
        let log = log.into();
        std::thread::spawn(move || follow(&log, &shared));
        asr
    }

    pub fn insert(&self, message_id: String, heard: Heard) {
        let now = Instant::now();
        let mut map = self.heard.lock().unwrap_or_else(PoisonError::into_inner);
        map.retain(|_, (_, at)| now.duration_since(*at) < KEEP);
        map.insert(message_id, (heard, now));
        drop(map);
        self.arrived.notify_waiters();
    }

    /// The phrase heard for `message_id`, waiting up to `patience` for it.
    pub async fn take(&self, message_id: &str, patience: Duration) -> Option<Heard> {
        let deadline = tokio::time::Instant::now() + patience;
        loop {
            let arrived = self.arrived.notified();
            if let Some((heard, _)) = self
                .heard
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(message_id)
            {
                return Some(heard);
            }
            tokio::time::timeout_at(deadline, arrived).await.ok()?;
        }
    }
}

/// Reads lines appended to `log`, following it across maind's rotation,
/// which renames the full file to `.1` and starts a new one.
fn follow(log: &Path, asr: &LocalAsr) {
    let mut parser = LogParser::default();
    let mut partial = Vec::new();
    let mut opened: Option<(File, u64)> = None;
    loop {
        let Some((file, read)) = &mut opened else {
            opened = File::open(log).ok().and_then(|mut f| {
                // Only phrases from now on matter.
                let end = f.seek(SeekFrom::End(0)).ok()?;
                Some((f, end))
            });
            std::thread::sleep(POLL);
            continue;
        };
        let mut chunk = Vec::new();
        if let Ok(n) = file.read_to_end(&mut chunk) {
            *read += n as u64;
        }
        partial.extend_from_slice(&chunk);
        while let Some(newline) = partial.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = partial.drain(..=newline).collect();
            match parser.line(&String::from_utf8_lossy(&line)) {
                Some(Event::Heard(id, heard)) => asr.insert(id, heard),
                // Shown in the panel's history like a request stationd answered.
                Some(Event::Answered(id, heard, directives)) => crate::journal::log(format_args!(
                    "{id}: speaker answered [{}] score {:?}: {directives}",
                    heard.text, heard.score
                )),
                None => {}
            }
        }
        let rotated =
            std::fs::metadata(log).map_or(true, |m| m.len() < *read || replaced(&m, file));
        if rotated {
            opened = File::open(log).ok().map(|f| (f, 0));
            partial.clear();
        }
        std::thread::sleep(POLL);
    }
}

/// Whether `path` now names another file than `open`: a new log written
/// fast at maind's start can outgrow the old read position before the poll.
#[cfg(unix)]
fn replaced(path: &std::fs::Metadata, open: &File) -> bool {
    use std::os::unix::fs::MetadataExt;
    open.metadata()
        .is_ok_and(|m| (m.dev(), m.ino()) != (path.dev(), path.ino()))
}

#[cfg(not(unix))]
fn replaced(_: &std::fs::Metadata, _: &File) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    const PHRASE_LINE: &str = "[998:1033] [2026-12-02 13:44:22.598] [info] \
        [local_recognizer.cpp:197] LocalRecognizedPhrase: [что за окном]";
    const STATS_LINE: &str = "[998:1033] [2026-12-02 13:44:22.599] [info] \
        [local_recognizer.cpp:198] Stats: {\"id\":\"\",\"variants\":[{\"string\":\"что за окном\",\
        \"lm_score\":0,\"acoustic_score\":-0.0682002,\"sil_count\":3}]}";
    const REQUEST_LINE: &str = "[998:1087] [2026-12-02 13:44:22.599] [info] \
        [local_request.cpp:222] operator() Vins.VoiceInput, \
        messageId=0ec227ae-873b-4e93-bf12-7faaddc27bd4, requestId=35581c18";

    fn heard(text: &str, score: Option<f64>) -> Heard {
        Heard {
            text: text.into(),
            score,
        }
    }

    #[test]
    fn pairs_the_phrase_with_its_request() {
        let mut p = LogParser::default();
        assert_eq!(p.line(PHRASE_LINE), None);
        assert_eq!(p.line(STATS_LINE), None);
        assert_eq!(p.line("[info] unrelated"), None);
        assert_eq!(
            p.line(REQUEST_LINE),
            Some(Event::Heard(
                "0ec227ae-873b-4e93-bf12-7faaddc27bd4".into(),
                heard("что за окном", Some(-0.0682002))
            ))
        );
        assert_eq!(p.line(REQUEST_LINE), None, "one phrase, one request");
    }

    #[test]
    fn a_request_maind_answered_itself_is_reported_once() {
        let answered = "[27190:27208] [2026-12-07 14:39:31.230] [info]             [local_stack.cpp:313] Response directives=[sound_quiter]; outputSpeech=";
        let mut p = LogParser::default();
        p.line(PHRASE_LINE);
        p.line(STATS_LINE);
        p.line(REQUEST_LINE);
        assert_eq!(
            p.line(answered),
            Some(Event::Answered(
                "0ec227ae-873b-4e93-bf12-7faaddc27bd4".into(),
                heard("что за окном", Some(-0.0682002)),
                "sound_quiter".into()
            ))
        );
        assert_eq!(p.line(answered), None);
        p.line(PHRASE_LINE);
        p.line(REQUEST_LINE);
        assert_eq!(
            p.line("[local_stack.cpp:313] Response directives=[]; outputSpeech="),
            None
        );
    }

    #[test]
    fn short_commands_of_two_words_are_trusted_at_a_lower_score() {
        let settings = crate::config::LocalAsr::default();
        let commands = command_words(
            "SIL 0
стоп 12
выключи 19
свет 20
SIL 22
",
        );
        assert_eq!(commands.len(), 3);
        let thresholds = (settings.min_score, settings.command_min_score);
        let accepts = |text, score| accepts(&heard(text, score), thresholds, &commands);
        assert!(accepts("выключи все выключатели света в доме", Some(-0.77)));
        assert!(!accepts(
            "поставь всем светильником красный цвет",
            Some(-0.81)
        ));
        assert!(accepts("выключи свет", Some(-2.0)));
        assert!(!accepts("выключи свет", Some(-3.9)));
        assert!(
            !accepts("стоп", Some(-3.13)),
            "one word needs the normal score"
        );
        assert!(!accepts("выключи", Some(-1.447)));
        assert!(accepts("стоп", Some(-0.5)));
        assert!(!accepts("почему небо голубое", Some(-1.18)));
        assert!(accepts("привет", None));
        assert!(!accepts("", Some(0.0)));
    }

    #[test]
    fn empty_phrase_and_missing_stats_are_kept_as_is() {
        let mut p = LogParser::default();
        p.line("[local_recognizer.cpp:197] LocalRecognizedPhrase: []");
        let Some(Event::Heard(_, h)) = p.line(REQUEST_LINE) else {
            panic!("no request");
        };
        assert_eq!(h, heard("", None));
    }

    #[tokio::test]
    async fn take_waits_for_a_phrase_that_is_late() {
        let asr = Arc::new(LocalAsr::default());
        let later = asr.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            later.insert("id".into(), heard("привет", None));
        });
        let got = asr.take("id", Duration::from_secs(2)).await;
        assert_eq!(got, Some(heard("привет", None)));
        assert_eq!(asr.take("id", Duration::from_millis(10)).await, None);
    }

    #[test]
    fn follows_the_log_across_rotation() {
        let dir = std::env::temp_dir().join(format!("stationd-asr-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("maind.log");
        std::fs::write(&log, format!("{PHRASE_LINE}\n{REQUEST_LINE}\n")).unwrap();
        let asr = LocalAsr::follow(&log);
        std::thread::sleep(POLL * 4);

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        let id = "0ec227ae-873b-4e93-bf12-7faaddc27bd4";
        let wait = Duration::from_secs(2);
        assert_eq!(
            rt.block_on(asr.take(id, POLL * 3)),
            None,
            "what was logged before start is ignored"
        );

        let mut f = std::fs::OpenOptions::new().append(true).open(&log).unwrap();
        writeln!(f, "{PHRASE_LINE}\n{REQUEST_LINE}").unwrap();
        assert!(rt.block_on(asr.take(id, wait)).is_some());

        std::fs::rename(&log, dir.join("maind.log.1")).unwrap();
        let next = REQUEST_LINE.replace("0ec227ae", "11111111");
        std::fs::write(&log, format!("{PHRASE_LINE}\n{next}\n")).unwrap();
        let rotated = rt.block_on(asr.take("11111111-873b-4e93-bf12-7faaddc27bd4", wait));
        assert_eq!(rotated.map(|h| h.text), Some("что за окном".into()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn follows_a_new_log_already_longer_than_the_old_one() {
        let dir = std::env::temp_dir().join(format!("stationd-asr-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("maind.log");
        std::fs::write(
            &log, "start
",
        )
        .unwrap();
        let asr = LocalAsr::follow(&log);
        std::thread::sleep(POLL * 4);

        let next = dir.join("maind.log.new");
        std::fs::write(
            &next,
            format!(
                "{STATS_LINE}
{PHRASE_LINE}
{REQUEST_LINE}
"
            ),
        )
        .unwrap();
        std::fs::rename(&log, dir.join("maind.log.1")).unwrap();
        std::fs::rename(&next, &log).unwrap();

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        let id = "0ec227ae-873b-4e93-bf12-7faaddc27bd4";
        let got = rt.block_on(asr.take(id, Duration::from_secs(2)));
        assert_eq!(got.map(|h| h.text), Some("что за окном".into()));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
