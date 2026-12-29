//! Stock `maind` `DoNotDisturbCapability` (`do_not_disturb_capability.cpp`):
//! supports both scheduled quiet-hour intervals (including overnight windows
//! such as `23:00`–`07:00`) synced from `get_sync_info` AND manual voice
//! overrides (`ForceDndState`) persisted to `/data/quasar/data/dndStorage`.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use stationd_helpers::journal::log;

/// Stock `quasar.cfg` persistence path (`do_not_disturb.storage`).
pub const DEFAULT_DND_STORAGE: &str = "/data/quasar/data/dndStorage";

/// Quiet-hours schedule (`starts` / `ends` in minutes from local midnight `0..1440`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DndSchedule {
    pub enabled: bool,
    pub start_min: u16,
    pub end_min: u16,
}

impl DndSchedule {
    /// Whether `minute_of_day` (`0..1440`) falls inside the scheduled DND window.
    /// Supports overnight ranges where `start_min > end_min` (e.g. `23:00`–`07:00`).
    pub fn contains(&self, minute_of_day: u16) -> bool {
        if !self.enabled {
            return false;
        }
        if self.start_min == self.end_min {
            return true;
        }
        if self.start_min < self.end_min {
            minute_of_day >= self.start_min && minute_of_day < self.end_min
        } else {
            minute_of_day >= self.start_min || minute_of_day < self.end_min
        }
    }

    /// Seconds from `minute_of_day` until the next schedule boundary
    /// (when DND flips on or off).
    pub fn secs_until_next_boundary(&self, minute_of_day: u16) -> u64 {
        let m = u32::from(minute_of_day % 1440);
        let s = u32::from(self.start_min % 1440);
        let e = u32::from(self.end_min % 1440);
        let dist = |target: u32| {
            let d = (target + 1440 - m) % 1440;
            if d == 0 { 1440 } else { d }
        };
        let mins = dist(s).min(dist(e));
        u64::from(mins) * 60
    }
}

/// Persisted manual override matching `maind`'s `dndStorage` JSON schema
/// (`when`, `has_interval`, `interval_from`, `interval_to`, `dnd_active`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForceDndState {
    pub when: u64,
    pub has_interval: bool,
    #[serde(default)]
    pub interval_from: u64,
    #[serde(default)]
    pub interval_to: u64,
    pub dnd_active: bool,
    /// The schedule it was made under: a later change in the app wins.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule: Option<DndSchedule>,
}

/// Stateful Do-Not-Disturb evaluator combining cloud schedule + manual override.
#[derive(Debug, Clone)]
pub struct DndController {
    storage_path: PathBuf,
    schedule: DndSchedule,
    /// Whether `schedule` came from the cloud.
    synced: bool,
    force: Option<ForceDndState>,
}

impl Default for DndController {
    fn default() -> Self {
        Self::new(PathBuf::from(DEFAULT_DND_STORAGE))
    }
}

impl DndController {
    pub fn new(storage_path: PathBuf) -> Self {
        let mut ctrl = Self {
            storage_path,
            schedule: DndSchedule::default(),
            synced: false,
            force: None,
        };
        ctrl.load_force_state();
        ctrl
    }

    fn load_force_state(&mut self) {
        let Ok(text) = std::fs::read_to_string(&self.storage_path) else {
            return;
        };
        match serde_json::from_str::<ForceDndState>(&text) {
            Ok(state) => {
                self.force = Some(state);
            }
            Err(err) => log(format_args!(
                "dnd: failed to parse {}: {err}",
                self.storage_path.display()
            )),
        }
    }

    fn save_force_state(&self) {
        if let Some(ref f) = self.force {
            if let Some(parent) = self.storage_path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            if let Ok(json) = serde_json::to_string(f)
                && let Err(err) = std::fs::write(&self.storage_path, json)
            {
                log(format_args!(
                    "dnd: failed to save {}: {err}",
                    self.storage_path.display()
                ));
            }
        } else {
            let _ = std::fs::remove_file(&self.storage_path);
        }
    }

    /// Updates schedule from `get_sync_info`'s `device_config` JSON (supports
    /// stock `dndMode`, `dnd_prefs`, `doNotDisturb`, and `dnd` shapes).
    pub fn apply_device_config(&mut self, cfg: &Value) -> bool {
        let node = cfg
            .get("dndMode")
            .or_else(|| cfg.get("dnd_prefs"))
            .or_else(|| cfg.get("doNotDisturb"))
            .or_else(|| cfg.get("dnd"));
        let Some(node) = node else {
            return false;
        };
        if let Some(enabled) = node.as_bool() {
            self.set_schedule(DndSchedule {
                enabled,
                start_min: 0,
                end_min: 0,
            });
            return true;
        }
        let Some(obj) = node.as_object() else {
            return false;
        };
        let enabled = obj
            .get("enabled")
            .and_then(Value::as_bool)
            .unwrap_or(self.schedule.enabled);
        let start_min = obj
            .get("starts")
            .or_else(|| obj.get("start_time"))
            .and_then(parse_hhmm_value)
            .unwrap_or(self.schedule.start_min);
        let end_min = obj
            .get("ends")
            .or_else(|| obj.get("end_time"))
            .and_then(parse_hhmm_value)
            .unwrap_or(self.schedule.end_min);
        self.set_schedule(DndSchedule {
            enabled,
            start_min,
            end_min,
        });
        true
    }

    /// Takes a schedule from the cloud; one that differs from what the manual
    /// override was made under ends the override.
    fn set_schedule(&mut self, schedule: DndSchedule) {
        self.schedule = schedule;
        self.synced = true;
        let Some(force) = &mut self.force else {
            return;
        };
        if force.schedule == Some(schedule) {
            return;
        }
        if force.schedule.is_some() {
            self.force = None;
        } else {
            force.schedule = Some(schedule);
        }
        self.save_force_state();
    }

    /// Applies a manual override (e.g. voice directive `set_do_not_disturb_directive`).
    /// When a schedule is active, the override expires at the next boundary,
    /// matching stock `maind`'s `updateForceStateAndCreateNewState`.
    pub fn set_force(&mut self, active: bool, minute_of_day: u16, now_unix: u64) {
        let schedule = self.synced.then_some(self.schedule);
        if self.schedule.enabled {
            let secs = self.schedule.secs_until_next_boundary(minute_of_day);
            self.force = Some(ForceDndState {
                when: now_unix,
                has_interval: true,
                interval_from: now_unix,
                interval_to: now_unix.saturating_add(secs),
                dnd_active: active,
                schedule,
            });
        } else {
            self.force = Some(ForceDndState {
                when: now_unix,
                has_interval: false,
                interval_from: 0,
                interval_to: 0,
                dnd_active: active,
                schedule,
            });
        }
        self.save_force_state();
    }

    /// Evaluates whether DND is currently active at `(minute_of_day, now_unix)`,
    /// pruning expired force overrides automatically.
    pub fn is_active(&mut self, minute_of_day: u16, now_unix: u64) -> bool {
        let scheduled = self.schedule.contains(minute_of_day);
        if let Some(ref f) = self.force {
            if f.has_interval {
                if now_unix >= f.interval_to || now_unix < f.interval_from {
                    self.force = None;
                    self.save_force_state();
                    return scheduled;
                }
                return f.dnd_active;
            }
            return f.dnd_active;
        }
        scheduled
    }

    /// Convenience wrapper using the speaker's configured IANA timezone.
    pub fn is_active_now(&mut self, tz_name: &str) -> bool {
        let now_unix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let minute = local_minute_of_day(tz_name);
        self.is_active(minute, now_unix)
    }

    /// Convenience wrapper for `set_force` using the speaker's current time & timezone.
    pub fn set_force_now(&mut self, active: bool, tz_name: &str) {
        let now_unix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let minute = local_minute_of_day(tz_name);
        self.set_force(active, minute, now_unix);
    }

    pub fn schedule(&self) -> DndSchedule {
        self.schedule
    }

    pub fn storage_path(&self) -> &Path {
        &self.storage_path
    }
}

/// Parses `"HH:MM"` or `"HH:MM:SS"` (or `{ hour, minute }` object) into `0..1440`.
pub fn parse_hhmm_value(v: &Value) -> Option<u16> {
    if let Some(s) = v.as_str() {
        let mut parts = s.trim().split(':');
        let h: u16 = parts.next()?.parse().ok()?;
        let m: u16 = parts.next()?.parse().ok()?;
        if h < 24 && m < 60 {
            return Some(h * 60 + m);
        }
    }
    if let Some(obj) = v.as_object() {
        let h = obj.get("hour").and_then(Value::as_u64)? as u16;
        let m = obj.get("minute").and_then(Value::as_u64).unwrap_or(0) as u16;
        if h < 24 && m < 60 {
            return Some(h * 60 + m);
        }
    }
    None
}

fn local_minute_of_day(tz_name: &str) -> u16 {
    let tz = jiff::tz::TimeZone::get(tz_name).unwrap_or(jiff::tz::TimeZone::UTC);
    let dt = jiff::Timestamp::now().to_zoned_datetime(tz);
    let h = dt.hour().max(0) as u16;
    let m = dt.minute().max(0) as u16;
    h * 60 + m
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schedule_handles_daytime_and_overnight_windows() {
        let night = DndSchedule {
            enabled: true,
            start_min: 23 * 60,
            end_min: 7 * 60,
        };
        assert!(night.contains(23 * 60));
        assert!(night.contains(2 * 60 + 30));
        assert!(!night.contains(7 * 60));
        assert!(!night.contains(15 * 60));

        let day = DndSchedule {
            enabled: true,
            start_min: 13 * 60,
            end_min: 15 * 60,
        };
        assert!(day.contains(14 * 60));
        assert!(!day.contains(12 * 60 + 59));
        assert!(!day.contains(15 * 60));
    }

    #[test]
    fn parses_device_config_and_persists_force_override_with_expiry() {
        let path = std::env::temp_dir().join(format!("stationd-dnd-{}", uuid::Uuid::new_v4()));
        let mut ctrl = DndController::new(path.clone());
        let cfg = serde_json::json!({
            "dndMode": {
                "enabled": true,
                "starts": "23:00",
                "ends": "07:00"
            }
        });
        assert!(ctrl.apply_device_config(&cfg));
        assert!(ctrl.is_active(23 * 60 + 30, 1_700_000_000));
        assert!(!ctrl.is_active(12 * 60, 1_700_000_000));

        // Manually turn DND off at 23:30 -> stays off until 07:00 (7h30m = 27000s)
        ctrl.set_force(false, 23 * 60 + 30, 1_700_000_000);
        assert!(!ctrl.is_active(23 * 60 + 45, 1_700_000_900));

        // Reload from disk verifies persistence
        let mut reloaded = DndController::new(path.clone());
        assert!(reloaded.apply_device_config(&cfg));
        assert!(!reloaded.is_active(23 * 60 + 45, 1_700_000_900));

        // After 07:00 boundary expires, next night at 23:30 reverts to schedule (true)
        assert!(reloaded.is_active(23 * 60 + 30, 1_700_086_400));
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn a_change_in_the_app_ends_an_override_made_without_a_schedule() {
        let path = std::env::temp_dir().join(format!("stationd-dnd-{}", uuid::Uuid::new_v4()));
        let off = serde_json::json!({"dndMode": {"enabled": false}});
        let night = serde_json::json!({
            "dndMode": {"enabled": true, "starts": "23:00", "ends": "07:00"}
        });
        let (noon, midnight, now) = (12 * 60, 0, 1_700_000_000);

        // Said before the first sync, which is then no change.
        let mut ctrl = DndController::new(path.clone());
        ctrl.set_force(true, noon, now);
        ctrl.apply_device_config(&off);
        assert!(ctrl.is_active(noon, now));

        let mut ctrl = DndController::new(path.clone());
        ctrl.apply_device_config(&off);
        assert!(ctrl.is_active(noon, now), "it outlives a restart");
        ctrl.apply_device_config(&night);
        assert!(!ctrl.is_active(noon, now), "the new schedule rules");
        assert!(ctrl.is_active(midnight, now));

        ctrl.apply_device_config(&off);
        ctrl.set_force(false, noon, now);
        ctrl.apply_device_config(&night);
        assert!(ctrl.is_active(midnight, now));
        let _ = std::fs::remove_file(path);
    }
}
