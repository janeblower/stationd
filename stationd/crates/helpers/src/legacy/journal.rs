//! The requests the panel still reads out of the log's text.

use std::collections::HashSet;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use crate::journal::{ROTATED, WRITER, open, recent, rotated};

const DEFAULT_FILE_KB: u64 = 4096;
/// Read from the end of a file at a time.
const CHUNK: u64 = 64 * 1024;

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
    open(PathBuf::from(path), kb * 1024)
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::journal::Sink;
    use crate::testing::temp_dir;

    const A: &str = "11111111-0000-4000-8000-00000000000a";
    const B: &str = "22222222-0000-4000-8000-00000000000b";
    const C: &str = "33333333-0000-4000-8000-00000000000c";

    #[test]
    fn talks_are_paged_backwards_across_a_rotation() {
        let dir = temp_dir("talks");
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
        let dir = temp_dir("back");
        let path = dir.join("f.log");
        let lines: Vec<String> = (0..20_000).map(|n| format!("строка {n}")).collect();
        std::fs::write(&path, lines.join("\n") + "\n").unwrap();
        let mut back: Vec<String> = Backwards::open(&path).unwrap().collect();
        back.reverse();
        assert_eq!(back, lines);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
