//! What the cloud told stationd to remember, and how the speaker looks to it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use jiff::Timestamp;
use serde::Serialize;
use serde::de::DeserializeOwned;
use stationd_core::{By, Command, Entry, Kind, Phase, State, Stream};
use stationd_helpers::fs::write_atomic;
use stationd_helpers::journal::log;

use crate::actions::{Callback, Callbacks};
use crate::proto::client::{
    AlarmState, AudioPlayer, Bluetooth, CurrentlyPlaying, DeviceState, Reminder, Reminders, Timer,
    Timers,
};
use crate::quiet::Quiet;

/// Names of the entries the cloud did not add.
const OURS: &str = "stationd-";

/// A stream of the cloud's in the player.
#[derive(Clone)]
pub struct Current {
    pub stream: Stream,
    pub on: Callbacks,
    pub repeat: bool,
}

pub struct Memory {
    dir: PathBuf,
    /// Which entry each id of the cloud stands for.
    ids: BTreeMap<String, u32>,
    melody: Option<Callback>,
    pub alarm_level: Option<u8>,
    pub current: Option<Current>,
    /// What to ask for when the track is over, else its `on_finished`.
    pub next: Option<Callback>,
    /// Streams that did not play since the last one that did.
    pub failures: u32,
    /// The cloud forbade Alice to answer.
    pub blocked: bool,
    pub no_follow_up: bool,
    pub quiet: Quiet,
    /// The app's settings as last carried out.
    pub settings: Vec<Command>,
}

impl Memory {
    pub fn load(dir: &Path) -> Self {
        Self {
            dir: dir.to_owned(),
            ids: read(&dir.join("yandex-schedule.json")).unwrap_or_default(),
            melody: read(&dir.join("alarm-melody.json")).unwrap_or_default(),
            // Kept by the speaker.
            alarm_level: read(&dir.join("alarm-level.json")),
            current: None,
            next: None,
            failures: 0,
            blocked: false,
            no_follow_up: false,
            quiet: Quiet::load(dir.join("quiet.json")),
            settings: Vec::new(),
        }
    }

    pub fn has_next(&self) -> bool {
        let current = self.current.as_ref();
        self.next.is_some() || current.is_some_and(|c| c.on.finished.is_some())
    }

    pub fn take_next(&mut self) -> Option<Callback> {
        let finished = || self.current.as_mut()?.on.finished.take();
        self.next.take().or_else(finished)
    }

    pub fn melody(&self) -> Option<&Callback> {
        self.melody.as_ref()
    }

    pub fn set_melody(&mut self, melody: Option<Callback>) {
        self.melody = melody;
        self.save("alarm-melody.json", &self.melody);
    }

    pub fn name_entry(&mut self, cloud_id: String, entry: u32) {
        self.change_ids(|ids| {
            ids.retain(|_, id| *id != entry);
            if !cloud_id.is_empty() {
                ids.insert(cloud_id, entry);
            }
        });
    }

    /// Forgets the ids of entries that rang or were cancelled: their numbers
    /// are given to new ones.
    pub fn forget_gone(&mut self, entries: &[Entry]) {
        self.change_ids(|ids| ids.retain(|_, id| entries.iter().any(|e| e.id == *id)));
    }

    /// The entry the cloud means; no id is the next one to come.
    pub fn entry(&self, entries: &[Entry], kind: Kind, cloud_id: &str) -> Option<u32> {
        let mut entries = entries.iter().filter(|e| e.kind == kind).map(|e| e.id);
        if cloud_id.is_empty() {
            return entries.next();
        }
        let ours = || cloud_id.strip_prefix(OURS)?.parse().ok();
        let id = self.ids.get(cloud_id).copied().or_else(ours)?;
        entries.find(|e| *e == id)
    }

    fn change_ids(&mut self, change: impl FnOnce(&mut BTreeMap<String, u32>)) {
        let old = self.ids.clone();
        change(&mut self.ids);
        if self.ids != old {
            self.save("yandex-schedule.json", &self.ids);
        }
    }

    fn save(&self, name: &str, what: &impl Serialize) {
        let saved = serde_json::to_vec_pretty(what)
            .map_err(Into::into)
            .and_then(|text| write_atomic(&self.dir.join(name), &text, false));
        if let Err(err) = saved {
            log(format_args!("alice: save {name}: {err}"));
        }
    }

    /// What Alice answers by.
    pub fn device_state(&self, device_id: &str, tz: &str, state: &State) -> DeviceState {
        let alarms = self.calendar(&state.entries);
        let ringing = |alarm| state.phase == Phase::Ringing { alarm };
        let alarm_state =
            (!alarms.is_empty() || ringing(true) || self.alarm_level.is_some()).then(|| {
                AlarmState {
                    icalendar: alarms.clone(),
                    currently_playing: ringing(true),
                    max_sound_level: self.alarm_level.map(Into::into),
                }
            });
        let now = state.now.as_ref().filter(|now| now.by == By::Cloud);
        DeviceState {
            device_id: device_id.to_owned(),
            sound_level: state.volume.into(),
            sound_muted: state.muted,
            alarms_state: alarms,
            alarm_state,
            timers: self.timers(&state.entries, ringing(false)),
            audio_player: now.map(|now| AudioPlayer {
                state: if now.playing { 2 } else { 3 },
                offset_ms: i32::try_from(now.position_ms).unwrap_or(i32::MAX),
                currently_playing: Some(CurrentlyPlaying {
                    stream_id: now.id.clone(),
                }),
            }),
            bluetooth: state.bluetooth.then_some(Bluetooth {}),
            reminders: self.reminders(&state.entries, device_id, tz),
        }
    }

    fn cloud_id(&self, entry_id: u32) -> String {
        self.ids
            .iter()
            .find(|(_, id)| **id == entry_id)
            .map_or_else(|| format!("{OURS}{entry_id}"), |(id, _)| id.clone())
    }

    fn timers(&self, entries: &[Entry], ringing: bool) -> Option<Timers> {
        let now = Timestamp::now().as_second();
        let mut active: Vec<Timer> = entries
            .iter()
            .filter(|e| e.kind == Kind::Timer)
            .map(|e| {
                let left = e.paused_left.unwrap_or(e.at - now).max(0);
                let duration = e.duration.unwrap_or(left).max(0);
                let start = e.started_at.unwrap_or(e.at - duration).max(0);
                Timer {
                    timer_id: self.cloud_id(e.id),
                    start_timestamp: u64::try_from(start).unwrap_or_default(),
                    duration: duration as u32,
                    remaining: left as u32,
                    currently_playing: false,
                    paused: e.paused_left.is_some(),
                }
            })
            .collect();
        // It is no longer among the entries.
        if ringing {
            active.push(Timer {
                timer_id: "ringing".into(),
                start_timestamp: u64::try_from(now).unwrap_or_default(),
                currently_playing: true,
                ..Timer::default()
            });
        }
        (!active.is_empty()).then_some(Timers { active })
    }

    fn reminders(&self, entries: &[Entry], device_id: &str, tz: &str) -> Option<Reminders> {
        let list: Vec<Reminder> = entries
            .iter()
            .filter(|e| e.kind == Kind::Reminder)
            .map(|e| Reminder {
                id: self.cloud_id(e.id),
                text: e.text.clone(),
                epoch: e.at.to_string(),
                time_zone: tz.to_owned(),
                origin: device_id.to_owned(),
            })
            .collect();
        (!list.is_empty()).then_some(Reminders {
            list,
            sync_state: 1,
        })
    }

    /// The alarms in iCalendar; empty without any.
    fn calendar(&self, entries: &[Entry]) -> String {
        const DAYS: [&str; 7] = ["MO", "TU", "WE", "TH", "FR", "SA", "SU"];
        let events: String = entries
            .iter()
            .filter(|e| e.kind == Kind::Alarm)
            .filter_map(|e| {
                let at = Timestamp::from_second(e.at).ok()?;
                let at = at.strftime("%Y%m%dT%H%M%SZ");
                let uid = self.cloud_id(e.id);
                let title = escaped(&e.text);
                let days: Vec<&str> = e
                    .days
                    .iter()
                    .filter_map(|d| DAYS.get(usize::from(*d).checked_sub(1)?).copied())
                    .collect();
                let repeat = match days.is_empty() {
                    true => String::new(),
                    false => format!("RRULE:FREQ=WEEKLY;BYDAY={}\r\n", days.join(",")),
                };
                Some(format!(
                    "BEGIN:VEVENT\r\nUID:{uid}\r\nSUMMARY:{title}\r\nDTSTART:{at}\r\nDTEND:{at}\r\n{repeat}\
                     BEGIN:VALARM\r\nTRIGGER:PT0S\r\nACTION:AUDIO\r\nEND:VALARM\r\nEND:VEVENT\r\n"
                ))
            })
            .collect();
        if events.is_empty() {
            return events;
        }
        format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Yandex LTD//NONSGML Quasar//EN\r\n\
             {events}END:VCALENDAR\r\n"
        )
    }
}

/// A text for iCalendar.
fn escaped(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        match c {
            '\\' | ';' | ',' => out.extend(['\\', c]),
            c if c.is_control() => out.push(' '),
            c => out.push(c),
        }
    }
    out
}

/// `None` for a file that is not there; one that cannot be read is logged.
fn read<T: DeserializeOwned>(path: &Path) -> Option<T> {
    let text = match std::fs::read(path) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return None,
        read => read.with_context(|| format!("read {}", path.display())),
    };
    let parsed: Result<T> = text.and_then(|text| {
        serde_json::from_slice(&text).with_context(|| format!("parse {}", path.display()))
    });
    parsed
        .inspect_err(|err| log(format_args!("alice: {err:#}")))
        .ok()
}

#[cfg(test)]
mod tests {
    use stationd_core::Now;
    use stationd_helpers::testing::temp_dir;

    use super::*;

    fn entry(id: u32, kind: Kind) -> Entry {
        Entry {
            id,
            kind,
            at: 1_900_000_000,
            text: "Хлеб".into(),
            days: Vec::new(),
            paused_left: None,
            duration: None,
            started_at: None,
            stream: String::new(),
        }
    }

    #[test]
    fn cloud_ids_outlive_a_restart_but_not_their_entries() {
        let dir = temp_dir("memory");
        let entries = [
            entry(1, Kind::Alarm),
            entry(2, Kind::Timer),
            entry(3, Kind::Alarm),
        ];
        let mut memory = Memory::load(&dir);
        memory.name_entry("ya-1".into(), 1);
        memory.name_entry("ya-3".into(), 3);
        memory.set_melody(Some(Callback {
            name: "melody".into(),
            payload: serde_json::json!({"a": 1}),
        }));
        std::fs::write(dir.join("alarm-level.json"), "9").unwrap();

        let mut memory = Memory::load(&dir);
        assert_eq!(memory.melody().unwrap().name, "melody");
        assert_eq!(memory.alarm_level, Some(9));
        let found = |memory: &Memory, id: &str| memory.entry(&entries, Kind::Alarm, id);
        assert_eq!(found(&memory, "ya-3"), Some(3));
        assert_eq!(found(&memory, "stationd-1"), Some(1));
        assert_eq!(found(&memory, ""), Some(1));
        assert_eq!(found(&memory, "stationd-2"), None, "it is a timer");
        assert_eq!(found(&memory, "unknown"), None);

        memory.forget_gone(&entries[..2]);
        assert_eq!(found(&memory, "ya-3"), None, "3 may be another one now");
        assert_eq!(found(&Memory::load(&dir), "ya-3"), None);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_cloud_sees_entries_and_its_own_stream() {
        let dir = temp_dir("memory");
        let mut memory = Memory::load(&dir);
        memory.name_entry("ya-2".into(), 2);
        let state = State {
            volume: 4,
            now: Some(Now {
                id: "track".into(),
                title: String::new(),
                subtitle: String::new(),
                by: By::Cloud,
                playing: false,
                position_ms: 1500,
                duration_ms: None,
                seekable: true,
            }),
            entries: vec![
                Entry {
                    days: vec![1, 3, 5],
                    ..entry(1, Kind::Alarm)
                },
                Entry {
                    paused_left: Some(30),
                    ..entry(2, Kind::Timer)
                },
                entry(3, Kind::Reminder),
            ],
            ..State::default()
        };
        let seen = memory.device_state("L00TEST", "UTC", &state);
        assert_eq!(seen.sound_level, 4);
        assert!(seen.alarms_state.contains("BYDAY=MO,WE,FR"));
        assert!(!seen.alarm_state.unwrap().currently_playing);
        let timer = &seen.timers.unwrap().active[0];
        assert_eq!((timer.timer_id.as_str(), timer.remaining), ("ya-2", 30));
        assert!(timer.paused);
        assert_eq!(seen.reminders.unwrap().list[0].id, "stationd-3");
        let player = seen.audio_player.unwrap();
        assert_eq!((player.state, player.offset_ms), (3, 1500));

        let ringing = State {
            phase: Phase::Ringing { alarm: false },
            entries: vec![Entry {
                paused_left: Some(30),
                duration: Some(120),
                started_at: Some(1_899_999_880),
                ..entry(2, Kind::Timer)
            }],
            now: state.now.map(|now| Now {
                by: By::Skill,
                ..now
            }),
            ..State::default()
        };
        let seen = memory.device_state("L00TEST", "UTC", &ringing);
        let active = &seen.timers.unwrap().active;
        assert_eq!(active.len(), 2);
        assert_eq!((active[0].duration, active[0].remaining), (120, 30));
        assert!(active[1].currently_playing);
        assert!(seen.alarm_state.is_none() && seen.audio_player.is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
