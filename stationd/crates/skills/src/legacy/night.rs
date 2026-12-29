//! Night mode: during a local time window the volume is kept at or below a
//! cap and speech is made quieter.
//!
//! The cap is enforced by checking the volume and setting it back down.

use std::path::Path;

use jiff::civil::Time;

use crate::legacy::config::Settings;
use stationd_core::legacy::schedule::Schedule;
use stationd_core::legacy::{By, Command, Speaker};

const DEFAULT_START: Time = Time::constant(23, 0, 0, 0);
const DEFAULT_END: Time = Time::constant(7, 0, 0, 0);
const DEFAULT_MAX_LEVEL: u8 = 3;
const DEFAULT_TTS_PERCENT: u8 = 60;
/// A ringing alarm raises the volume on purpose; leave it alone this long.
const ALARM_GRACE_S: i64 = 30 * 60;

#[derive(Debug, Clone, PartialEq)]
pub struct Night {
    pub start: Time,
    pub end: Time,
    pub max_level: u8,
    pub tts_percent: u8,
}

impl Night {
    /// Unset or unreadable settings take the defaults; the config check
    /// refuses bad ones before they get here.
    pub fn new(s: &Settings) -> Self {
        let time = |t: &Option<String>, default| {
            t.as_deref().and_then(|t| t.parse().ok()).unwrap_or(default)
        };
        Self {
            start: time(&s.start, DEFAULT_START),
            end: time(&s.end, DEFAULT_END),
            max_level: s.max_level.unwrap_or(DEFAULT_MAX_LEVEL),
            tts_percent: s.tts_percent.unwrap_or(DEFAULT_TTS_PERCENT),
        }
    }

    /// Whether `now` falls in the window, which may run past midnight.
    pub fn active(&self, now: Time) -> bool {
        if self.start <= self.end {
            self.start <= now && now < self.end
        } else {
            now >= self.start || now < self.end
        }
    }

    pub fn tts_gain(&self) -> f32 {
        f32::from(self.tts_percent) / 100.0
    }

    /// Lowers the volume to the cap if it is above it; returns the level
    /// it was lowered from.
    pub fn enforce(
        &self,
        speaker: &dyn Speaker,
        schedule: &Schedule,
        data: &Path,
        now: jiff::Timestamp,
    ) -> anyhow::Result<Option<u8>> {
        let local = now.to_zoned_datetime(schedule.tz().clone()).time();
        if !self.active(local) || schedule.alarm_rang_within(now, ALARM_GRACE_S) {
            return Ok(None);
        }
        let (level, _) = stationd_core::legacy::device::volume_now(data)?;
        if level <= self.max_level {
            return Ok(None);
        }
        speaker
            .run(Command::Volume(self.max_level), By::Skill)
            .map_err(anyhow::Error::msg)?;
        Ok(Some(level))
    }
}

/// Scales speech by `gain`.
pub fn quieter(pcm: &mut [i16], gain: f32) {
    if gain >= 1.0 {
        return;
    }
    for s in pcm {
        *s = (f32::from(*s) * gain) as i16;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(h: i8, m: i8) -> Time {
        Time::constant(h, m, 0, 0)
    }

    #[test]
    fn the_window_may_cross_midnight() {
        let night = Night::new(&Settings::default());
        assert!(night.active(t(23, 0)) && night.active(t(2, 0)) && night.active(t(6, 59)));
        assert!(!night.active(t(7, 0)) && !night.active(t(12, 0)) && !night.active(t(22, 59)));
        let nap = Night::new(&Settings {
            start: Some("13:00".into()),
            end: Some("15:00".into()),
            ..Settings::default()
        });
        assert!(nap.active(t(14, 0)) && !nap.active(t(15, 0)) && !nap.active(t(2, 0)));
    }

    #[test]
    fn speech_is_scaled_down_only() {
        let mut pcm = [1000i16, -2000];
        quieter(&mut pcm, 0.5);
        assert_eq!(pcm, [500, -1000]);
        quieter(&mut pcm, 1.0);
        assert_eq!(pcm, [500, -1000]);
    }

    fn data_dir(level: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("stationd-night-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("last_vendor_volume"), level).unwrap();
        dir
    }

    #[test]
    fn the_cap_lowers_the_volume_at_night_but_never_raises_it() {
        let tz = jiff::tz::TimeZone::get("Asia/Bangkok").unwrap();
        let schedule = Schedule::load(None, tz).unwrap();
        let speaker = stationd_core::legacy::testing::Recorder::new();
        let enforce =
            |night: &Night, data: &Path, at| night.enforce(&*speaker, &schedule, data, at).unwrap();
        let night = Night::new(&Settings::default());
        let at_night: jiff::Timestamp = "2026-12-02T17:00:00Z".parse().unwrap();
        let by_day: jiff::Timestamp = "2026-12-03T05:00:00Z".parse().unwrap();
        let loud = data_dir("12");
        assert_eq!(enforce(&night, &loud, by_day), None);
        assert_eq!(enforce(&night, &loud, at_night), Some(6));
        assert_eq!(speaker.sent(), [Command::Volume(3)]);
        let quiet = data_dir("2");
        assert_eq!(enforce(&night, &quiet, at_night), None);
        assert_eq!(speaker.sent(), []);
        for dir in [loud, quiet] {
            std::fs::remove_dir_all(dir).unwrap();
        }
    }
}
