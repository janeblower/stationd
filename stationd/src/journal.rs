//! The daemon's log: stderr, plus the latest lines kept in memory for the web
//! UI so it never has to read a log file from flash.

use std::collections::VecDeque;
use std::sync::{Mutex, PoisonError};

const KEPT_LINES: usize = 300;

static RECENT: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());

pub fn log(msg: std::fmt::Arguments<'_>) {
    let now = jiff::Timestamp::now().strftime("%H:%M:%S%.3f");
    let line = format!("{now} {msg}");
    eprintln!("{line}");
    let mut recent = RECENT.lock().unwrap_or_else(PoisonError::into_inner);
    if recent.len() == KEPT_LINES {
        recent.pop_front();
    }
    recent.push_back(line);
}

/// The latest log lines, oldest first.
pub fn recent() -> Vec<String> {
    let recent = RECENT.lock().unwrap_or_else(PoisonError::into_inner);
    recent.iter().cloned().collect()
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
}
