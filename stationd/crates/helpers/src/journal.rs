//! The daemon's log: a size-capped file once it is told where, else stderr,
//! plus the latest lines kept in memory.

use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{SyncSender, TrySendError};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use crate::lock;

const KEPT_LINES: usize = 300;
/// Rotated files kept besides the current one: `.1`, `.2`, `.3`.
pub(crate) const ROTATED: usize = 3;
const FILE_BYTES: u64 = 1024 * 1024;

/// Lines waiting for the file before new ones are dropped.
const QUEUED: usize = 1024;
const FLUSH_WAIT: Duration = Duration::from_secs(2);

static RECENT: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());
/// The file is written on a thread of its own: a write that stalls on
/// flash must not hold up the runtime's workers.
pub(crate) static WRITER: OnceLock<(PathBuf, SyncSender<Entry>)> = OnceLock::new();
static DROPPED: AtomicU64 = AtomicU64::new(0);

pub(crate) enum Entry {
    Line(String),
    Flushed(SyncSender<()>),
}

pub(crate) struct Sink {
    path: PathBuf,
    file: File,
    size: u64,
    max: u64,
}

impl Sink {
    pub(crate) fn open(path: PathBuf, max: u64) -> std::io::Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let file = OpenOptions::new().create(true).append(true).open(&path)?;
        let size = file.metadata()?.len();
        Ok(Self {
            path,
            file,
            size,
            max,
        })
    }

    pub(crate) fn write(&mut self, line: &str) {
        if self.size > 0 && self.size + line.len() as u64 + 1 > self.max {
            self.rotate();
        }
        if writeln!(self.file, "{line}").is_ok() {
            self.size += line.len() as u64 + 1;
        }
    }

    fn rotate(&mut self) {
        for n in (1..ROTATED).rev() {
            let _ = std::fs::rename(rotated(&self.path, n), rotated(&self.path, n + 1));
        }
        let reopened = std::fs::rename(&self.path, rotated(&self.path, 1))
            .and_then(|()| Self::open(self.path.clone(), self.max));
        match reopened {
            Ok(next) => *self = next,
            // The cap holds even when renaming fails.
            Err(_) => {
                let _ = self.file.set_len(0);
                self.size = 0;
            }
        }
    }
}

pub(crate) fn rotated(path: &Path, n: usize) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(format!(".{n}"));
    PathBuf::from(name)
}

/// Writes the log to `stationd.log` in `dir`; without it, as when the flash is
/// full, to stderr.
pub fn init(dir: &Path) {
    if let Err(err) = open(dir.join("stationd.log"), FILE_BYTES) {
        log(format_args!("journal: {}: {err}", dir.display()));
    }
}

pub(crate) fn open(path: PathBuf, max: u64) -> std::io::Result<()> {
    let mut sink = Sink::open(path.clone(), max)?;
    let (tx, rx) = std::sync::mpsc::sync_channel(QUEUED);
    std::thread::Builder::new()
        .name("journal".into())
        .spawn(move || {
            for entry in rx {
                match entry {
                    Entry::Line(line) => sink.write(&line),
                    Entry::Flushed(done) => {
                        let _ = done.send(());
                    }
                }
                let dropped = DROPPED.swap(0, Ordering::Relaxed);
                if dropped > 0 {
                    sink.write(&format!(
                        "journal: {dropped} lines dropped, the file lagged"
                    ));
                }
            }
        })?;
    let _ = WRITER.set((path, tx));
    Ok(())
}

/// Waits a little for the queued lines to reach the file, as before an exec.
pub fn flush() {
    let Some((_, tx)) = WRITER.get() else {
        return;
    };
    let (done, wait) = std::sync::mpsc::sync_channel(1);
    if tx.try_send(Entry::Flushed(done)).is_ok() {
        let _ = wait.recv_timeout(FLUSH_WAIT);
    }
}

/// Logs a failure that lasts once when it begins and once when it ends.
pub struct Edge {
    what: String,
    failing: Mutex<bool>,
}

impl Edge {
    pub fn new(what: &str) -> Self {
        Self {
            what: what.to_owned(),
            failing: Mutex::new(false),
        }
    }

    pub fn note(&self, result: &Result<(), String>) {
        if let Some(line) = self.line(result) {
            log(format_args!("{line}"));
        }
    }

    fn line(&self, result: &Result<(), String>) -> Option<String> {
        let failed = result.is_err();
        if std::mem::replace(&mut *lock(&self.failing), failed) == failed {
            return None;
        }
        Some(match result {
            Ok(()) => format!("{}: works again", self.what),
            Err(why) => format!("{}: {why}", self.what),
        })
    }
}

pub fn log(msg: std::fmt::Arguments<'_>) {
    let now = jiff::Timestamp::now().strftime("%H:%M:%S%.3f");
    let line = format!("{now} {msg}");
    match WRITER.get() {
        Some((_, tx)) => match tx.try_send(Entry::Line(line.clone())) {
            Ok(()) | Err(TrySendError::Disconnected(_)) => {}
            Err(TrySendError::Full(_)) => {
                DROPPED.fetch_add(1, Ordering::Relaxed);
            }
        },
        None => eprintln!("{line}"),
    }
    let mut recent = lock(&RECENT);
    if recent.len() == KEPT_LINES {
        recent.pop_front();
    }
    recent.push_back(line);
}

/// The latest log lines, oldest first.
pub fn recent() -> Vec<String> {
    lock(&RECENT).iter().cloned().collect()
}

/// About the last `bytes` of the log on disk across rotated files, oldest
/// line first, and whether more is left; the lines in memory without a file.
pub fn tail(bytes: u64) -> (Vec<String>, bool) {
    match WRITER.get() {
        Some((path, _)) => tail_of(path, bytes),
        None => (recent(), false),
    }
}

fn tail_of(path: &Path, bytes: u64) -> (Vec<String>, bool) {
    let mut chunks = Vec::new();
    let mut left = bytes;
    let mut more = false;
    let mut cut = false;
    for n in 0..=ROTATED {
        let file = if n == 0 {
            path.to_owned()
        } else {
            rotated(path, n)
        };
        let Ok(mut f) = File::open(&file) else {
            continue;
        };
        let len = f.metadata().map_or(0, |m| m.len());
        if left == 0 {
            more |= len > 0;
            break;
        }
        let take = len.min(left);
        let mut chunk = Vec::new();
        if f.seek(SeekFrom::Start(len - take)).is_ok()
            && f.take(take).read_to_end(&mut chunk).is_ok()
        {
            left -= take;
            cut = take < len;
            more |= cut;
            chunks.push(chunk);
        }
    }
    let mut all = Vec::new();
    for chunk in chunks.into_iter().rev() {
        all.extend(chunk);
    }
    let text = String::from_utf8_lossy(&all);
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    // The first line is cut mid-way when the window starts inside a file.
    if cut && !lines.is_empty() {
        lines.remove(0);
    }
    (lines, more)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::temp_dir;

    #[test]
    fn a_lasting_failure_is_told_once() {
        let edge = Edge::new("dns");
        let failed = Err("no answer".to_owned());
        assert_eq!(edge.line(&Ok(())), None);
        assert_eq!(edge.line(&failed).as_deref(), Some("dns: no answer"));
        assert_eq!(edge.line(&failed), None);
        assert_eq!(edge.line(&Ok(())).as_deref(), Some("dns: works again"));
    }

    #[test]
    fn keeps_a_bounded_tail() {
        for n in 0..KEPT_LINES + 5 {
            log(format_args!("journal test {n}"));
        }
        let lines = recent();
        assert_eq!(lines.len(), KEPT_LINES);
        let last = format!("journal test {}", KEPT_LINES + 4);
        assert!(lines.iter().any(|l| l.ends_with(&last)));
    }

    #[test]
    fn the_file_rotates_under_the_cap_and_is_read_back_across_files() {
        let dir = temp_dir("journal");
        let path = dir.join("stationd.log");
        let mut sink = Sink::open(path.clone(), 100).unwrap();
        for n in 0..50 {
            sink.write(&format!("line {n:02} padding"));
        }
        let sizes: Vec<u64> = [path.clone(), rotated(&path, 1), rotated(&path, 3)]
            .iter()
            .map(|p| std::fs::metadata(p).unwrap().len())
            .collect();
        assert!(sizes.iter().all(|s| *s <= 100), "{sizes:?}");
        assert!(!rotated(&path, 4).exists());

        let (all, more) = tail_of(&path, 10_000);
        assert!(!more);
        assert_eq!(all.last().unwrap(), "line 49 padding");
        let numbers: Vec<&str> = all.iter().map(|l| &l[5..7]).collect();
        let mut sorted = numbers.clone();
        sorted.sort_unstable();
        assert_eq!(numbers, sorted, "oldest first");

        let (some, more) = tail_of(&path, 50);
        assert!(more);
        assert!(!some.is_empty() && some.len() < all.len());
        assert!(some.iter().all(|l| l.starts_with("line ")), "{some:?}");
        assert_eq!(some.last(), all.last());

        let _ = Sink::open(path.clone(), 100).unwrap();
        assert_eq!(
            tail_of(&path, 10_000).0,
            all,
            "a reopened log keeps its lines"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
}
