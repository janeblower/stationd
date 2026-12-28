//! CPU, RAM and NPU load of the speaker for the panel, sampled in the
//! background and kept in memory for the last few minutes.
//!
//! The NPU is measured by galcore interrupts, one per network run: the
//! driver's own `load` and the `On` time stay high while maind merely holds
//! a network open.

use std::collections::VecDeque;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use crate::journal::log;

const INTERVAL: Duration = Duration::from_secs(2);
/// Process RSS worth a warning, in kB: about twice what stationd takes on a
/// Station Midi with everything on.
pub const DEFAULT_RSS_LIMIT_KB: u64 = 128 * 1024;
/// Ten minutes of samples.
const KEPT: usize = 300;
/// NPU time of one network run: an encoder pass of speech recognition takes
/// 57–59 ms. The wake word check takes ~8 ms and is overestimated.
const NPU_RUN: Duration = Duration::from_millis(60);

static HISTORY: Mutex<VecDeque<Sample>> = Mutex::new(VecDeque::new());
static MEM_TOTAL_MB: Mutex<Option<u64>> = Mutex::new(None);

#[derive(Clone, Copy)]
struct Sample {
    /// Percent of all cores busy.
    cpu: Option<f64>,
    /// MB of RAM not available to new programs.
    ram_mb: Option<u64>,
    /// NPU network runs per second.
    npu: Option<f64>,
}

/// Cumulative counters read at one moment.
#[derive(Default)]
struct Counters {
    cpu: Option<(u64, u64)>,
    npu: Option<u64>,
}

/// Busy and total jiffies from the `cpu` line of `/proc/stat`.
fn parse_stat(text: &str) -> Option<(u64, u64)> {
    let line = text.lines().find(|l| l.starts_with("cpu "))?;
    // user nice system idle iowait irq softirq steal; guest is already in user.
    let fields: Vec<u64> = line
        .split_whitespace()
        .skip(1)
        .take(8)
        .map(str::parse)
        .collect::<Result<_, _>>()
        .ok()?;
    let total: u64 = fields.iter().sum();
    let idle = fields.get(3)? + fields.get(4).copied().unwrap_or(0);
    Some((total - idle, total))
}

/// `MemTotal` and `MemAvailable` in kB.
fn parse_meminfo(text: &str) -> Option<(u64, u64)> {
    let field = |name: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(name)?.strip_prefix(':'))
            .and_then(|rest| rest.split_whitespace().next()?.parse().ok())
    };
    Some((field("MemTotal")?, field("MemAvailable")?))
}

/// Interrupts of galcore summed over the cores.
fn parse_interrupts(text: &str) -> Option<u64> {
    let line = text.lines().find(|l| l.contains("galcore"))?;
    let counts = line.split_whitespace().skip(1);
    Some(counts.map_while(|f| f.parse::<u64>().ok()).sum())
}

fn mb(kb: u64) -> u64 {
    (kb + 512) / 1024
}

/// Estimated percent of the NPU busy at `runs` network runs per second.
fn npu_percent(runs: f64) -> f64 {
    (runs * NPU_RUN.as_secs_f64() * 1000.0).round().min(1000.0) / 10.0
}

fn percent(part: u64, whole: u64) -> Option<f64> {
    (whole > 0).then(|| (part as f64 * 1000.0 / whole as f64).round() / 10.0)
}

fn delta(before: Option<u64>, after: Option<u64>) -> Option<u64> {
    after?.checked_sub(before?)
}

fn sample(before: &Counters, after: &Counters, meminfo: Option<(u64, u64)>, secs: f64) -> Sample {
    let cpu = before
        .cpu
        .zip(after.cpu)
        .and_then(|((b0, t0), (b1, t1))| percent(b1.checked_sub(b0)?, t1.checked_sub(t0)?));
    Sample {
        cpu,
        ram_mb: meminfo.map(|(total, avail)| mb(total.saturating_sub(avail))),
        npu: delta(before.npu, after.npu).map(|n| (n as f64 * 10.0 / secs).round() / 10.0),
    }
}

fn read(path: &str) -> Option<String> {
    std::fs::read_to_string(path).ok()
}

fn counters() -> Counters {
    Counters {
        cpu: read("/proc/stat").as_deref().and_then(parse_stat),
        npu: read("/proc/interrupts")
            .as_deref()
            .and_then(parse_interrupts),
    }
}

/// Samples the load every [`INTERVAL`] for as long as the daemon runs.
pub async fn watch() {
    let mut tick = tokio::time::interval(INTERVAL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    tick.tick().await;
    let mut before = counters();
    let mut at = tokio::time::Instant::now();
    loop {
        tick.tick().await;
        let after = counters();
        let now = tokio::time::Instant::now();
        let meminfo = read("/proc/meminfo").as_deref().and_then(parse_meminfo);
        let s = sample(&before, &after, meminfo, (now - at).as_secs_f64());
        *MEM_TOTAL_MB.lock().unwrap_or_else(PoisonError::into_inner) = meminfo.map(|m| mb(m.0));
        let mut history = HISTORY.lock().unwrap_or_else(PoisonError::into_inner);
        if history.len() == KEPT {
            history.pop_front();
        }
        history.push_back(s);
        drop(history);
        (before, at) = (after, now);
    }
}

/// Resident set size in kB parsed from `/proc/self/statm` (2nd column is RSS in pages).
fn parse_statm_rss_kb(text: &str, page_size_bytes: u64) -> Option<u64> {
    let rss_pages: u64 = text.split_whitespace().nth(1)?.parse().ok()?;
    Some((rss_pages * page_size_bytes) / 1024)
}

/// Current process RSS in kB on Linux (returns `None` on non-Linux or unreadable `/proc`).
pub fn self_rss_kb() -> Option<u64> {
    #[cfg(target_os = "linux")]
    // SAFETY: `sysconf` only reads a constant of the system.
    let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(4096) as u64;
    #[cfg(not(target_os = "linux"))]
    let page_size = 4096u64;
    read("/proc/self/statm")
        .as_deref()
        .and_then(|s| parse_statm_rss_kb(s, page_size))
}

/// Says once that the process has kept over `limit_kb` for `checks` checks in
/// a row, and once that it is back under.
pub async fn watch_rss(limit_kb: u64, period: Duration, checks: usize) {
    let mut tick = tokio::time::interval(period);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut over = Over::default();
    loop {
        tick.tick().await;
        let Some(rss) = self_rss_kb() else { continue };
        match over.check(rss > limit_kb, checks) {
            Some(true) => log(format_args!("sysload: RSS {rss} kB, over {limit_kb} kB")),
            Some(false) => log(format_args!(
                "sysload: RSS {rss} kB, back under {limit_kb} kB"
            )),
            None => {}
        }
    }
}

#[derive(Default)]
struct Over {
    streak: usize,
    said: bool,
}

impl Over {
    /// What to say after a check, if anything: over the limit or back under.
    fn check(&mut self, over: bool, checks: usize) -> Option<bool> {
        self.streak = if over { self.streak + 1 } else { 0 };
        let now = if over {
            self.said || self.streak >= checks
        } else {
            false
        };
        (std::mem::replace(&mut self.said, now) != now).then_some(now)
    }
}

/// The samples, oldest first, for `GET /api/load`.
pub fn view() -> serde_json::Value {
    let history = HISTORY.lock().unwrap_or_else(PoisonError::into_inner);
    let column = |f: fn(&Sample) -> Option<f64>| history.iter().map(f).collect::<Vec<_>>();
    serde_json::json!({
        "interval_s": INTERVAL.as_secs(),
        "kept": KEPT,
        "mem_total_mb": *MEM_TOTAL_MB.lock().unwrap_or_else(PoisonError::into_inner),
        "self_rss_kb": self_rss_kb(),
        "cpu": column(|s| s.cpu),
        "ram_mb": history.iter().map(|s| s.ram_mb).collect::<Vec<_>>(),
        "npu": column(|s| s.npu.map(npu_percent)),
        "npu_runs": column(|s| s.npu),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const STAT: &str = "cpu  8774774 0 1348379 21055717 2167 317493 53965 0 0 0\n\
                        cpu0 1951852 0 280368 5534735 488 109877 16393 0 0 0\n";
    const MEMINFO: &str = "MemTotal:         997788 kB\nMemFree:          215984 kB\n\
                           MemAvailable:     591804 kB\n";
    const INTERRUPTS: &str = "           CPU0       CPU1       CPU2       CPU3\n \
         11:    1234567    2345678    3456789    4567890     GIC-0  27 Level     arch_timer\n \
         19:       8773          2          0          1     GIC-0 160 Level     galcore:0\n";

    #[test]
    fn parses_proc_files() {
        let total = 8774774 + 1348379 + 21055717 + 2167 + 317493 + 53965;
        assert_eq!(parse_stat(STAT), Some((total - 21055717 - 2167, total)));
        assert_eq!(parse_meminfo(MEMINFO), Some((997788, 591804)));
        assert_eq!(parse_interrupts(INTERRUPTS), Some(8776));
        assert_eq!(parse_interrupts("19: 1 2 GIC-0 160 Level other\n"), None);
        assert_eq!(parse_stat("intr 1 2\n"), None);
        assert_eq!(parse_meminfo("MemTotal: 1 kB\n"), None);
    }

    #[test]
    fn samples_deltas() {
        let before = Counters {
            cpu: Some((100, 1000)),
            npu: Some(50),
        };
        let after = Counters {
            cpu: Some((350, 2000)),
            npu: Some(55),
        };
        let s = sample(&before, &after, Some((997788, 591804)), 2.0);
        assert_eq!(s.cpu, Some(25.0));
        assert_eq!(s.ram_mb, Some(396));
        assert_eq!(s.npu, Some(2.5));
    }

    #[test]
    fn missing_or_reset_counters_give_no_value() {
        let before = Counters {
            cpu: Some((100, 1000)),
            npu: Some(50),
        };
        let s = sample(&before, &Counters::default(), None, 2.0);
        assert_eq!((s.cpu, s.ram_mb, s.npu), (None, None, None));
        let reset = Counters {
            cpu: Some((100, 1000)),
            npu: Some(3),
        };
        assert_eq!(sample(&before, &reset, None, 2.0).npu, None);
        assert_eq!(sample(&before, &before, None, 2.0).cpu, None);
    }

    #[test]
    fn estimates_npu_busy_from_runs() {
        assert_eq!(npu_percent(0.0), 0.0);
        assert_eq!(npu_percent(2.5), 15.0);
        assert_eq!(npu_percent(16.0), 96.0);
        assert_eq!(npu_percent(40.0), 100.0);
        assert_eq!(mb(997788), 974);
        assert_eq!(
            parse_statm_rss_kb("12345 4096 1024 10 0 2048 0\n", 4096),
            Some(16_384)
        );
        assert_eq!(parse_statm_rss_kb("bad", 4096), None);
    }

    #[test]
    fn a_lasting_excess_is_said_once() {
        let mut over = Over::default();
        let checks = [true, true, false, true, true, true, true, false, false];
        let said: Vec<_> = checks.iter().map(|&o| over.check(o, 3)).collect();
        let mut want = [None; 9];
        want[5] = Some(true);
        want[7] = Some(false);
        assert_eq!(said, want);
    }
}
