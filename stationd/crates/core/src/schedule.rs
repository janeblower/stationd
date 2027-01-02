//! Timers, alarms, reminders and sleep timers, kept in a file so they
//! outlive a restart. What is due is only told; the assistant rings and
//! says it.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use anyhow::{Context, bail};
use jiff::Timestamp;
use jiff::civil::{Date, DateTime, Time};
use jiff::tz::TimeZone;
use serde::{Deserialize, Serialize};

use stationd_helpers::fs::write_atomic;
use stationd_helpers::journal::log;
use stationd_helpers::lock;
use tokio::sync::mpsc;

use crate::{Command, Done};

const MAX_TIMER_S: i64 = 24 * 3600;
/// The model adds entries, so a loop of tool calls must not fill the flash.
const MAX_ENTRIES: usize = 50;
const MAX_TEXT_CHARS: usize = 200;
/// Seconds after which it is too late to ring, as after a night unplugged.
const LATE_S: i64 = 10 * 60;
const TICK: Duration = Duration::from_secs(1);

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
    /// Original duration in seconds (for timers).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration: Option<i64>,
    /// Unix seconds when the timer was created.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<i64>,
    /// The stream a sleep timer stops.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub stream: String,
}

impl Entry {
    fn new(kind: Kind, at: i64, text: &str) -> Self {
        Self {
            id: 0,
            kind,
            at,
            text: text.trim().to_owned(),
            days: Vec::new(),
            paused_left: None,
            duration: None,
            started_at: None,
            stream: String::new(),
        }
    }
}

pub struct Schedule {
    path: Option<PathBuf>,
    tz: Mutex<TimeZone>,
    entries: Mutex<Vec<Entry>>,
}

impl Schedule {
    /// Reads `path` if it is there; without a path nothing is kept on disk. A
    /// file that cannot be read is put aside, so that nothing overwrites it.
    pub fn load(path: Option<PathBuf>, tz: TimeZone) -> Self {
        let entries = path.as_deref().map_or_else(Vec::new, |p| {
            read(p).unwrap_or_else(|err| {
                log(format_args!("schedule: {err:#}; starting empty"));
                let _ = std::fs::rename(p, p.with_extension("json.bad"));
                Vec::new()
            })
        });
        Self {
            path,
            tz: Mutex::new(tz),
            entries: Mutex::new(entries),
        }
    }

    /// Alarms and reminders keep their time on the clock.
    pub fn set_tz(&self, tz: TimeZone) {
        let old = std::mem::replace(&mut *lock(&self.tz), tz.clone());
        if old == tz {
            return;
        }
        let mut entries = self.entries();
        for e in entries
            .iter_mut()
            .filter(|e| matches!(e.kind, Kind::Alarm | Kind::Reminder))
        {
            let moved = Timestamp::from_second(e.at)
                .map(|at| at.to_zoned_datetime(old.clone()).datetime())
                .and_then(|local| local.to_zoned_datetime(tz.clone()));
            if let Ok(at) = moved {
                e.at = at.timestamp().as_second();
            }
        }
        if let Err(err) = self.save(&entries) {
            log(format_args!("schedule: {err:#}"));
        }
    }

    /// Sends what comes due. An entry late by more than [`LATE_S`] no longer
    /// rings; a reminder is still said.
    pub async fn run(self: Arc<Self>, due: mpsc::UnboundedSender<Entry>) {
        loop {
            tokio::time::sleep(TICK).await;
            let now = Timestamp::now();
            for entry in self
                .fire_due(now)
                .into_iter()
                .filter_map(|e| timely(e, now))
            {
                if due.send(entry).is_err() {
                    return;
                }
            }
        }
    }

    /// Carries out the commands about entries; `None` for any other command.
    /// `playing` is the stream a sleep timer would stop.
    pub fn act(&self, command: &Command, playing: Option<&str>) -> Option<Result<Done, String>> {
        let now = Timestamp::now();
        let entry = match command {
            Command::AddTimer { seconds, title } => self.add_timer(now, *seconds, title),
            Command::AddReminder { at, text } => self.add_reminder(now, at, text),
            Command::AddAlarm {
                time,
                date,
                days,
                title,
            } => self.add_alarm(now, time, date.as_deref(), days, title),
            Command::AddStop { seconds, title } => playing
                .context("сейчас ничего не играет")
                .and_then(|stream| self.add_stop(now, *seconds, title, stream)),
            Command::Cancel(id) => self.cancel(*id),
            Command::PauseEntry(id, pause) => self.pause(now, *id, *pause),
            Command::ClearStop => {
                let cleared = self.clear_stop();
                return Some(
                    cleared
                        .map(|()| Done::Nothing)
                        .map_err(|e| format!("{e:#}")),
                );
            }
            _ => return None,
        };
        Some(entry.map(Done::Entry).map_err(|e| format!("{e:#}")))
    }

    /// Starts a timer of `seconds`.
    pub fn add_timer(&self, now: Timestamp, seconds: i64, title: &str) -> anyhow::Result<Entry> {
        if !(1..=MAX_TIMER_S).contains(&seconds) {
            bail!("таймер бывает от одной секунды до суток");
        }
        self.add(Entry {
            duration: Some(seconds),
            started_at: Some(now.as_second()),
            ..Entry::new(Kind::Timer, now.as_second() + seconds, title)
        })
    }

    /// Remembers `text` to be said at the local time `at`, `YYYY-MM-DDTHH:MM`.
    pub fn add_reminder(&self, now: Timestamp, at: &str, text: &str) -> anyhow::Result<Entry> {
        if text.trim().is_empty() {
            bail!("у напоминания нет текста");
        }
        let local: DateTime = at
            .trim()
            .parse()
            .with_context(|| format!("{at:?} не похоже на YYYY-MM-DDTHH:MM"))?;
        let when = local.to_zoned_datetime(self.tz())?.timestamp();
        if when <= now {
            bail!("{at} уже прошло");
        }
        self.add(Entry::new(Kind::Reminder, when.as_second(), text))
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
            .with_context(|| format!("{time:?} не похоже на HH:MM"))?;
        if days.iter().any(|d| !(1..=7).contains(d)) {
            bail!("дни недели — числа от 1 (понедельник) до 7 (воскресенье)");
        }
        let mut days = days.to_vec();
        days.sort_unstable();
        days.dedup();
        let date: Option<Date> = match date.map(str::trim).filter(|d| !d.is_empty()) {
            Some(_) if !days.is_empty() => bail!("нужны либо дни недели, либо дата"),
            Some(d) => Some(
                d.parse()
                    .with_context(|| format!("{d:?} не похоже на YYYY-MM-DD"))?,
            ),
            None => None,
        };
        let at = match date {
            Some(d) => d
                .to_datetime(time)
                .to_zoned_datetime(self.tz())?
                .timestamp(),
            None => next_ring(now, time, &days, &self.tz())?,
        };
        if at <= now {
            bail!("{} уже прошло", self.local_time(at.as_second()));
        }
        self.add(Entry {
            days,
            ..Entry::new(Kind::Alarm, at.as_second(), title)
        })
    }

    /// Stops `stream` after `seconds`. A newer sleep timer replaces the older
    /// one.
    pub fn add_stop(
        &self,
        now: Timestamp,
        seconds: i64,
        text: &str,
        stream: &str,
    ) -> anyhow::Result<Entry> {
        if !(1..=MAX_TIMER_S).contains(&seconds) {
            bail!("таймер сна бывает от одной секунды до суток");
        }
        self.add(Entry {
            stream: stream.to_owned(),
            ..Entry::new(Kind::Stop, now.as_second() + seconds, text)
        })
    }

    /// Gives `entry` its id. One that could not be kept is not there: what the
    /// user is told failed must not ring.
    fn add(&self, entry: Entry) -> anyhow::Result<Entry> {
        let mut entries = self.entries();
        if entry.kind == Kind::Stop {
            entries.retain(|e| e.kind != Kind::Stop);
        }
        check_room(&entries, &entry.text)?;
        let id = entries.iter().map(|e| e.id).max().unwrap_or(0) + 1;
        let entry = Entry { id, ..entry };
        entries.push(entry.clone());
        if let Err(err) = self.save(&entries) {
            entries.pop();
            return Err(err);
        }
        Ok(entry)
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
            bail!("таймера {id} нет");
        };
        match (pause, e.paused_left) {
            (true, Some(_)) => bail!("таймер {id} уже на паузе"),
            (false, None) => bail!("таймер {id} не на паузе"),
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

    pub fn list(&self) -> Vec<Entry> {
        let mut entries = self.entries().clone();
        entries.sort_by_key(|e| e.at);
        entries
    }

    pub fn cancel(&self, id: u32) -> anyhow::Result<Entry> {
        let mut entries = self.entries();
        let Some(pos) = entries.iter().position(|e| e.id == id) else {
            bail!("записи {id} нет");
        };
        let entry = entries.remove(pos);
        self.save(&entries)?;
        Ok(entry)
    }

    /// Takes out and returns what is due at `now`; a repeating alarm moves to
    /// its next day.
    fn fire_due(&self, now: Timestamp) -> Vec<Entry> {
        let mut entries = self.entries();
        let (due, mut kept): (Vec<Entry>, Vec<Entry>) = entries
            .iter()
            .cloned()
            .partition(|e| e.at <= now.as_second() && e.paused_left.is_none());
        if due.is_empty() {
            return due;
        }
        for e in due.iter().filter(|e| e.kind == Kind::Alarm) {
            let next = Timestamp::from_second(e.at)
                .ok()
                .filter(|_| !e.days.is_empty())
                .map(|at| at.to_zoned_datetime(self.tz()).time())
                .and_then(|time| next_ring(now, time, &e.days, &self.tz()).ok());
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
            .map(|t| t.to_zoned_datetime(self.tz()).strftime("%Y-%m-%dT%H:%M:%S"))
            .map_or_else(|_| at.to_string(), |s| s.to_string())
    }

    pub fn tz(&self) -> TimeZone {
        lock(&self.tz).clone()
    }

    fn save(&self, entries: &[Entry]) -> anyhow::Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        write_atomic(path, &serde_json::to_vec_pretty(entries)?, false)
            .with_context(|| format!("write {}", path.display()))
    }

    fn entries(&self) -> MutexGuard<'_, Vec<Entry>> {
        lock(&self.entries)
    }
}

fn read(path: &Path) -> anyhow::Result<Vec<Entry>> {
    match std::fs::read(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        read => {
            let text = read.with_context(|| format!("read {}", path.display()))?;
            serde_json::from_slice(&text).with_context(|| format!("parse {}", path.display()))
        }
    }
}

/// `entry` as it is to be told at `now`, or nothing when it is too late.
fn timely(entry: Entry, now: Timestamp) -> Option<Entry> {
    if now.as_second() - entry.at <= LATE_S {
        return Some(entry);
    }
    if entry.kind == Kind::Reminder {
        let text = format!("Пропущено напоминание: {}", entry.text);
        return Some(Entry { text, ..entry });
    }
    log(format_args!(
        "schedule: {:?} {} came due while the speaker was off, dropped",
        entry.kind, entry.id
    ));
    None
}

fn check_room(entries: &[Entry], text: &str) -> anyhow::Result<()> {
    if entries.len() >= MAX_ENTRIES {
        bail!("уже есть {MAX_ENTRIES} таймеров и напоминаний, больше не поместится");
    }
    if text.chars().count() > MAX_TEXT_CHARS {
        bail!("текст длиннее {MAX_TEXT_CHARS} знаков");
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
    bail!("не нашлось дня для будильника")
}

#[cfg(test)]
mod tests {
    use super::*;
    use stationd_helpers::testing::temp_dir;

    fn utc_plus_7() -> TimeZone {
        TimeZone::get("Asia/Bangkok").unwrap()
    }

    fn schedule(path: Option<PathBuf>) -> Schedule {
        Schedule::load(path, utc_plus_7())
    }

    /// 2026-12-02 23:00:00 in Bangkok (UTC+7).
    fn now() -> Timestamp {
        "2026-12-02T16:00:00Z".parse().unwrap()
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
        let dir = temp_dir("schedule");
        let path = dir.join("schedule.json");
        let old = r#"[{"id": 3, "kind": "timer", "at": 1, "text": "чай", "local": true}]"#;
        std::fs::write(&path, old).unwrap();
        let s = schedule(Some(path.clone()));
        std::fs::remove_dir_all(dir).unwrap();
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
        let dir = temp_dir("schedule");
        let path = dir.join("schedule.json");
        let s = schedule(Some(path.clone()));
        s.add_reminder(now(), "2026-12-03T08:00", "зарядка")
            .unwrap();
        s.add_reminder(now(), "2026-12-03T09:00", "работа").unwrap();
        s.cancel(1).unwrap();
        let again = schedule(Some(path.clone()));
        let list = again.list();
        assert_eq!(list.len(), 1);
        assert_eq!((list[0].id, list[0].text.as_str()), (2, "работа"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_broken_file_is_put_aside() {
        let dir = temp_dir("schedule");
        let path = dir.join("schedule.json");
        std::fs::write(&path, "[{").unwrap();
        let s = schedule(Some(path.clone()));
        assert!(s.list().is_empty());
        s.add_timer(now(), 60, "").unwrap();
        let kept = std::fs::read_to_string(dir.join("schedule.json.bad")).unwrap();
        assert_eq!(kept, "[{");
        assert_eq!(schedule(Some(path)).list().len(), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn what_could_not_be_kept_does_not_ring() {
        let dir = temp_dir("schedule");
        std::fs::write(dir.join("full"), "").unwrap();
        let s = schedule(Some(dir.join("full/schedule.json")));
        assert!(s.add_timer(now(), 60, "").is_err());
        assert!(s.list().is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn another_zone_keeps_the_time_on_the_clock() {
        let s = schedule(None);
        s.add_alarm(now(), "07:00", None, &[], "").unwrap();
        s.add_timer(now(), 60, "").unwrap();
        s.set_tz(TimeZone::get("Europe/Moscow").unwrap());
        let list = s.list();
        assert_eq!(list[0].at, now().as_second() + 60);
        assert_eq!(s.local_time(list[1].at), "2026-12-03T07:00:00");
    }

    #[test]
    fn what_came_due_long_ago_does_not_ring() {
        let s = schedule(None);
        s.add_timer(now(), 60, "чай").unwrap();
        s.add_reminder(now(), "2026-12-02T23:01", "плита").unwrap();
        let due = s.fire_due(now() + jiff::SignedDuration::from_secs(3600));
        let hour_later = now() + jiff::SignedDuration::from_secs(3600);
        let told: Vec<Entry> = due
            .iter()
            .cloned()
            .filter_map(|e| timely(e, hour_later))
            .collect();
        assert_eq!(told.len(), 1);
        assert_eq!(told[0].text, "Пропущено напоминание: плита");
        let soon = now() + jiff::SignedDuration::from_secs(90);
        assert!(due.into_iter().all(|e| timely(e, soon).is_some()));
    }

    #[test]
    fn commands_about_entries_are_carried_out_here() {
        let s = schedule(None);
        let timer = Command::AddTimer {
            seconds: 60,
            title: String::new(),
        };
        assert!(matches!(s.act(&timer, None), Some(Ok(Done::Entry(e))) if e.id == 1));
        let sleep = Command::AddStop {
            seconds: 60,
            title: String::new(),
        };
        assert!(s.act(&sleep, None).unwrap().is_err(), "nothing is playing");
        s.act(&sleep, Some("s1")).unwrap().unwrap();
        assert_eq!(s.act(&Command::ClearStop, None), Some(Ok(Done::Nothing)));
        assert_eq!(s.list().len(), 1);
        assert!(s.act(&Command::Cancel(9), None).unwrap().is_err());
        assert_eq!(s.act(&Command::Pause, None), None);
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
        let fired = s.fire_due(ring);
        assert_eq!(fired.len(), 2);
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
    fn a_sleep_timer_replaces_the_last_one() {
        let s = schedule(None);
        s.add_stop(now(), 1800, "дождь", "s1").unwrap();
        let last = s.add_stop(now(), 600, "море", "s1").unwrap();
        assert_eq!(s.list().len(), 1);
        assert!(s.add_stop(now(), 0, "", "s1").is_err());
        let fired = s.fire_due(Timestamp::from_second(last.at).unwrap());
        assert_eq!(
            (fired[0].kind, fired[0].stream.as_str()),
            (Kind::Stop, "s1")
        );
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
