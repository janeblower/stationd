//! The daemon's log: a size-capped file when `STATIOND_LOG` names one,
//! else stderr, plus the latest lines kept in memory.
//!
//! On the speaker the file lives in tmpfs, so the panel's history outlives
//! a restart of `stationd` but not a reboot, and the cap keeps it from
//! eating RAM.

use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

const KEPT_LINES: usize = 300;
/// Rotated files kept besides the current one: `.1`, `.2`, `.3`.
const ROTATED: usize = 3;
const DEFAULT_FILE_KB: u64 = 4096;

static RECENT: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());
static SINK: Mutex<Option<Sink>> = Mutex::new(None);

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
    let sink = Sink::open(PathBuf::from(path), kb * 1024)?;
    *lock(&SINK) = Some(sink);
    Ok(())
}

pub fn log(msg: std::fmt::Arguments<'_>) {
    let now = jiff::Timestamp::now().strftime("%H:%M:%S%.3f");
    let line = format!("{now} {msg}");
    match lock(&SINK).as_mut() {
        Some(sink) => sink.write(&line),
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
    let path = match lock(&SINK).as_ref() {
        Some(sink) => sink.path.clone(),
        None => return (recent(), false),
    };
    tail_of(&path, bytes)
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
}
