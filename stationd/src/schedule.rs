//! Timers, alarms, reminders and sleep timers, kept in a file so they
//! outlive a restart.
//!
//! Timers and alarms run on the speaker itself and ring its own sound; the
//! entry here only lets the model list and cancel them. With stationd's
//! own voice they ring in stationd instead: when one is due, a
//! [`ring_directive`] goes to the voice, and aliced is not needed. A
//! reminder is spoken: when it is due, a [`say_directive`] is pushed to the
//! connected aliced. A sleep timer stops the speaker's player.

use std::path::PathBuf;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

use anyhow::{Context, bail};
use jiff::Timestamp;
use jiff::civil::{Date, DateTime, Time};
use jiff::tz::TimeZone;
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

use crate::device::{
    AlarmDays, Player, alarm_add_directive, alarm_cancel_directive, audio_stop_directive,
    is_stationd_action, played_id, ring_directive, say_directive, stream_field,
    timer_cancel_directive, timer_pause_directive, timer_resume_directive, timer_set_directive,
};
use crate::journal::log;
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
    /// A timer or alarm that stationd rings, not the speaker.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub local: bool,
    /// The stream a sleep timer stops; it is dropped once that stream stops.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub stream: String,
}

pub struct Schedule {
    path: Option<PathBuf>,
    tz: TimeZone,
    entries: Mutex<Vec<Entry>>,
    push: broadcast::Sender<Vec<Directive>>,
    /// Unix seconds of the last alarm that came due.
    last_alarm: AtomicI64,
    /// Receivers of `push` that are stationd's own, not aliced.
    local: AtomicUsize,
    /// New timers and alarms ring in stationd.
    ring_here: bool,
    /// The stream the player plays, as far as stationd knows.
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
            push: broadcast::channel(PUSH_BACKLOG).0,
            last_alarm: AtomicI64::new(0),
            local: AtomicUsize::new(0),
            ring_here: false,
            playing: Mutex::default(),
        })
    }

    /// Lets stationd ring new timers and alarms itself, for its own voice.
    pub fn ringing_here(self, ring_here: bool) -> Self {
        Self { ring_here, ..self }
    }

    /// Directives for the connected aliced.
    pub fn subscribe(&self) -> broadcast::Receiver<Vec<Directive>> {
        self.push.subscribe()
    }

    /// Directives for stationd's own voice, which speaks the reminders; it
    /// lives as long as stationd, so it is never counted off.
    pub fn subscribe_local(&self) -> broadcast::Receiver<Vec<Directive>> {
        self.local.fetch_add(1, Ordering::Relaxed);
        self.push.subscribe()
    }

    fn aliced(&self) -> bool {
        self.push.receiver_count() > self.local.load(Ordering::Relaxed)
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
            days: Vec::new(),
            paused_left: None,
            local: self.ring_here,
            stream: String::new(),
        };
        if !entry.local {
            let start = u64::try_from(now.as_second()).unwrap_or_default();
            let set = timer_set_directive(&device_id(entry.id), start, seconds as u32, title);
            self.send(vec![set])?;
        }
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
            local: false,
            stream: String::new(),
        };
        entries.push(entry.clone());
        self.save(&entries)?;
        Ok(entry)
    }

    /// Sets a speaker alarm at the local `time`, `HH:MM`: on `days`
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
            local: self.ring_here,
            stream: String::new(),
        };
        if !entry.local {
            let ring = match entry.days.as_slice() {
                [] => AlarmDays::Once(at.to_zoned_datetime(self.tz.clone()).date()),
                days => AlarmDays::Weekdays(days.to_vec()),
            };
            let add = alarm_add_directive(&device_id(entry.id), time, &ring, &self.tz, &entry.text);
            self.send(vec![add])?;
        }
        entries.push(entry.clone());
        self.save(&entries)?;
        Ok(entry)
    }

    /// Stops the stream playing now after `minutes`. A newer sleep timer
    /// replaces the older one.
    pub fn add_stop(&self, now: Timestamp, minutes: i64, text: &str) -> anyhow::Result<Entry> {
        if !(1..=MAX_TIMER_S / 60).contains(&minutes) {
            bail!("a sleep timer runs from 1 to {} minutes", MAX_TIMER_S / 60);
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
            at: now.as_second() + minutes * 60,
            text: text.to_owned(),
            days: Vec::new(),
            paused_left: None,
            local: false,
            stream,
        };
        entries.push(entry.clone());
        self.save(&entries)?;
        Ok(entry)
    }

    /// The player as a request saw it.
    pub fn observe(&self, player: &Player) {
        match player.state {
            "unknown" => {}
            "playing" | "buffering" => self.now_playing(Some(player.stream_id.clone())),
            _ => self.now_playing(None),
        }
    }

    fn playing(&self) -> Option<String> {
        lock(&self.playing).clone()
    }

    /// Follows the player through what stationd sends it: a pause, a stop,
    /// the end of the stream or another stream ends the sleep timer.
    fn follow(&self, directives: &[Directive]) {
        for d in directives {
            match d.name.as_str() {
                "audio_play" => {
                    let id = match stream_field(d, "id") {
                        Some(prost_types::value::Kind::StringValue(id)) => id.clone(),
                        _ => String::new(),
                    };
                    self.now_playing(Some(id));
                }
                "audio_stop" | "player_pause" => self.now_playing(None),
                _ if played_id(d).is_some_and(|id| self.playing().as_deref() == Some(id)) => {
                    self.now_playing(None);
                }
                _ => {}
            }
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

    /// Pauses (`true`) or resumes a speaker timer.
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
                if !e.local {
                    self.send(vec![timer_pause_directive(&device_id(id))])?;
                }
                e.paused_left = Some((e.at - now.as_second()).max(0));
            }
            (false, Some(left)) => {
                if !e.local {
                    self.send(vec![timer_resume_directive(&device_id(id))])?;
                }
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
        match entries[pos].kind {
            _ if entries[pos].local => {}
            Kind::Timer => self.send(vec![timer_cancel_directive(&device_id(id))])?,
            Kind::Alarm => self.send(vec![alarm_cancel_directive(&device_id(id))])?,
            Kind::Reminder | Kind::Stop => {}
        }
        let entry = entries.remove(pos);
        self.save(&entries)?;
        Ok(entry)
    }

    /// Drops what is due at `now`, speaks the due reminders, rings stationd's
    /// own timers and alarms and stops the player for a due sleep timer; a
    /// repeating alarm moves to its next day. What needs aliced waits while
    /// none is connected; the speaker's timers and alarms ring anyway.
    pub fn fire_due(&self, now: Timestamp) -> anyhow::Result<Vec<Entry>> {
        let (aliced, spoken) = (self.aliced(), self.push.receiver_count() > 0);
        let playing = self.playing();
        let mut entries = self.entries();
        let (due, mut kept): (Vec<Entry>, Vec<Entry>) = entries.iter().cloned().partition(|e| {
            let ready = match e.kind {
                Kind::Timer | Kind::Alarm => !e.local || spoken,
                Kind::Reminder => spoken,
                Kind::Stop => aliced,
            };
            e.at <= now.as_second() && e.paused_left.is_none() && ready
        });
        if due.is_empty() {
            return Ok(due);
        }
        let pushed: Vec<Directive> = due
            .iter()
            .filter_map(|e| match e.kind {
                Kind::Reminder => Some(say_directive(&format!("Напоминаю: {}", e.text))),
                // Unknown after a restart: the stream may still play.
                Kind::Stop if playing.as_ref().is_some_and(|p| *p != e.stream) => {
                    log(format_args!("sleep timer: stream changed, skipped"));
                    None
                }
                Kind::Stop => Some(audio_stop_directive()),
                Kind::Timer | Kind::Alarm if e.local => {
                    Some(ring_directive(e.kind == Kind::Alarm, &e.text))
                }
                Kind::Timer | Kind::Alarm => None,
            })
            .collect();
        if !pushed.is_empty() {
            self.push_out(pushed.clone())?;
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
        self.save(&entries)?;
        drop(entries);
        self.follow(&pushed);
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

    /// Pushes `directives` to the connected aliced; a reminder or a ring
    /// may go to stationd's own voice alone.
    pub(crate) fn send(&self, directives: Vec<Directive>) -> anyhow::Result<()> {
        self.push_out(directives.clone())?;
        self.follow(&directives);
        Ok(())
    }

    /// [`Self::send`] for a caller holding the entries.
    fn push_out(&self, directives: Vec<Directive>) -> anyhow::Result<()> {
        if !self.aliced() && !directives.iter().all(is_stationd_action) {
            bail!("the speaker is not connected");
        }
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
    fn player(state: &'static str, stream_id: &str) -> Player {
        Player {
            state,
            stream_id: stream_id.into(),
            offset_ms: 0,
        }
    }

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
    fn alarm_rings_at_the_next_matching_local_time() {
        let s = schedule(None);
        let mut rx = s.subscribe();
        // 23:00 Wednesday local; 07:00 comes tomorrow, Thursday.
        let once = s.add_alarm(now(), "07:00", None, &[], "").unwrap();
        assert_eq!(s.local_time(once.at), "2026-12-03T07:00:00");
        let raw = crate::proto::AlarmAddDirective::decode(
            rx.try_recv().unwrap()[0].payload_raw.as_slice(),
        )
        .unwrap();
        assert_eq!(raw.alarm.unwrap().alarm_id, "stationd-1");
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
        let mut rx = s.subscribe();
        let daily = s
            .add_alarm(now(), "07:00", None, &[1, 2, 3, 4, 5], "")
            .unwrap();
        let once = s.add_alarm(now(), "07:00", None, &[], "").unwrap();
        let ring = Timestamp::from_second(daily.at).unwrap();
        assert!(!s.alarm_rang_within(ring, 1800));
        let fired = s.fire_due(ring).unwrap();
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
        let mut names = Vec::new();
        while let Ok(pushed) = rx.try_recv() {
            names.extend(pushed.into_iter().map(|d| d.name));
        }
        assert_eq!(
            names,
            [
                "alarm_add_directive",
                "alarm_add_directive",
                "alarm_cancel_directive"
            ]
        );
    }

    #[test]
    fn a_paused_timer_keeps_its_time_left() {
        let s = schedule(None);
        let mut rx = s.subscribe();
        s.add_timer(now(), 300, "").unwrap();
        rx.try_recv().unwrap();
        let later = now() + jiff::SignedDuration::from_secs(100);
        let paused = s.pause(later, 1, true).unwrap();
        assert_eq!(paused.paused_left, Some(200));
        assert_eq!(rx.try_recv().unwrap()[0].name, "timer_pause_directive");
        assert!(s.pause(later, 1, true).is_err());
        let much_later = now() + jiff::SignedDuration::from_secs(1000);
        assert!(s.fire_due(much_later).unwrap().is_empty());
        let resumed = s.pause(much_later, 1, false).unwrap();
        assert_eq!(
            (resumed.at, resumed.paused_left),
            (much_later.as_second() + 200, None)
        );
        assert_eq!(rx.try_recv().unwrap()[0].name, "timer_resume_directive");
        assert!(s.pause(much_later, 1, false).is_err());
        assert!(s.pause(much_later, 9, true).is_err());
    }

    #[test]
    fn a_sleep_timer_stops_the_player_and_replaces_the_last_one() {
        let s = schedule(None);
        let mut rx = s.subscribe();
        assert!(
            s.add_stop(now(), 30, "дождь").is_err(),
            "nothing is playing"
        );
        s.observe(&player("playing", "s1"));
        s.add_stop(now(), 30, "дождь").unwrap();
        let last = s.add_stop(now(), 10, "море").unwrap();
        assert_eq!(s.list().len(), 1);
        assert!(s.add_stop(now(), 0, "").is_err());
        let fired = s
            .fire_due(Timestamp::from_second(last.at).unwrap())
            .unwrap();
        assert_eq!(fired[0].kind, Kind::Stop);
        assert_eq!(rx.try_recv().unwrap()[0].name, "audio_stop");
        s.observe(&player("playing", "s1"));
        s.add_stop(now(), 10, "").unwrap();
        s.clear_stop().unwrap();
        assert!(s.list().is_empty());
    }

    #[test]
    fn a_sleep_timer_goes_when_its_stream_stops_pauses_or_changes() {
        use crate::device::{
            audio_play_directive, played_directive, player_pause_directives, stop_directive,
        };
        let s = schedule(None);
        let _rx = s.subscribe();
        let set = |s: &Schedule| {
            s.send(vec![audio_play_directive("s1", "http://x/a.mp3", "", 0)])
                .unwrap();
            s.add_stop(now(), 30, "").unwrap();
        };
        type Stop<'a> = &'a dyn Fn(&Schedule);
        let cases: [(&str, Stop); 7] = [
            ("the action button", &|s| {
                s.send(vec![stop_directive(), audio_stop_directive()])
                    .unwrap();
            }),
            ("a pause", &|s| s.send(player_pause_directives()).unwrap()),
            ("another stream", &|s| {
                s.send(vec![audio_play_directive("s2", "http://x/b.mp3", "", 0)])
                    .unwrap();
            }),
            ("the stream's end", &|s| {
                s.send(vec![played_directive("s1")]).unwrap();
            }),
            ("maind paused it", &|s| s.observe(&player("paused", "s1"))),
            ("maind stopped it", &|s| s.observe(&player("stopped", "s1"))),
            ("maind plays another", &|s| {
                s.observe(&player("playing", "s3"))
            }),
        ];
        for (what, stop) in cases {
            set(&s);
            stop(&s);
            assert!(s.list().is_empty(), "{what}");
        }
        set(&s);
        s.observe(&player("playing", "s1"));
        s.send(vec![played_directive("s0")]).unwrap();
        s.observe(&player("unknown", ""));
        assert_eq!(s.list().len(), 1, "the same stream plays on");
    }

    #[test]
    fn a_sleep_timer_left_by_another_stream_stops_nothing() {
        let s = schedule(None);
        let mut rx = s.subscribe();
        s.observe(&player("playing", "s1"));
        let stop = s.add_stop(now(), 1, "").unwrap();
        // As if the stream changed unseen, the entry kept.
        *lock(&s.playing) = Some("s2".into());
        let due = Timestamp::from_second(stop.at).unwrap();
        assert_eq!(s.fire_due(due).unwrap()[0].kind, Kind::Stop);
        assert!(rx.try_recv().is_err(), "no audio_stop");
        assert!(s.list().is_empty());
    }

    #[test]
    fn own_voice_speaks_reminders_but_the_player_waits_for_aliced() {
        let s = schedule(None);
        let mut voice = s.subscribe_local();
        s.add_reminder(now(), "2026-12-02T23:01", "чай").unwrap();
        s.observe(&player("playing", "s1"));
        s.add_stop(now(), 2, "дождь").unwrap();
        let later = now() + jiff::SignedDuration::from_secs(180);
        let fired = s.fire_due(later).unwrap();
        assert_eq!(
            fired.iter().map(|e| e.kind).collect::<Vec<_>>(),
            [Kind::Reminder]
        );
        assert_eq!(voice.try_recv().unwrap()[0].name, crate::device::SAY_ACTION);
        let err = s.send(vec![audio_stop_directive()]).unwrap_err();
        assert_eq!(err.to_string(), "the speaker is not connected");
        let mut aliced = s.subscribe();
        assert_eq!(s.fire_due(later).unwrap()[0].kind, Kind::Stop);
        assert_eq!(aliced.try_recv().unwrap()[0].name, "audio_stop");
    }

    #[test]
    fn own_voice_rings_its_timers_and_alarms_without_aliced() {
        use crate::device::rings_alarm;
        let path = temp_path();
        let s = schedule(Some(path.clone())).ringing_here(true);
        let mut voice = s.subscribe_local();
        let timer = s.add_timer(now(), 60, "чай").unwrap();
        let alarm = s.add_alarm(now(), "23:02", None, &[], "").unwrap();
        assert!(timer.local && alarm.local);
        assert!(voice.try_recv().is_err(), "nothing for the speaker");
        s.pause(now(), timer.id, true).unwrap();
        s.pause(now(), timer.id, false).unwrap();
        assert!(voice.try_recv().is_err());
        let fired = s
            .fire_due(now() + jiff::SignedDuration::from_secs(60))
            .unwrap();
        assert_eq!(fired[0].kind, Kind::Timer);
        assert_eq!(rings_alarm(&voice.try_recv().unwrap()[0]), Some(false));
        let ring = Timestamp::from_second(alarm.at).unwrap();
        assert_eq!(s.fire_due(ring).unwrap()[0].kind, Kind::Alarm);
        assert_eq!(rings_alarm(&voice.try_recv().unwrap()[0]), Some(true));
        assert!(s.alarm_rang_within(ring, 1800));
        let again = schedule(Some(path.clone())).ringing_here(true);
        again.add_timer(now(), 60, "").unwrap();
        assert!(again.list()[0].local, "kept on disk");
        again.cancel(1).unwrap();
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn the_speakers_own_timers_still_ring_there_with_own_voice() {
        let s = schedule(None);
        let mut aliced = s.subscribe();
        s.add_timer(now(), 60, "").unwrap();
        aliced.try_recv().unwrap();
        drop(aliced);
        let s = s.ringing_here(true);
        let mut voice = s.subscribe_local();
        let later = now() + jiff::SignedDuration::from_secs(60);
        assert_eq!(s.fire_due(later).unwrap().len(), 1);
        assert!(voice.try_recv().is_err(), "the speaker rings it");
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
