//! Stock `maind` `ntpd` HTTP-Date time synchronization fallback
//! (`quasar.cfg` `ntpd.timeOverHttpUrl = "http://scbh.yandex.net/generate_204"`).
//!
//! Embedded speakers without a battery-backed RTC boot with a stale clock
//! (`monotonic_time`). If UDP NTP (port 123) is blocked, TLS handshakes may
//! fail until wall time is roughly valid. The RFC 7231 `Date` header of a
//! plain HTTP `generate_204` bootstraps the clock then. Nobody vouches for
//! that answer, so it is asked for only when NTP has not set the clock.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use stationd_helpers::journal::log;

/// Default plain-HTTP endpoints (same order as `quasar.cfg`).
pub const TIME_HTTP_URLS: &[&str] = &[
    "http://scbh.yandex.net/generate_204",
    "http://www.google.com/generate_204",
];

const NTP_WAIT: Duration = Duration::from_secs(20);
/// A date further ahead is left for NTP to confirm.
const MAX_STEP: u64 = 366 * 24 * 3600;
const RETRY_EVERY: Duration = Duration::from_secs(30);
const MAX_ATTEMPTS: usize = 20;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(4);
/// Any wall time earlier than 2024-01-01 is definitely unsynchronized.
const SANE_MIN_EPOCH: u64 = 1_704_067_200;

/// Parses an RFC 7231 IMF-fixdate header value (`"Fri, 25 Dec 2026 12:30:00 GMT"`)
/// into Unix epoch seconds (UTC).
pub fn parse_http_date(header: &str) -> Option<u64> {
    // Format: "Dow, DD Mon YYYY HH:MM:SS GMT"
    let after_comma = header.split_once(',')?.1.trim();
    let mut parts = after_comma.split_whitespace();
    let day: u32 = parts.next()?.parse().ok()?;
    let month_str = parts.next()?;
    let year: i64 = parts.next()?.parse().ok()?;
    let time_str = parts.next()?;
    let tz = parts.next()?;
    if !tz.eq_ignore_ascii_case("GMT") && !tz.eq_ignore_ascii_case("UTC") {
        return None;
    }
    let month: u32 = match month_str {
        "Jan" => 1,
        "Feb" => 2,
        "Mar" => 3,
        "Apr" => 4,
        "May" => 5,
        "Jun" => 6,
        "Jul" => 7,
        "Aug" => 8,
        "Sep" => 9,
        "Oct" => 10,
        "Nov" => 11,
        "Dec" => 12,
        _ => return None,
    };
    let mut hms = time_str.split(':');
    let hour: u32 = hms.next()?.parse().ok()?;
    let min: u32 = hms.next()?.parse().ok()?;
    let sec: u32 = hms.next()?.parse().ok()?;
    if !(1..=31).contains(&day) || hour > 23 || min > 59 || sec > 60 || year < 1970 {
        return None;
    }
    let days = days_from_civil(year, month, day)?;
    let total = days
        .checked_mul(86_400)?
        .checked_add(i64::from(hour) * 3600 + i64::from(min) * 60 + i64::from(sec))?;
    u64::try_from(total).ok()
}

/// Howard Hinnant's civil-from-days inverse: days since 1970-01-01.
fn days_from_civil(year: i64, month: u32, day: u32) -> Option<i64> {
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let m = i64::from(month);
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some(era * 146_097 + doe - 719_468)
}

/// Queries the first responsive plain-HTTP endpoint and returns its UTC `Date`
/// header as Unix seconds.
pub async fn fetch_http_time(client: &reqwest::Client, urls: &[&str]) -> Option<u64> {
    for &url in urls {
        let Ok(resp) = client.head(url).timeout(REQUEST_TIMEOUT).send().await else {
            continue;
        };
        if let Some(date_hdr) = resp.headers().get(reqwest::header::DATE)
            && let Ok(text) = date_hdr.to_str()
            && let Some(secs) = parse_http_date(text)
            && secs >= SANE_MIN_EPOCH
        {
            return Some(secs);
        }
    }
    None
}

/// Whether a clock at `now` may be moved to `then`: forward only, and not
/// absurdly far unless it is surely wrong.
fn worth_stepping(now: u64, then: u64) -> bool {
    now < SANE_MIN_EPOCH || (now + 2..=now + MAX_STEP).contains(&then)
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
fn set_system_clock(epoch_secs: u64) -> std::io::Result<()> {
    let ts = libc::timespec {
        tv_sec: epoch_secs as _,
        tv_nsec: 0,
    };
    // SAFETY: `ts` is a valid initialized `libc::timespec`.
    match unsafe { libc::clock_settime(libc::CLOCK_REALTIME, &ts) } {
        0 => Ok(()),
        _ => Err(std::io::Error::last_os_error()),
    }
}

#[cfg(not(target_os = "linux"))]
fn set_system_clock(_epoch_secs: u64) -> std::io::Result<()> {
    Ok(())
}

/// Background boot helper: sets the clock by an HTTP `Date` if NTP does not.
pub async fn sync_on_boot() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let Ok(client) = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
    else {
        return;
    };
    tokio::time::sleep(NTP_WAIT).await;
    for _ in 0..MAX_ATTEMPTS {
        if synchronized() {
            return;
        }
        let Some(then) = fetch_http_time(&client, TIME_HTTP_URLS).await else {
            tokio::time::sleep(RETRY_EVERY).await;
            continue;
        };
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        if synchronized() || !worth_stepping(now, then) {
            return;
        }
        match set_system_clock(then) {
            Ok(()) => log(format_args!(
                "time_sync: no NTP, clock set from {now} to {then} by HTTP"
            )),
            Err(err) => log(format_args!("time_sync: clock_settime: {err}")),
        }
        return;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::method;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[test]
    fn parses_rfc7231_http_dates() {
        assert_eq!(parse_http_date("Thu, 01 Jan 1970 00:00:00 GMT"), Some(0));
        assert_eq!(
            parse_http_date("Fri, 25 Dec 2026 12:30:45 GMT"),
            Some(1_798_201_845)
        );
        assert_eq!(
            parse_http_date("Mon, 29 Feb 2024 23:59:59 GMT"),
            Some(1_709_251_199)
        );
        assert_eq!(parse_http_date("not a date"), None);
        assert_eq!(parse_http_date("Fri, 25 Dec 2026 12:30:45 PST"), None);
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
    async fn fetches_date_header_from_http_endpoint() {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let server = MockServer::start().await;
        Mock::given(method("HEAD"))
            .respond_with(
                ResponseTemplate::new(204).insert_header("Date", "Fri, 25 Dec 2026 12:30:45 GMT"),
            )
            .mount(&server)
            .await;
        let client = reqwest::Client::new();
        let url = format!("{}/generate_204", server.uri());
        let got = fetch_http_time(&client, &[url.as_str()]).await;
        assert_eq!(got, Some(1_798_201_845));
    }
}
