//! The time of a speaker whose clock starts wrong. TLS fails until it is about
//! right, and NTP may be blocked: the `Date` of a plain HTTP answer sets the
//! clock then. Nobody vouches for that answer, so it is asked for only while
//! NTP has not set the clock.

use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use jiff::civil::DateTime;
use jiff::tz::TimeZone;
use reqwest::header::DATE;
use stationd_helpers::http::client;
use stationd_helpers::journal::{Edge, log};
use tokio::time::sleep;

const URLS: [&str; 2] = [
    "http://www.google.com/generate_204",
    "http://cp.cloudflare.com/generate_204",
];
const NTP_WAIT: Duration = Duration::from_secs(20);
const RETRY_EVERY: Duration = Duration::from_secs(30);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(4);
/// 2024-01-01: a clock before it is surely wrong.
const SANE: u64 = 1_704_067_200;
/// A date further ahead is left for NTP to confirm.
const MAX_STEP: u64 = 366 * 24 * 3600;

/// The boot scripts, the stock ones too, never start the clock behind it.
const MONOTONIC_TIME: &str = "/data/quasar/data/monotonic_time";
const SAVE_EVERY: Duration = Duration::from_secs(3600);

/// For ever: sets the clock from an HTTP `Date` when NTP is dead, and keeps
/// the file the clock starts from after a reboot.
pub async fn keep_time() {
    tokio::join!(set_without_ntp(), save_for_ever());
}

async fn set_without_ntp() {
    sleep(NTP_WAIT).await;
    while !synchronized() {
        let Some(then) = http_time(&URLS).await else {
            sleep(RETRY_EVERY).await;
            continue;
        };
        let now = seconds(SystemTime::now());
        if synchronized() || !worth_stepping(now, then) {
            return;
        }
        return match set_clock(then) {
            Ok(()) => {
                log(format_args!("time: no NTP, set from {now} to {then}"));
                let _ = tokio::task::spawn_blocking(move || {
                    save(
                        Path::new(MONOTONIC_TIME),
                        UNIX_EPOCH + Duration::from_secs(then),
                    )
                })
                .await;
            }
            Err(err) => log(format_args!("time: {err}")),
        };
    }
}

async fn save_for_ever() {
    let failing = Edge::new(MONOTONIC_TIME);
    loop {
        // On flash: a stalled write must not hold a runtime worker.
        let save = || save(Path::new(MONOTONIC_TIME), SystemTime::now());
        if let Ok(saved) = tokio::task::spawn_blocking(save).await {
            failing.note(&saved.map_err(|err| err.to_string()));
        }
        sleep(SAVE_EVERY).await;
    }
}

/// Not back: a clock that lost its time must not pull the file down.
fn save(path: &Path, now: SystemTime) -> std::io::Result<()> {
    let kept = std::fs::read_to_string(path)
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0);
    let now = seconds(now);
    if now <= kept {
        return Ok(());
    }
    std::fs::write(path, format!("{now}\n"))
}

fn seconds(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// The time by the first server that tells a sane one, in Unix seconds.
async fn http_time(urls: &[&str]) -> Option<u64> {
    for url in urls {
        let asked = client().head(*url).timeout(REQUEST_TIMEOUT).send().await;
        let date = asked
            .ok()
            .and_then(|r| parse(r.headers().get(DATE)?.to_str().ok()?));
        if let Some(date) = date.filter(|date| *date >= SANE) {
            return Some(date);
        }
    }
    None
}

fn parse(date: &str) -> Option<u64> {
    let date = DateTime::strptime("%a, %d %b %Y %H:%M:%S GMT", date).ok()?;
    let date = date.to_zoned_datetime(TimeZone::UTC).ok()?;
    date.timestamp().as_second().try_into().ok()
}

/// Whether a clock at `now` may be moved to `then`: forward only, and not
/// absurdly far unless it is surely wrong.
fn worth_stepping(now: u64, then: u64) -> bool {
    now < SANE || (now + 2..=now + MAX_STEP).contains(&then)
}

/// Whether NTP keeps the clock, by the kernel's word.
#[cfg(target_os = "linux")]
fn synchronized() -> bool {
    // SAFETY: `timex` is plain data, and all zeroes ask to read only.
    let mut state: libc::timex = unsafe { std::mem::zeroed() };
    // SAFETY: `state` is a valid `timex` for the call to fill.
    let rc = unsafe { libc::adjtimex(&mut state) };
    rc >= 0 && state.status & libc::STA_UNSYNC == 0
}

#[cfg(not(target_os = "linux"))]
fn synchronized() -> bool {
    true
}

#[cfg(target_os = "linux")]
fn set_clock(seconds: u64) -> std::io::Result<()> {
    let time = libc::timespec {
        tv_sec: seconds as _,
        tv_nsec: 0,
    };
    // SAFETY: `time` is a valid `timespec`.
    match unsafe { libc::clock_settime(libc::CLOCK_REALTIME, &time) } {
        0 => Ok(()),
        _ => Err(std::io::Error::last_os_error()),
    }
}

#[cfg(not(target_os = "linux"))]
fn set_clock(_: u64) -> std::io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use stationd_helpers::testing::temp_dir;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;

    #[test]
    fn http_dates_are_understood() {
        assert_eq!(parse("Thu, 01 Jan 1970 00:00:00 GMT"), Some(0));
        assert_eq!(parse("Thu, 29 Feb 2024 23:59:59 GMT"), Some(1_709_251_199));
        assert_eq!(parse("Fri, 25 Dec 2026 12:30:45 PST"), None);
        assert_eq!(parse("not a date"), None);
    }

    #[test]
    fn the_clock_only_goes_forward_and_not_absurdly_far() {
        let now = 1_798_201_845;
        assert!(worth_stepping(now, now + 3600));
        assert!(!worth_stepping(now, now + 1), "close enough");
        assert!(!worth_stepping(now, now - 3600));
        assert!(!worth_stepping(now, now + 10 * MAX_STEP));
        assert!(worth_stepping(0, now), "a clock without a battery");
    }

    #[tokio::test]
    async fn the_first_sane_date_is_taken() {
        let server = MockServer::start().await;
        for (at, date) in [
            ("/old", "Thu, 01 Jan 1970 00:00:00 GMT"),
            ("/now", "Fri, 25 Dec 2026 12:30:45 GMT"),
        ] {
            let answer = ResponseTemplate::new(204).insert_header("Date", date);
            let mock = Mock::given(method("HEAD")).and(path(at));
            mock.respond_with(answer).mount(&server).await;
        }
        let [old, now] = ["/old", "/now"].map(|at| format!("{}{at}", server.uri()));
        assert_eq!(http_time(&[&old, &now]).await, Some(1_798_201_845));
        assert_eq!(http_time(&[&old]).await, None);
    }

    #[test]
    fn the_time_file_only_moves_forward() {
        let dir = temp_dir("time");
        let path = dir.join("monotonic_time");
        let saved = |at| {
            save(&path, UNIX_EPOCH + Duration::from_secs(at)).unwrap();
            std::fs::read_to_string(&path).unwrap()
        };
        assert_eq!(saved(1_800_000_000), "1800000000\n");
        assert_eq!(saved(100), "1800000000\n");
        assert_eq!(saved(1_800_003_600), "1800003600\n");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
