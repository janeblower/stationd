//! Timers and reminders, kept in a file so they outlive a restart.
//!
//! A timer runs on the speaker itself and rings its own sound; the entry here
//! only lets the model list and cancel it. A reminder is spoken: when it is
//! due, a [`say_directive`] is pushed to the connected aliced.

use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, PoisonError};

use anyhow::{Context, bail};
use jiff::Timestamp;
use jiff::civil::DateTime;
use jiff::tz::TimeZone;
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

use crate::device::{say_directive, timer_cancel_directive, timer_set_directive};
use crate::proto::Directive;

const MAX_TIMER_S: i64 = 24 * 3600;
const PUSH_BACKLOG: usize = 16;
/// The model adds entries, so a loop of tool calls must not fill the flash.
const MAX_ENTRIES: usize = 50;
const MAX_TEXT_CHARS: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Timer,
    Reminder,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub id: u32,
    pub kind: Kind,
    /// Unix seconds.
    pub at: i64,
    pub text: String,
}

pub struct Schedule {
    path: Option<PathBuf>,
    tz: TimeZone,
    entries: Mutex<Vec<Entry>>,
    push: broadcast::Sender<Vec<Directive>>,
}

impl Schedule {
    /// Reads `path` if it is there; without a path nothing is kept on disk.
    pub fn load(path: Option<PathBuf>, tz: TimeZone) -> anyhow::Result<Self> {
        let entries = match &path {
            Some(p) if p.exists() => {
                let text =
                    std::fs::read_to_string(p).with_context(|| format!("read {}", p.display()))?;
                serde_json::from_str(&text).with_context(|| format!("parse {}", p.display()))?
            }
            _ => Vec::new(),
        };
        Ok(Self {
            path,
            tz,
            entries: Mutex::new(entries),
            push: broadcast::channel(PUSH_BACKLOG).0,
        })
    }

    /// Directives for the connected aliced.
    pub fn subscribe(&self) -> broadcast::Receiver<Vec<Directive>> {
        self.push.subscribe()
    }

    /// Starts a speaker timer of `seconds`.
    pub fn add_timer(&self, now: Timestamp, seconds: i64, title: &str) -> anyhow::Result<Entry> {
        if !(1..=MAX_TIMER_S).contains(&seconds) {
            bail!("a timer runs from 1 s to {MAX_TIMER_S} s");
        }
        let mut entries = self.entries();
        check_room(&entries, title)?;
        let entry = Entry {
            id: next_id(&entries),
            kind: Kind::Timer,
            at: now.as_second() + seconds,
            text: title.to_owned(),
        };
        let start = u64::try_from(now.as_second()).unwrap_or_default();
        let set = timer_set_directive(&device_id(entry.id), start, seconds as u32, title);
        self.send(vec![set])?;
        entries.push(entry.clone());
        self.save(&entries)?;
        Ok(entry)
    }

    /// Remembers `text` to be said at the local time `at`, `YYYY-MM-DDTHH:MM`.
    pub fn add_reminder(&self, now: Timestamp, at: &str, text: &str) -> anyhow::Result<Entry> {
        if text.trim().is_empty() {
            bail!("the reminder has no text");
        }
        let local: DateTime = at
            .trim()
            .parse()
            .with_context(|| format!("{at:?} is not YYYY-MM-DDTHH:MM"))?;
        let when = local.to_zoned_datetime(self.tz.clone())?.timestamp();
        if when <= now {
            bail!("{at} has already passed");
        }
        let mut entries = self.entries();
        check_room(&entries, text)?;
        let entry = Entry {
            id: next_id(&entries),
            kind: Kind::Reminder,
            at: when.as_second(),
            text: text.trim().to_owned(),
        };
        entries.push(entry.clone());
        self.save(&entries)?;
        Ok(entry)
    }

    pub fn list(&self) -> Vec<Entry> {
        let mut entries = self.entries().clone();
        entries.sort_by_key(|e| e.at);
        entries
    }

    pub fn cancel(&self, id: u32) -> anyhow::Result<Entry> {
        let mut entries = self.entries();
        let Some(pos) = entries.iter().position(|e| e.id == id) else {
            bail!("no timer or reminder {id}");
        };
        if entries[pos].kind == Kind::Timer {
            self.send(vec![timer_cancel_directive(&device_id(id))])?;
        }
        let entry = entries.remove(pos);
        self.save(&entries)?;
        Ok(entry)
    }

    /// Drops what is due at `now` and speaks the due reminders. Reminders
    /// wait while no aliced is connected; timers ring on the speaker anyway.
    pub fn fire_due(&self, now: Timestamp) -> anyhow::Result<Vec<Entry>> {
        let connected = self.push.receiver_count() > 0;
        let mut entries = self.entries();
        let (due, kept): (Vec<Entry>, Vec<Entry>) = entries
            .iter()
            .cloned()
            .partition(|e| e.at <= now.as_second() && (connected || e.kind == Kind::Timer));
        if due.is_empty() {
            return Ok(due);
        }
        let said: Vec<Directive> = due
            .iter()
            .filter(|e| e.kind == Kind::Reminder)
            .map(|e| say_directive(&format!("Напоминаю: {}", e.text)))
            .collect();
        if !said.is_empty() {
            self.send(said)?;
        }
        *entries = kept;
        self.save(&entries)?;
        Ok(due)
    }

    /// `at` as the local wall time, for the model.
    pub fn local_time(&self, at: i64) -> String {
        Timestamp::from_second(at)
            .map(|t| {
                t.to_zoned_datetime(self.tz.clone())
                    .strftime("%Y-%m-%dT%H:%M:%S")
            })
            .map_or_else(|_| at.to_string(), |s| s.to_string())
    }

    pub fn tz(&self) -> &TimeZone {
        &self.tz
    }

    /// Pushes `directives` to the connected aliced.
    pub(crate) fn send(&self, directives: Vec<Directive>) -> anyhow::Result<()> {
        self.push
            .send(directives)
            .map(drop)
            .map_err(|_| anyhow::anyhow!("the speaker is not connected"))
    }

    fn save(&self, entries: &[Entry]) -> anyhow::Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(entries)?)
            .with_context(|| format!("write {}", tmp.display()))?;
        std::fs::rename(&tmp, path).with_context(|| format!("replace {}", path.display()))
    }

    fn entries(&self) -> MutexGuard<'_, Vec<Entry>> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn check_room(entries: &[Entry], text: &str) -> anyhow::Result<()> {
    if entries.len() >= MAX_ENTRIES {
        bail!("there are already {MAX_ENTRIES} timers and reminders");
    }
    if text.chars().count() > MAX_TEXT_CHARS {
        bail!("the text is longer than {MAX_TEXT_CHARS} characters");
    }
    Ok(())
}

fn next_id(entries: &[Entry]) -> u32 {
    entries.iter().map(|e| e.id).max().unwrap_or(0) + 1
}

fn device_id(id: u32) -> String {
    format!("stationd-{id}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::said_text;
    use crate::proto::{TimerIdDirective, TimerSetDirective};
    use prost::Message;

    fn utc_plus_7() -> TimeZone {
        TimeZone::get("Asia/Bangkok").unwrap()
    }

    fn schedule(path: Option<PathBuf>) -> Schedule {
        Schedule::load(path, utc_plus_7()).unwrap()
    }

    /// 2026-12-02 23:00:00 in Bangkok (UTC+7).
    fn now() -> Timestamp {
        "2026-12-02T16:00:00Z".parse().unwrap()
    }

    fn temp_path() -> PathBuf {
        std::env::temp_dir().join(format!("stationd-schedule-{}.json", uuid::Uuid::new_v4()))
    }

    #[test]
    fn timer_starts_on_the_speaker() {
        let s = schedule(None);
        let mut rx = s.subscribe();
        let t = s.add_timer(now(), 90, "чай").unwrap();
        assert_eq!(
            (t.id, t.kind, t.at),
            (1, Kind::Timer, now().as_second() + 90)
        );
        let pushed = rx.try_recv().unwrap();
        let raw = TimerSetDirective::decode(pushed[0].payload_raw.as_slice()).unwrap();
        let timer = raw.timer.unwrap();
        assert_eq!(timer.timer_id, "stationd-1");
        assert_eq!(timer.duration, 90);
        assert_eq!(timer.start_timestamp, now().as_second() as u64);
    }

    #[test]
    fn timer_needs_a_connected_speaker_and_a_sane_length() {
        let s = schedule(None);
        assert!(s.add_timer(now(), 60, "").is_err());
        let _rx = s.subscribe();
        assert!(s.add_timer(now(), 0, "").is_err());
        assert!(s.add_timer(now(), MAX_TIMER_S + 1, "").is_err());
        assert!(s.list().is_empty());
    }

    #[test]
    fn reminder_time_is_local() {
        let s = schedule(None);
        let r = s
            .add_reminder(now(), "2026-12-02T23:30", "позвонить маме")
            .unwrap();
        assert_eq!(r.at, now().as_second() + 30 * 60);
        assert_eq!(s.local_time(r.at), "2026-12-02T23:30:00");
        assert!(s.add_reminder(now(), "2026-12-02T22:59", "x").is_err());
        assert!(s.add_reminder(now(), "завтра", "x").is_err());
        assert!(s.add_reminder(now(), "2026-12-03T08:00", " ").is_err());
    }

    #[test]
    fn due_reminder_is_spoken_and_dropped() {
        let s = schedule(None);
        let mut rx = s.subscribe();
        s.add_reminder(now(), "2026-12-02T23:01", "выключить плиту")
            .unwrap();
        s.add_reminder(now(), "2026-12-02T23:05", "позже").unwrap();
        assert!(s.fire_due(now()).unwrap().is_empty());
        let fired = s
            .fire_due(now() + jiff::SignedDuration::from_secs(60))
            .unwrap();
        assert_eq!(fired.len(), 1);
        let pushed = rx.try_recv().unwrap();
        assert_eq!(
            said_text(pushed[0].payload.as_ref()),
            Some("Напоминаю: выключить плиту")
        );
        assert_eq!(s.list().len(), 1);
    }

    #[test]
    fn reminder_waits_for_the_speaker_but_a_timer_does_not() {
        let s = schedule(None);
        let rx = s.subscribe();
        s.add_timer(now(), 10, "").unwrap();
        drop(rx);
        s.add_reminder(now(), "2026-12-02T23:01", "x").unwrap();
        let later = now() + jiff::SignedDuration::from_secs(120);
        let fired = s.fire_due(later).unwrap();
        assert_eq!(
            fired.iter().map(|e| e.kind).collect::<Vec<_>>(),
            [Kind::Timer]
        );
        let mut rx = s.subscribe();
        assert_eq!(s.fire_due(later).unwrap().len(), 1);
        assert!(rx.try_recv().is_ok());
    }

    #[test]
    fn cancel_stops_the_speaker_timer() {
        let s = schedule(None);
        let mut rx = s.subscribe();
        s.add_timer(now(), 60, "").unwrap();
        s.add_reminder(now(), "2026-12-03T08:00", "x").unwrap();
        rx.try_recv().unwrap();
        assert_eq!(s.cancel(1).unwrap().kind, Kind::Timer);
        let pushed = rx.try_recv().unwrap();
        let raw = TimerIdDirective::decode(pushed[0].payload_raw.as_slice()).unwrap();
        assert_eq!(raw.timer_id, "stationd-1");
        assert_eq!(s.cancel(2).unwrap().kind, Kind::Reminder);
        assert!(rx.try_recv().is_err());
        assert!(s.cancel(2).is_err());
    }

    #[test]
    fn entries_survive_a_restart() {
        let path = temp_path();
        let s = schedule(Some(path.clone()));
        s.add_reminder(now(), "2026-12-03T08:00", "зарядка")
            .unwrap();
        s.add_reminder(now(), "2026-12-03T09:00", "работа").unwrap();
        s.cancel(1).unwrap();
        let again = schedule(Some(path.clone()));
        let list = again.list();
        assert_eq!(list.len(), 1);
        assert_eq!((list[0].id, list[0].text.as_str()), (2, "работа"));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn the_schedule_and_its_texts_are_bounded() {
        let s = schedule(None);
        let long = "x".repeat(MAX_TEXT_CHARS + 1);
        assert!(s.add_reminder(now(), "2026-12-03T08:00", &long).is_err());
        let _rx = s.subscribe();
        assert!(s.add_timer(now(), 60, &long).is_err());
        for _ in 0..MAX_ENTRIES {
            s.add_reminder(now(), "2026-12-03T08:00", "x").unwrap();
        }
        assert!(s.add_reminder(now(), "2026-12-03T08:00", "x").is_err());
        assert!(s.add_timer(now(), 60, "").is_err());
        assert_eq!(s.list().len(), MAX_ENTRIES);
    }

    #[test]
    fn ids_follow_the_largest_kept_one() {
        let s = schedule(None);
        for at in ["2026-12-03T08:00", "2026-12-03T09:00"] {
            s.add_reminder(now(), at, "x").unwrap();
        }
        s.cancel(1).unwrap();
        let r = s.add_reminder(now(), "2026-12-03T10:00", "y").unwrap();
        assert_eq!(r.id, 3);
    }
}
