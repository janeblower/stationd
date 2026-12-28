//! Stock `maind` `ntpd` HTTP-Date time synchronization fallback
//! (`quasar.cfg` `ntpd.timeOverHttpUrl = "http://scbh.yandex.net/generate_204"`).
//!
//! Embedded speakers without a battery-backed RTC boot with a stale clock
//! (`monotonic_time`). If UDP NTP (port 123) is slow or blocked, TLS
//! handshakes fail until wall time is roughly valid. Querying plain HTTP
//! `generate_204` and reading the RFC 7231 `Date` header bootstraps the clock
//! immediately.

use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::journal::log;

/// Default plain-HTTP endpoints (same order as `quasar.cfg`).
pub const TIME_HTTP_URLS: &[&str] = &[
    "http://scbh.yandex.net/generate_204",
    "http://www.google.com/generate_204",
];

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

/// Steps the system realtime clock to `epoch_secs` on Linux when the local
/// clock lags behind by more than 2 seconds (never moves a valid clock backwards).
#[cfg(target_os = "linux")]
fn set_system_clock(epoch_secs: u64) -> std::io::Result<bool> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let needs_step = now < SANE_MIN_EPOCH || epoch_secs > now.saturating_add(2);
    if !needs_step {
        return Ok(false);
    }
    let ts = libc::timespec {
        tv_sec: epoch_secs as libc::time_t,
        tv_nsec: 0,
    };
    // SAFETY: `ts` is a valid initialized `libc::timespec`.
    let rc = unsafe { libc::clock_settime(libc::CLOCK_REALTIME, &ts) };
    if rc != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(true)
}

#[cfg(not(target_os = "linux"))]
fn set_system_clock(_epoch_secs: u64) -> std::io::Result<bool> {
    Ok(false)
}

/// Background boot helper: ensures the wall clock is synchronized via plain
/// HTTP `Date` if NTP hasn't stepped it yet, and refreshes `monotonic_time`.
pub async fn sync_on_boot(monotonic_path: &'static str) {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let Ok(client) = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
    else {
        return;
    };
    for _ in 0..MAX_ATTEMPTS {
        if let Some(epoch) = fetch_http_time(&client, TIME_HTTP_URLS).await {
            match set_system_clock(epoch) {
                Ok(true) => {
                    log(format_args!(
                        "time_sync: stepped wall clock via HTTP Date to {epoch}"
                    ));
                    let _ = std::fs::write(Path::new(monotonic_path), format!("{epoch}\n"));
                }
                Ok(false) => {
                    log(format_args!("time_sync: clock already in sync ({epoch})"));
                }
                Err(err) => {
                    log(format_args!("time_sync: clock_settime failed: {err}"));
                }
            }
            return;
        }
        tokio::time::sleep(RETRY_EVERY).await;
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
