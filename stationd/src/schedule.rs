//! Timers, alarms, reminders and sleep timers, kept in a file so they
//! outlive a restart. What is due is only returned; [`crate::station`] rings
//! and says it.

use std::path::PathBuf;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

use anyhow::{Context, bail};
use jiff::Timestamp;
use jiff::civil::{Date, DateTime, Time};
use jiff::tz::TimeZone;
use serde::{Deserialize, Serialize};

use crate::device::Player;
use crate::journal::log;
use crate::speaker::Command;

const MAX_TIMER_S: i64 = 24 * 3600;
/// The model adds entries, so a loop of tool calls must not fill the flash.
const MAX_ENTRIES: usize = 50;
const MAX_TEXT_CHARS: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Timer,
    Reminder,
    Alarm,
    /// Stops the player: the end of a sleep sound.
    Stop,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub id: u32,
    pub kind: Kind,
    /// Unix seconds.
    pub at: i64,
    pub text: String,
    /// Weekdays a repeating alarm rings on, 1 = Monday.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub days: Vec<u8>,
    /// Seconds a paused timer had left.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paused_left: Option<i64>,
    /// The stream a sleep timer stops; it is dropped once that stream stops.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub stream: String,
}

pub struct Schedule {
    path: Option<PathBuf>,
    tz: TimeZone,
    entries: Mutex<Vec<Entry>>,
    /// Unix seconds of the last alarm that came due.
    last_alarm: AtomicI64,
    /// The stream the player plays.
    playing: Mutex<Option<String>>,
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
            last_alarm: AtomicI64::new(0),
            playing: Mutex::default(),
        })
    }

    /// Starts a timer of `seconds`.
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
            days: Vec::new(),
            paused_left: None,
            stream: String::new(),
        };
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
            days: Vec::new(),
            paused_left: None,
            stream: String::new(),
        };
        entries.push(entry.clone());
        self.save(&entries)?;
        Ok(entry)
    }

    /// Sets an alarm at the local `time`, `HH:MM`: on `days`
    /// (1 = Monday) every week, else once on `date` or at the next `time`.
    pub fn add_alarm(
        &self,
        now: Timestamp,
        time: &str,
        date: Option<&str>,
        days: &[u8],
        title: &str,
    ) -> anyhow::Result<Entry> {
        let time: Time = time
            .trim()
            .parse()
            .with_context(|| format!("{time:?} is not HH:MM"))?;
        if days.iter().any(|d| !(1..=7).contains(d)) {
            bail!("days go from 1 (Monday) to 7 (Sunday)");
        }
        let mut days = days.to_vec();
        days.sort_unstable();
        days.dedup();
        let date: Option<Date> = match date.map(str::trim).filter(|d| !d.is_empty()) {
            Some(_) if !days.is_empty() => bail!("give either days or a date, not both"),
            Some(d) => Some(
                d.parse()
                    .with_context(|| format!("{d:?} is not YYYY-MM-DD"))?,
            ),
            None => None,
        };
        let at = match date {
            Some(d) => d
                .to_datetime(time)
                .to_zoned_datetime(self.tz.clone())?
                .timestamp(),
            None => next_ring(now, time, &days, &self.tz)?,
        };
        if at <= now {
            bail!("{} has already passed", self.local_time(at.as_second()));
        }
        let mut entries = self.entries();
        check_room(&entries, title)?;
        let entry = Entry {
            id: next_id(&entries),
            kind: Kind::Alarm,
            at: at.as_second(),
            text: title.trim().to_owned(),
            days,
            paused_left: None,
            stream: String::new(),
        };
        entries.push(entry.clone());
        self.save(&entries)?;
        Ok(entry)
    }

    /// Stops the stream playing now after `minutes`. A newer sleep timer
    /// replaces the older one.
    pub fn add_stop(&self, now: Timestamp, seconds: i64, text: &str) -> anyhow::Result<Entry> {
        if !(1..=MAX_TIMER_S).contains(&seconds) {
            bail!("a sleep timer runs from 1 s to {MAX_TIMER_S} s");
        }
        let Some(stream) = self.playing() else {
            bail!("nothing is playing");
        };
        let mut entries = self.entries();
        entries.retain(|e| e.kind != Kind::Stop);
        check_room(&entries, text)?;
        let entry = Entry {
            id: next_id(&entries),
            kind: Kind::Stop,
            at: now.as_second() + seconds,
            text: text.to_owned(),
            days: Vec::new(),
            paused_left: None,
            stream,
        };
        entries.push(entry.clone());
        self.save(&entries)?;
        Ok(entry)
    }

    /// The player as a request saw it.
    pub fn observe(&self, player: &Player) {
        let playing = player.state == "playing";
        self.now_playing(playing.then(|| player.stream_id.clone()));
    }

    pub fn playing(&self) -> Option<String> {
        lock(&self.playing).clone()
    }

    /// Follows the player through what it is told: a pause, a stop or another
    /// stream ends the sleep timer.
    pub fn follow(&self, command: &Command) {
        match command {
            Command::Play(stream) => self.now_playing(Some(stream.id.clone())),
            Command::Pause | Command::StopPlayer => self.now_playing(None),
            _ => {}
        }
    }

    /// The stream `id` came to its end; so does its sleep timer.
    pub fn ended(&self, id: &str) {
        if self.playing().as_deref() == Some(id) {
            self.now_playing(None);
        }
    }

    fn now_playing(&self, stream: Option<String>) {
        lock(&self.playing).clone_from(&stream);
        let mut entries = self.entries();
        let stale = |e: &Entry| e.kind == Kind::Stop && stream.as_ref() != Some(&e.stream);
        if !entries.iter().any(stale) {
            return;
        }
        entries.retain(|e| !stale(e));
        log(format_args!("sleep timer: the player stopped, dropped"));
        if let Err(err) = self.save(&entries) {
            log(format_args!("schedule: {err:#}"));
        }
    }

    /// Drops the sleep timer, if there is one.
    pub fn clear_stop(&self) -> anyhow::Result<()> {
        let mut entries = self.entries();
        if entries.iter().any(|e| e.kind == Kind::Stop) {
            entries.retain(|e| e.kind != Kind::Stop);
            self.save(&entries)?;
        }
        Ok(())
    }

    /// Pauses (`true`) or resumes a timer.
    pub fn pause(&self, now: Timestamp, id: u32, pause: bool) -> anyhow::Result<Entry> {
        let mut entries = self.entries();
        let Some(e) = entries
            .iter_mut()
            .find(|e| e.id == id && e.kind == Kind::Timer)
        else {
            bail!("no timer {id}");
        };
        match (pause, e.paused_left) {
            (true, Some(_)) => bail!("timer {id} is already paused"),
            (false, None) => bail!("timer {id} is not paused"),
            (true, None) => {
                e.paused_left = Some((e.at - now.as_second()).max(0));
            }
            (false, Some(left)) => {
                e.at = now.as_second() + left;
                e.paused_left = None;
            }
        }
        let entry = e.clone();
        self.save(&entries)?;
        Ok(entry)
    }

    /// Whether an alarm came due within `window_s` before `now`.
    pub fn alarm_rang_within(&self, now: Timestamp, window_s: i64) -> bool {
        let last = self.last_alarm.load(Ordering::Relaxed);
        last > 0 && now.as_second() - last <= window_s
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
        let entry = entries.remove(pos);
        self.save(&entries)?;
        Ok(entry)
    }

    /// Takes out and returns what is due at `now`; a repeating alarm moves to
    /// its next day.
    pub fn fire_due(&self, now: Timestamp) -> Vec<Entry> {
        let mut entries = self.entries();
        let (due, mut kept): (Vec<Entry>, Vec<Entry>) = entries
            .iter()
            .cloned()
            .partition(|e| e.at <= now.as_second() && e.paused_left.is_none());
        if due.is_empty() {
            return due;
        }
        for e in due.iter().filter(|e| e.kind == Kind::Alarm) {
            self.last_alarm.store(e.at, Ordering::Relaxed);
            let next = Timestamp::from_second(e.at)
                .ok()
                .filter(|_| !e.days.is_empty())
                .map(|at| at.to_zoned_datetime(self.tz.clone()).time())
                .and_then(|time| next_ring(now, time, &e.days, &self.tz).ok());
            if let Some(next) = next {
                kept.push(Entry {
                    at: next.as_second(),
                    ..e.clone()
                });
            }
        }
        *entries = kept;
        // A full flash must not keep an alarm from ringing.
        if let Err(err) = self.save(&entries) {
            log(format_args!("schedule: {err:#}"));
        }
        due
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
        lock(&self.entries)
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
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

/// The first `time` after `now` on one of `days` (1 = Monday), or on any day
/// when `days` is empty.
fn next_ring(now: Timestamp, time: Time, days: &[u8], tz: &TimeZone) -> anyhow::Result<Timestamp> {
    let today = now.to_zoned_datetime(tz.clone()).date();
    for ahead in 0..=7 {
        let date = today.checked_add(jiff::Span::new().days(ahead))?;
        let weekday = u8::try_from(date.weekday().to_monday_one_offset()).unwrap_or_default();
        if !days.is_empty() && !days.contains(&weekday) {
            continue;
        }
        let at = date
            .to_datetime(time)
            .to_zoned_datetime(tz.clone())?
            .timestamp();
        if at > now {
            return Ok(at);
        }
    }
    bail!("no day to ring on")
}

fn next_id(entries: &[Entry]) -> u32 {
    entries.iter().map(|e| e.id).max().unwrap_or(0) + 1
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::speaker::Stream;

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
    fn a_timer_has_a_sane_length() {
        let s = schedule(None);
        let t = s.add_timer(now(), 90, "чай").unwrap();
        assert_eq!(
            (t.id, t.kind, t.at),
            (1, Kind::Timer, now().as_second() + 90)
        );
        assert!(s.add_timer(now(), 0, "").is_err());
        assert!(s.add_timer(now(), MAX_TIMER_S + 1, "").is_err());
        assert_eq!(s.list().len(), 1);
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
    fn what_is_due_is_dropped() {
        let s = schedule(None);
        s.add_reminder(now(), "2026-12-02T23:01", "выключить плиту")
            .unwrap();
        s.add_reminder(now(), "2026-12-02T23:05", "позже").unwrap();
        assert!(s.fire_due(now()).is_empty());
        let fired = s.fire_due(now() + jiff::SignedDuration::from_secs(60));
        assert_eq!(fired.len(), 1);
        assert_eq!(fired[0].text, "выключить плиту");
        assert_eq!(s.list().len(), 1);
    }

    #[test]
    fn an_entry_of_a_speaker_with_maind_still_loads() {
        let path = temp_path();
        let old = r#"[{"id": 3, "kind": "timer", "at": 1, "text": "чай", "local": true}]"#;
        std::fs::write(&path, old).unwrap();
        let s = schedule(Some(path.clone()));
        std::fs::remove_file(path).unwrap();
        assert_eq!(s.fire_due(now())[0].id, 3);
    }

    #[test]
    fn a_cancelled_entry_is_gone() {
        let s = schedule(None);
        s.add_timer(now(), 60, "").unwrap();
        s.add_reminder(now(), "2026-12-03T08:00", "x").unwrap();
        assert_eq!(s.cancel(1).unwrap().kind, Kind::Timer);
        assert_eq!(s.cancel(2).unwrap().kind, Kind::Reminder);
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
        assert!(s.add_timer(now(), 60, &long).is_err());
        for _ in 0..MAX_ENTRIES {
            s.add_reminder(now(), "2026-12-03T08:00", "x").unwrap();
        }
        assert!(s.add_reminder(now(), "2026-12-03T08:00", "x").is_err());
        assert!(s.add_timer(now(), 60, "").is_err());
        assert_eq!(s.list().len(), MAX_ENTRIES);
    }

    #[test]
    fn alarm_rings_at_the_next_matching_local_time() {
        let s = schedule(None);
        // 23:00 Wednesday local; 07:00 comes tomorrow, Thursday.
        let once = s.add_alarm(now(), "07:00", None, &[], "").unwrap();
        assert_eq!(s.local_time(once.at), "2026-12-03T07:00:00");
        let weekend = s
            .add_alarm(now(), "09:30", None, &[6, 7], "выходные")
            .unwrap();
        assert_eq!(s.local_time(weekend.at), "2026-12-05T09:30:00");
        let dated = s
            .add_alarm(now(), "06:00", Some("2026-12-10"), &[], "")
            .unwrap();
        assert_eq!(s.local_time(dated.at), "2026-12-10T06:00:00");
        assert!(
            s.add_alarm(now(), "06:00", Some("2026-12-01"), &[], "")
                .is_err()
        );
        assert!(s.add_alarm(now(), "25:00", None, &[], "").is_err());
        assert!(s.add_alarm(now(), "06:00", None, &[8], "").is_err());
        assert!(
            s.add_alarm(now(), "06:00", Some("2026-12-10"), &[1], "")
                .is_err()
        );
    }

    #[test]
    fn a_repeating_alarm_moves_on_and_a_one_time_alarm_goes() {
        let s = schedule(None);
        let daily = s
            .add_alarm(now(), "07:00", None, &[1, 2, 3, 4, 5], "")
            .unwrap();
        let once = s.add_alarm(now(), "07:00", None, &[], "").unwrap();
        let ring = Timestamp::from_second(daily.at).unwrap();
        assert!(!s.alarm_rang_within(ring, 1800));
        let fired = s.fire_due(ring);
        assert_eq!(fired.len(), 2);
        assert!(s.alarm_rang_within(ring + jiff::SignedDuration::from_secs(60), 1800));
        let left = s.list();
        assert_eq!(left.len(), 1);
        assert_eq!(
            (left[0].id, s.local_time(left[0].at).as_str()),
            (daily.id, "2026-12-04T07:00:00")
        );
        s.cancel(once.id).unwrap_err();
        s.cancel(daily.id).unwrap();
    }

    #[test]
    fn a_paused_timer_keeps_its_time_left() {
        let s = schedule(None);
        s.add_timer(now(), 300, "").unwrap();
        let later = now() + jiff::SignedDuration::from_secs(100);
        let paused = s.pause(later, 1, true).unwrap();
        assert_eq!(paused.paused_left, Some(200));
        assert!(s.pause(later, 1, true).is_err());
        let much_later = now() + jiff::SignedDuration::from_secs(1000);
        assert!(s.fire_due(much_later).is_empty());
        let resumed = s.pause(much_later, 1, false).unwrap();
        assert_eq!(
            (resumed.at, resumed.paused_left),
            (much_later.as_second() + 200, None)
        );
        assert!(s.pause(much_later, 1, false).is_err());
        assert!(s.pause(much_later, 9, true).is_err());
    }

    #[test]
    fn a_sleep_timer_stops_the_player_and_replaces_the_last_one() {
        let s = schedule(None);
        assert!(
            s.add_stop(now(), 1800, "дождь").is_err(),
            "nothing is playing"
        );
        s.now_playing(Some("s1".into()));
        s.add_stop(now(), 1800, "дождь").unwrap();
        let last = s.add_stop(now(), 600, "море").unwrap();
        assert_eq!(s.list().len(), 1);
        assert!(s.add_stop(now(), 0, "").is_err());
        let fired = s.fire_due(Timestamp::from_second(last.at).unwrap());
        assert_eq!(fired[0].kind, Kind::Stop);
        s.now_playing(Some("s1".into()));
        s.add_stop(now(), 600, "").unwrap();
        s.clear_stop().unwrap();
        assert!(s.list().is_empty());
    }

    #[test]
    fn a_sleep_timer_goes_when_its_stream_stops_pauses_or_changes() {
        let play = |id: &str| Command::Play(Stream::new(id, "http://x/a.mp3", "", 0));
        let s = schedule(None);
        let set = |s: &Schedule| {
            s.follow(&play("s1"));
            s.add_stop(now(), 1800, "").unwrap();
        };
        for command in [Command::StopPlayer, Command::Pause, play("s2")] {
            set(&s);
            s.follow(&command);
            assert!(s.list().is_empty(), "{command:?}");
        }
        set(&s);
        s.ended("s1");
        assert!(s.list().is_empty());
        set(&s);
        s.ended("s0");
        s.follow(&play("s1"));
        s.follow(&Command::Volume(3));
        assert_eq!(s.list().len(), 1, "the same stream plays on");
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
