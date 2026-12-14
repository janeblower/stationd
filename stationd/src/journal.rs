//! The daemon's log: a size-capped file when `STATIOND_LOG` names one,
//! else stderr, plus the latest lines kept in memory.
//!
//! On the speaker the file lives in tmpfs, so the panel's history outlives
//! a restart of `stationd` but not a reboot, and the cap keeps it from
//! eating RAM.

use std::collections::{HashSet, VecDeque};
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{SyncSender, TrySendError};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::Duration;

const KEPT_LINES: usize = 300;
/// Rotated files kept besides the current one: `.1`, `.2`, `.3`.
const ROTATED: usize = 3;
const DEFAULT_FILE_KB: u64 = 4096;
/// Read from the end of a file at a time when paging through talks.
const CHUNK: u64 = 64 * 1024;

/// Lines waiting for the file before new ones are dropped.
const QUEUED: usize = 1024;
const FLUSH_WAIT: Duration = Duration::from_secs(2);

static RECENT: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());
/// The file is written on a thread of its own: a write that stalls on
/// flash must not hold up the runtime's workers.
static WRITER: OnceLock<(PathBuf, SyncSender<Entry>)> = OnceLock::new();
static DROPPED: AtomicU64 = AtomicU64::new(0);

enum Entry {
    Line(String),
    Flushed(SyncSender<()>),
}

struct Sink {
    path: PathBuf,
    file: File,
    size: u64,
    max: u64,
}

impl Sink {
    fn open(path: PathBuf, max: u64) -> std::io::Result<Self> {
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

    fn write(&mut self, line: &str) {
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

fn rotated(path: &Path, n: usize) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(format!(".{n}"));
    PathBuf::from(name)
}

/// Writes the log to `STATIOND_LOG`, rotating each file at `STATIOND_LOG_KB`
/// kilobytes (default 4096) and keeping three rotated files.
pub fn to_file_from_env() -> std::io::Result<()> {
    let Some(path) = std::env::var_os("STATIOND_LOG") else {
        return Ok(());
    };
    let kb = std::env::var("STATIOND_LOG_KB")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|kb| *kb > 0)
        .unwrap_or(DEFAULT_FILE_KB);
    let path = PathBuf::from(path);
    let mut sink = Sink::open(path.clone(), kb * 1024)?;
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

/// The lines of up to `n` requests older than request `before` (the newest
/// without it), oldest line first, and the request to page on from when
/// older ones are left. Reads the log from its end, so a page costs about
/// what lies between it and the end.
pub fn talks(n: usize, before: Option<&str>) -> (Vec<String>, Option<String>) {
    match WRITER.get() {
        Some((path, _)) => page(lines_back(path), n, before),
        None => page(recent().into_iter().rev(), n, before),
    }
}

/// `newest_first` cut into a page of `n` requests, by the request id that
/// heads each line; lines of no request are left out.
fn page(
    newest_first: impl Iterator<Item = String>,
    n: usize,
    before: Option<&str>,
) -> (Vec<String>, Option<String>) {
    let mut skipping = before.is_some();
    let mut newer: HashSet<String> = HashSet::new();
    let mut picked: Vec<String> = Vec::new();
    let mut lines = Vec::new();
    for line in newest_first {
        let Some(id) = request_id(&line) else {
            continue;
        };
        if skipping {
            skipping = Some(id) != before;
            newer.insert(id.to_owned());
            continue;
        }
        if newer.contains(id) {
            continue;
        }
        if !picked.iter().any(|p| p == id) {
            if picked.len() == n {
                lines.reverse();
                return (lines, picked.pop());
            }
            picked.push(id.to_owned());
        }
        lines.push(line);
    }
    lines.reverse();
    (lines, None)
}

/// The request id after a line's time stamp: a UUID before `": "`.
fn request_id(line: &str) -> Option<&str> {
    let (_, rest) = line.split_once(' ')?;
    let (head, _) = rest.split_once(": ")?;
    let uuid = head.len() == 36
        && head.chars().all(|c| c.is_ascii_hexdigit() || c == '-')
        && head.matches('-').count() == 4;
    uuid.then_some(head)
}

/// Every line on disk, newest first: the current file, then `.1`, `.2`, `.3`.
fn lines_back(path: &Path) -> impl Iterator<Item = String> + use<> {
    let files: Vec<PathBuf> = (0..=ROTATED)
        .map(|n| {
            if n == 0 {
                path.to_owned()
            } else {
                rotated(path, n)
            }
        })
        .collect();
    files
        .into_iter()
        .filter_map(|f| Backwards::open(&f))
        .flatten()
}

/// One file's lines from its end, read a chunk at a time.
struct Backwards {
    file: File,
    pos: u64,
    /// The start of a line whose beginning is in the chunk not read yet.
    partial: Vec<u8>,
    lines: Vec<String>,
}

impl Backwards {
    fn open(path: &Path) -> Option<Self> {
        let file = File::open(path).ok()?;
        let pos = file.metadata().ok()?.len();
        Some(Self {
            file,
            pos,
            partial: Vec::new(),
            lines: Vec::new(),
        })
    }

    fn read_chunk(&mut self) -> Option<Vec<u8>> {
        let take = CHUNK.min(self.pos);
        self.file.seek(SeekFrom::Start(self.pos - take)).ok()?;
        let mut chunk = Vec::with_capacity(usize::try_from(take).ok()?);
        (&mut self.file).take(take).read_to_end(&mut chunk).ok()?;
        self.pos -= take;
        chunk.append(&mut self.partial);
        Some(chunk)
    }
}

impl Iterator for Backwards {
    type Item = String;

    fn next(&mut self) -> Option<String> {
        loop {
            if let Some(line) = self.lines.pop() {
                return Some(line);
            }
            if self.pos == 0 {
                let last = std::mem::take(&mut self.partial);
                return (!last.is_empty()).then(|| String::from_utf8_lossy(&last).into_owned());
            }
            let chunk = self.read_chunk()?;
            let whole = match chunk.iter().position(|b| *b == b'\n') {
                Some(at) if self.pos > 0 => {
                    self.partial = chunk[..at].to_vec();
                    &chunk[at + 1..]
                }
                Some(_) => &chunk[..],
                None => {
                    self.partial = chunk;
                    continue;
                }
            };
            self.lines = whole
                .split(|b| *b == b'\n')
                .filter(|l| !l.is_empty())
                .map(|l| String::from_utf8_lossy(l).into_owned())
                .collect();
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let dir = std::env::temp_dir().join(format!("stationd-journal-{}", uuid::Uuid::new_v4()));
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

    const A: &str = "11111111-0000-4000-8000-00000000000a";
    const B: &str = "22222222-0000-4000-8000-00000000000b";
    const C: &str = "33333333-0000-4000-8000-00000000000c";

    #[test]
    fn talks_are_paged_backwards_across_a_rotation() {
        let dir = std::env::temp_dir().join(format!("stationd-talks-{}", uuid::Uuid::new_v4()));
        let path = dir.join("stationd.log");
        // Small files and a long line: talks and chunks straddle file ends.
        let mut sink = Sink::open(path.clone(), 400).unwrap();
        let long = "x".repeat(150);
        for (i, id) in [A, B, C].iter().enumerate() {
            sink.write(&format!(
                "10:00:0{i}.000 {id}: stt 5 ms via local asr: фраза {i}"
            ));
            sink.write("10:00:00.500 balance openrouter: 9.4");
            sink.write(&format!("10:00:0{i}.100 {id}: llm 1 ms via x: {long}"));
            sink.write(&format!("10:00:0{i}.200 {id}: done in 9 ms"));
        }
        assert!(rotated(&path, 1).exists() && rotated(&path, 2).exists());

        let (newest, older) = page(lines_back(&path), 1, None);
        assert_eq!(newest.len(), 3, "{newest:?}");
        assert!(newest.iter().all(|l| l.contains(C)));
        assert_eq!(older.as_deref(), Some(C));

        let (two, older) = page(lines_back(&path), 2, Some(C));
        assert_eq!(two.len(), 6, "{two:?}");
        assert!(two[0].contains(A) && two[0].contains("фраза 0"));
        assert!(two[5].contains(B) && two[5].ends_with("done in 9 ms"));
        assert_eq!(older, None);

        let (none, _) = page(lines_back(&path), 5, Some(A));
        assert!(none.is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_file_reads_backwards_the_same_as_forwards() {
        let dir = std::env::temp_dir().join(format!("stationd-back-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("f.log");
        let lines: Vec<String> = (0..20_000).map(|n| format!("строка {n}")).collect();
        std::fs::write(&path, lines.join("\n") + "\n").unwrap();
        let mut back: Vec<String> = Backwards::open(&path).unwrap().collect();
        back.reverse();
        assert_eq!(back, lines);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
