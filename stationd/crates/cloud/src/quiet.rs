//! Quiet hours: the schedule from the app, and what was said over it.

use std::path::PathBuf;

use jiff::tz::TimeZone;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use stationd_helpers::fs::write_atomic;
use stationd_helpers::journal::log;

const DAY: u16 = 24 * 60;

/// In minutes from midnight; the end may be before the start.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hours {
    enabled: bool,
    start: u16,
    end: u16,
}

impl Hours {
    /// `dndMode` or `dnd_prefs` of the app's settings. A switch without times
    /// is the whole day.
    pub fn parse(config: &Value) -> Option<Self> {
        let found = config.get("dndMode").or_else(|| config.get("dnd_prefs"))?;
        if let Some(enabled) = found.as_bool() {
            return Some(Self {
                enabled,
                ..Self::default()
            });
        }
        let time = |names: [&str; 2]| {
            let text = names.iter().find_map(|name| found[name].as_str())?;
            let (hours, rest) = text.trim().split_once(':')?;
            let minutes = rest.split(':').next()?;
            let at = hours.parse::<u16>().ok()? * 60 + minutes.parse::<u16>().ok()?;
            (at < DAY).then_some(at)
        };
        Some(Self {
            enabled: found["enabled"].as_bool()?,
            start: time(["starts", "start_time"]).unwrap_or_default(),
            end: time(["ends", "end_time"]).unwrap_or_default(),
        })
    }

    fn contain(self, minute: u16) -> bool {
        self.enabled
            && if self.start < self.end {
                (self.start..self.end).contains(&minute)
            } else {
                minute >= self.start || minute < self.end
            }
    }

    /// Seconds until they begin or end.
    fn until_change(self, minute: u16) -> i64 {
        let until = |at: u16| match (at + DAY - minute) % DAY {
            0 => DAY,
            minutes => minutes,
        };
        i64::from(until(self.start).min(until(self.end))) * 60
    }
}

/// What was said; it holds until the schedule changes its mind.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Forced {
    on: bool,
    /// Unix seconds; `None` without a schedule.
    until: Option<i64>,
    /// The schedule it was said over: a later change in the app wins.
    over: Option<Hours>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Stored {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    hours: Option<Hours>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    forced: Option<Forced>,
}

#[derive(Debug, Default)]
pub struct Quiet {
    path: PathBuf,
    /// `None` until the cloud tells them.
    hours: Option<Hours>,
    forced: Option<Forced>,
}

impl Quiet {
    pub fn load(path: PathBuf) -> Self {
        let bytes = std::fs::read(&path).ok();
        let stored = bytes.as_deref().and_then(|text| {
            // Backward-compatible: older files stored `Forced` directly.
            serde_json::from_slice::<Forced>(text)
                .ok()
                .map(|forced| Stored {
                    hours: None,
                    forced: Some(forced),
                })
                .or_else(|| serde_json::from_slice::<Stored>(text).ok())
        });
        let Stored { hours, forced } = stored.unwrap_or_default();
        Self {
            path,
            hours,
            forced,
        }
    }

    pub fn set_hours(&mut self, hours: Hours) {
        let changed = self.hours != Some(hours);
        self.hours = Some(hours);
        if let Some(forced) = &mut self.forced {
            match forced.over {
                Some(over) if over == hours => {}
                Some(_) => self.forced = None,
                None => forced.over = Some(hours),
            }
        }
        if changed || self.forced.is_some() {
            self.save();
        }
    }

    /// `None` leaves it to the schedule again.
    pub fn force(&mut self, on: Option<bool>, tz: &TimeZone) {
        let (now, minute) = now(tz);
        self.force_at(on, minute, now);
    }

    pub fn active(&self, tz: &TimeZone) -> bool {
        let (now, minute) = now(tz);
        self.active_at(minute, now)
    }

    fn force_at(&mut self, on: Option<bool>, minute: u16, now: i64) {
        let hours = self.hours.filter(|h| h.enabled);
        self.forced = on.map(|on| Forced {
            on,
            until: hours.map(|h| now + h.until_change(minute)),
            over: self.hours,
        });
        self.save();
    }

    fn active_at(&self, minute: u16, now: i64) -> bool {
        match &self.forced {
            Some(forced) if forced.until.is_none_or(|until| now < until) => forced.on,
            _ => self.hours.is_some_and(|h| h.contain(minute)),
        }
    }

    fn save(&self) {
        let saved = match (&self.hours, &self.forced) {
            (None, None) => std::fs::remove_file(&self.path),
            _ => {
                let stored = Stored {
                    hours: self.hours,
                    forced: self.forced.clone(),
                };
                serde_json::to_vec(&stored)
                    .map_err(Into::into)
                    .and_then(|text| write_atomic(&self.path, &text, false))
            }
        };
        match saved {
            Err(err) if err.kind() != std::io::ErrorKind::NotFound => {
                log(format_args!("alice: save the quiet hours: {err}"));
            }
            _ => {}
        }
    }
}

/// Unix seconds, and minutes from the local midnight.
fn now(tz: &TimeZone) -> (i64, u16) {
    let now = jiff::Timestamp::now();
    let local = now.to_zoned_datetime(tz.clone());
    let minute = i32::from(local.hour()) * 60 + i32::from(local.minute());
    (now.as_second(), u16::try_from(minute).unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use stationd_helpers::testing::temp_dir;

    use super::*;

    const NOON: u16 = 12 * 60;
    const LATE: u16 = 23 * 60 + 30;
    const NOW: i64 = 1_700_000_000;

    fn hours(start: &str, end: &str) -> Hours {
        let config = json!({"dndMode": {"enabled": true, "starts": start, "ends": end}});
        Hours::parse(&config).unwrap()
    }

    #[test]
    fn hours_may_go_over_midnight() {
        let night = hours("23:00", "07:00:00");
        for (minute, quiet) in [(23 * 60, true), (150, true), (7 * 60, false), (NOON, false)] {
            assert_eq!(night.contain(minute), quiet, "{minute}");
        }
        let day = hours("13:00", "15:00");
        assert!(day.contain(14 * 60) && !day.contain(NOON) && !day.contain(15 * 60));
        assert!(!Hours::parse(&json!({"dndMode": false})).unwrap().contain(0));
        assert_eq!(Hours::parse(&json!({"name": "Лайт"})), None);
    }

    #[test]
    fn what_was_said_holds_until_the_schedule_changes_and_over_a_restart() {
        let dir = temp_dir("quiet");
        let path = dir.join("quiet.json");
        let night = hours("23:00", "07:00");
        let mut quiet = Quiet::load(path.clone());
        quiet.set_hours(night);
        assert!(quiet.active_at(LATE, NOW));
        quiet.force_at(Some(false), LATE, NOW);
        assert!(!quiet.active_at(LATE + 15, NOW + 900));

        let mut quiet = Quiet::load(path);
        // Persisted schedule is active even before the next cloud sync.
        assert!(!quiet.active_at(LATE + 15, NOW + 900));
        quiet.set_hours(night);
        assert!(!quiet.active_at(LATE + 15, NOW + 900));
        let next_night = NOW + 24 * 3600;
        assert!(quiet.active_at(LATE, next_night));

        quiet.force_at(Some(false), LATE, NOW);
        quiet.force_at(None, LATE, NOW);
        assert!(quiet.active_at(LATE, NOW));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_change_in_the_app_ends_what_was_said() {
        let dir = temp_dir("quiet");
        let off = Hours::parse(&json!({"dndMode": {"enabled": false}})).unwrap();
        // Said before the first sync, which is then no change.
        let mut quiet = Quiet::load(dir.join("quiet.json"));
        quiet.force_at(Some(true), NOON, NOW);
        quiet.set_hours(off);
        assert!(quiet.active_at(NOON, NOW));
        quiet.set_hours(hours("23:00", "07:00"));
        assert!(!quiet.active_at(NOON, NOW));
        assert!(quiet.active_at(0, NOW));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
