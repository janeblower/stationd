//! What each directive of the cloud asks of the speaker.

use jiff::tz::TimeZone;
use prost::Message;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use stationd_core::{BtMedia, Command, Kind, Rewind, Source, Stream};

use crate::proto::directive::{
    AdjustableBands, Alarm, AlarmAdd, AlarmLevelUpdate, AlarmSoundUpdate, AlarmUpdate, Day,
    Directive, EntryRef, FixedBands, Notify, SetBlocked, SetQuiet, SetSpeed, SetTimezone, TimerSet,
};
use crate::proto::struct_json;

const SNOOZE_S: i64 = 5 * 60;
/// Loudness of the stock player's output.
const TARGET_LUFS: f64 = -14.0;
const MAX_TRUE_PEAK_DB: f64 = -1.0;

/// A server action to send back to the cloud.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Callback {
    pub name: String,
    #[serde(default)]
    pub payload: Value,
}

/// What the cloud wants to know of its stream: without these its queue
/// stops.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Callbacks {
    pub started: Option<Callback>,
    pub stopped: Option<Callback>,
    pub finished: Option<Callback>,
    pub failed: Option<Callback>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Cancel,
    Pause(bool),
}

/// The music of alarms.
#[derive(Debug, Clone, PartialEq)]
pub enum Melody {
    /// As it was.
    Same,
    Stock,
    Chosen(Callback),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Act {
    /// Here the speech is waited for: what follows comes after its end.
    Speech {
        level: Option<u8>,
    },
    /// It only accompanies the speech.
    Nothing,
    Do(Command),
    /// Several of one directive.
    All(Vec<Act>),
    Play(Box<Stream>, Box<Callbacks>),
    Next,
    Previous,
    /// Play the cloud's stream over and over.
    Repeat(bool),
    /// What to ask for when the track is over.
    Queue(Option<Callback>),
    Ask(Callback),
    /// Adds a timer or an alarm, which the cloud knows by this id, in place of
    /// the one it knew by it.
    Add(String, Command),
    AddReminder {
        id: String,
        /// Unix seconds.
        at: i64,
        text: String,
    },
    Entry(Kind, String, Change),
    Snooze(i64),
    AlarmSound {
        level: Option<u8>,
        melody: Melody,
    },
    Quiet(Option<bool>),
    Notify {
        count: usize,
        loud: bool,
    },
    Block(bool),
    /// Do not listen on after this answer.
    NoFollowUp,
}

/// `None` for what stationd does not know.
pub fn parse(d: &Directive) -> Option<Act> {
    let json = d.payload.as_ref().map_or(Value::Null, struct_json);
    sound(d, &json)
        .or_else(|| player(d, &json))
        .or_else(|| timers(d, &json))
        .or_else(|| alarms(d, &json))
        .or_else(|| speaker(d, &json))
}

fn sound(d: &Directive, json: &Value) -> Option<Act> {
    let command = match d.name.as_str() {
        "tts_play_placeholder" => {
            let level = whole(&json["sound_level"]).filter(|l| (1..=10).contains(l));
            return Some(Act::Speech {
                level: level.map(|l| l as u8),
            });
        }
        "sound_set_level" => Command::Volume(whole(&json["new_level"])?.min(10) as u8),
        "sound_louder" => Command::VolumeStep(1),
        // So the cloud spells it.
        "sound_quiter" => Command::VolumeStep(-1),
        "sound_mute" => Command::Mute(true),
        "sound_unmute" => Command::Mute(false),
        "set_fixed_equalizer_bands_directive" => {
            let gains = typed::<FixedBands>(d).map(|bands| bands.gains);
            equalizer(&gains.or_else(|| numbers(&json["gains"]))?)
        }
        "set_adjustable_equalizer_bands_directive" => {
            let typed = typed::<AdjustableBands>(d);
            let gains = typed.map(|bands| bands.bands.iter().map(|b| b.gain).collect());
            equalizer(&gains.or_else(|| gains_of(&json["bands"]))?)
        }
        _ => return None,
    };
    Some(Act::Do(command))
}

fn player(d: &Directive, json: &Value) -> Option<Act> {
    Some(match d.name.as_str() {
        "audio_play" => play(json),
        "audio_stop" => Act::Do(Command::StopPlayer),
        "player_pause" => Act::Do(Command::Pause),
        "player_continue" | "audio_player_continue_directive" => Act::Do(Command::Resume),
        "player_next_track" | "audio_player_next_directive" => Act::Next,
        "player_previous_track" | "audio_player_previous_directive" => Act::Previous,
        "audio_player_rewind" | "player_rewind" => {
            let seconds = || whole(&json["amount"]).map(|s| s.saturating_mul(1000));
            let ms = whole(&json["amount_ms"]).or_else(seconds).unwrap_or(10_000);
            let way = json["type"]
                .as_str()
                .unwrap_or_default()
                .to_ascii_lowercase();
            Act::Do(Command::Rewind(match way.as_str() {
                "backward" => Rewind::Back(ms),
                "absolute" => Rewind::To(ms),
                _ => Rewind::Forward(ms),
            }))
        }
        "audio_set_speed_level_directive" => {
            let speed = typed::<SetSpeed>(d).map(|s| s.speed);
            let speed = speed.or_else(|| json["playback_speed"].as_f64())?;
            Act::Do(Command::Speed(
                Some(speed).filter(|s| *s > 0.0)?.clamp(0.5, 2.0),
            ))
        }
        "audio_player_repeat_one_directive" => Act::Repeat(true),
        "audio_player_repeat_all_directive" | "audio_player_unrepeat_directive" => {
            Act::Repeat(false)
        }
        "clear_queue" => Act::Queue(None),
        "@@mm_stack_engine_get_next" => Act::Queue(Some(callback(d, json))),
        _ => return None,
    })
}

fn timers(d: &Directive, json: &Value) -> Option<Act> {
    let timer = |change| Some(Act::Entry(Kind::Timer, id(d, &json["timer_id"])?, change));
    match d.name.as_str() {
        "timer_set_directive" | "set_timer" => add_timer(d, json),
        "timer_cancel_directive" | "cancel_timer" => timer(Change::Cancel),
        "timer_pause_directive" | "pause_timer" => timer(Change::Pause(true)),
        "timer_resume_directive" | "resume_timer" => timer(Change::Pause(false)),
        _ => None,
    }
}

/// Of a timer or an alarm.
fn id(d: &Directive, json: &Value) -> Option<String> {
    let typed = typed::<EntryRef>(d).map(|r| r.id);
    typed
        .filter(|id| !id.is_empty())
        .or_else(|| json.as_str().map(str::to_owned))
}

fn alarms(d: &Directive, json: &Value) -> Option<Act> {
    match d.name.as_str() {
        "alarm_add_directive" => add_alarm(&typed::<AlarmAdd>(d)?.alarm?),
        "alarm_update_directive" => {
            let alarms = typed::<AlarmUpdate>(d)?.alarms;
            Some(Act::All(alarms.iter().filter_map(add_alarm).collect()))
        }
        "alarm_cancel_directive" => {
            let id = id(d, &json["alarm_id"])?;
            Some(Act::Entry(Kind::Alarm, id, Change::Cancel))
        }
        "alarm_stop" | "alarm_stop_directive" | "timer_stop_directive" => {
            Some(Act::Do(Command::Stop))
        }
        "alarm_snooze_directive" => {
            let seconds = typed::<EntryRef>(d).map(|r| i64::from(r.duration));
            let seconds = seconds.or_else(|| whole(&json["duration_sec"])?.try_into().ok());
            Some(Act::Snooze(seconds.filter(|s| *s > 0).unwrap_or(SNOOZE_S)))
        }
        "alarm_set_max_level" => alarm_level(whole(&json["new_level"])),
        "alarm_update_sound_level_directive" => {
            alarm_level(Some(typed::<AlarmLevelUpdate>(d)?.level?.max.into()))
        }
        "alarm_sound_settings_update_directive" => {
            let settings = typed::<AlarmSoundUpdate>(d)?.settings?;
            let melody = match settings.media.map(|m| m.server_action) {
                None => Melody::Same,
                Some(Some(action)) if !action.name.is_empty() => Melody::Chosen(Callback {
                    name: action.name,
                    payload: action.payload.as_ref().map_or(Value::Null, struct_json),
                }),
                Some(_) => Melody::Stock,
            };
            Some(Act::AlarmSound {
                level: settings.level.and_then(|l| level(l.max.into())),
                melody,
            })
        }
        "alarm_set_sound" => Some(Act::AlarmSound {
            level: None,
            melody: Melody::Chosen(callback_in(&json["server_action"])?),
        }),
        "alarm_reset_sound" => Some(Act::AlarmSound {
            level: None,
            melody: Melody::Stock,
        }),
        _ => None,
    }
}

fn speaker(d: &Directive, json: &Value) -> Option<Act> {
    Some(match d.name.as_str() {
        "start_bluetooth" | "connect_bluetooth_directive" => Act::Do(Command::Bluetooth(true)),
        "stop_bluetooth" | "disconnect_bluetooth_directive" => Act::Do(Command::Bluetooth(false)),
        "bluetooth_player_continue" | "bluetooth_player_resume" => bluetooth(BtMedia::Play),
        "bluetooth_player_pause" => bluetooth(BtMedia::Pause),
        "bluetooth_player_next" => bluetooth(BtMedia::Next),
        "bluetooth_player_prev" => bluetooth(BtMedia::Previous),
        "reminders_set_directive" => {
            let epoch = &json["epoch"];
            let at = epoch.as_str().and_then(|at| at.parse().ok());
            Act::AddReminder {
                id: json["id"].as_str().unwrap_or_default().to_owned(),
                at: at.or_else(|| whole(epoch)?.try_into().ok())?,
                text: json["text"].as_str()?.to_owned(),
            }
        }
        "reminders_cancel_directive" => {
            let ids = match &json["id"] {
                Value::Array(ids) => ids.as_slice(),
                id => std::slice::from_ref(id),
            };
            let ids = ids.iter().filter_map(Value::as_str);
            let cancel = |id: &str| Act::Entry(Kind::Reminder, id.to_owned(), Change::Cancel);
            // No id would be the next reminder, whichever it is.
            Act::All(ids.filter(|id| !id.is_empty()).map(cancel).collect())
        }
        "set_blocked_directive" => {
            let blocked = typed::<SetBlocked>(d).map(|b| b.blocked);
            // `false` has no bytes in protobuf.
            let blocked = blocked.or_else(|| json["blocked"].as_bool());
            Act::Do(Command::ChildLock(blocked.unwrap_or(false)))
        }
        "set_timezone" => {
            let typed = typed::<SetTimezone>(d).and_then(|t| t.timezone);
            let name = typed.map(|t| t.name);
            Act::Do(match name {
                Some(name) => timezone(&name)?,
                None => timezone(json.pointer("/timezone/timezone_name")?.as_str()?)?,
            })
        }
        "set_do_not_disturb_directive" => {
            Act::Quiet(match typed::<SetQuiet>(d).unwrap_or_default().force {
                1 => Some(false),
                2 => Some(true),
                _ => None,
            })
        }
        "notify" => {
            let told = typed::<Notify>(d).unwrap_or_default();
            Act::Notify {
                count: told.notifications.len(),
                loud: told.ring != 0,
            }
        }
        "alice_block_directive" => Act::Block(true),
        "alice_unblock_directive" => Act::Block(false),
        "invalidate_auto_listen_directive" | "stop_conversation_directive" => Act::NoFollowUp,
        "draw_animation_directive" => Act::Nothing,
        "reminders_on_shoot_semantic_frame" | "@@mm_semantic_frame" | "@@mm_typed_callback" => {
            Act::Ask(callback(d, json))
        }
        _ if d.kind == "server_action" && !d.name.is_empty() => Act::Ask(callback(d, json)),
        _ => return None,
    })
}

fn play(json: &Value) -> Act {
    let stream = &json["stream"];
    let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
    let on = |name: &str| callback_in(&json["callbacks"][name]);
    let source = Source::Url {
        url: text(&stream["url"]),
        hls: stream["format"] == "HLS",
    };
    let stream = Stream {
        subtitle: text(&json["metadata"]["subtitle"]),
        offset_ms: whole(&stream["offset_ms"]).unwrap_or_default(),
        duration_ms: whole(&stream["duration_ms"]).filter(|ms| *ms > 0),
        speed: stream["playback_speed"]
            .as_f64()
            .filter(|s| *s > 0.0)
            .unwrap_or(1.0),
        gain_db: gain_db(&stream["normalization"]),
        ..Stream::new(
            text(&stream["id"]),
            source,
            text(&json["metadata"]["title"]),
        )
    };
    let callbacks = Callbacks {
        started: on("on_started"),
        stopped: on("on_stopped"),
        finished: on("on_finished"),
        failed: on("on_failed"),
    };
    Act::Play(Box::new(stream), Box::new(callbacks))
}

/// The gain that evens out the loudness, short of clipping. The peak is in
/// dB and may be above zero.
fn gain_db(normalization: &Value) -> f64 {
    let Some(lufs) = normalization["integrated_loudness"].as_f64() else {
        return 0.0;
    };
    let peak = normalization["true_peak"].as_f64();
    let room = peak.map_or(f64::INFINITY, |peak| (MAX_TRUE_PEAK_DB - peak).max(0.0));
    (TARGET_LUFS - lufs).min(room).clamp(-24.0, 20.0)
}

fn add_timer(d: &Directive, json: &Value) -> Option<Act> {
    let (id, seconds, title) = match typed::<TimerSet>(d) {
        Some(set) => {
            let t = set.timer?;
            let left = if t.remaining > 0 {
                t.remaining
            } else {
                t.duration
            };
            (t.timer_id, i64::from(left), t.title)
        }
        None => {
            let text = |key: &str| json[key].as_str().unwrap_or_default().to_owned();
            let seconds = i64::try_from(whole(&json["duration"])?).ok()?;
            (text("timer_id"), seconds, text("title"))
        }
    };
    let seconds = seconds.max(1);
    Some(Act::Add(id, Command::AddTimer { seconds, title }))
}

fn add_alarm(alarm: &Alarm) -> Option<Act> {
    let time = alarm.local_time?;
    let days: Vec<u8> = alarm
        .activation_days
        .iter()
        .filter_map(|d| match d.day? {
            Day::Weekday(day) => u8::try_from(day).ok().filter(|d| (1..=7).contains(d)),
            Day::Date(_) => None,
        })
        .collect();
    let date = alarm.activation_days.iter().find_map(|d| match d.day? {
        Day::Date(d) if days.is_empty() => {
            Some(format!("{:04}-{:02}-{:02}", d.year, d.month, d.day))
        }
        _ => None,
    });
    let command = Command::AddAlarm {
        time: format!("{:02}:{:02}", time.hours % 24, time.minutes % 60),
        date,
        days,
        title: alarm.title.clone(),
    };
    Some(Act::Add(alarm.alarm_id.clone(), command))
}

fn alarm_level(max: Option<u64>) -> Option<Act> {
    Some(Act::AlarmSound {
        level: Some(level(max?)?),
        melody: Melody::Same,
    })
}

fn level(max: u64) -> Option<u8> {
    (max > 0).then(|| max.min(10) as u8)
}

fn bluetooth(media: BtMedia) -> Act {
    Act::Do(Command::BluetoothMedia(media))
}

/// The settings made in the app, but for the quiet hours.
pub fn settings(config: &Value) -> Vec<Command> {
    let switch = |key: &str| {
        let value = &config[key];
        let own = || value["enabled"].as_bool().or(value["active"].as_bool());
        value.as_bool().or_else(own)
    };
    let equalizer = match switch("equalizer") {
        Some(false) => Some(Command::Equalizer([0.0; 5])),
        _ => gains_of(&config["equalizer"]["bands"]).map(|gains| equalizer(&gains)),
    };
    let zone = &config["timezone"];
    let zone = zone.as_str().or_else(|| zone["timezone_name"].as_str());
    [
        equalizer,
        switch("smart_volume").map(Command::SmartVolume),
        switch("alice_pro_subscription").map(Command::AlicePro),
        switch("button_click_prohibited").map(Command::ChildLock),
        zone.and_then(timezone),
    ]
    .into_iter()
    .flatten()
    .collect()
}

fn timezone(name: &str) -> Option<Command> {
    TimeZone::get(name).ok()?;
    Some(Command::TimeZone(name.to_owned()))
}

fn equalizer(gains: &[f64]) -> Command {
    let mut bands = [0.0; 5];
    for (band, gain) in bands.iter_mut().zip(gains) {
        *band = gain.clamp(-12.0, 12.0);
    }
    Command::Equalizer(bands)
}

fn gains_of(bands: &Value) -> Option<Vec<f64>> {
    let gains = bands.as_array()?.iter().filter_map(|b| b["gain"].as_f64());
    Some(gains.collect()).filter(|g: &Vec<f64>| !g.is_empty())
}

fn numbers(list: &Value) -> Option<Vec<f64>> {
    let numbers = list.as_array()?.iter().filter_map(Value::as_f64);
    Some(numbers.collect()).filter(|n: &Vec<f64>| !n.is_empty())
}

fn callback(d: &Directive, json: &Value) -> Callback {
    Callback {
        name: d.name.clone(),
        payload: json.clone(),
    }
}

fn callback_in(json: &Value) -> Option<Callback> {
    serde_json::from_value::<Callback>(json.clone())
        .ok()
        .filter(|c| !c.name.is_empty())
}

fn whole(number: &Value) -> Option<u64> {
    let number = number.as_f64().filter(|n| *n >= 0.0)?;
    Some(number.round() as u64)
}

/// The directive in its own type, if the cloud sent it so.
fn typed<T: Message + Default>(d: &Directive) -> Option<T> {
    if d.payload_raw.is_empty() {
        return None;
    }
    T::decode(d.payload_raw.as_slice()).ok()
}

#[cfg(test)]
pub mod tests {
    use serde_json::json;

    use super::*;
    use crate::proto::directive::{
        ActivationDay, AlarmDate, AlarmMedia, AlarmSound, AlarmTime, Band, Notification,
        ServerAction, SoundLevel, TimerDescription, Timezone,
    };
    use crate::proto::json_struct;

    /// A directive with a payload in JSON, as the cloud sends most.
    pub fn directive(name: &str, payload: Value) -> Directive {
        Directive {
            name: name.into(),
            payload: json_struct(payload),
            ..Directive::default()
        }
    }

    /// One in its own type, as the alarm capability takes it.
    pub fn raw(name: &str, typed: &impl Message) -> Directive {
        Directive {
            name: name.into(),
            payload_raw: typed.encode_to_vec(),
            ..Directive::default()
        }
    }

    pub fn alarm(id: &str, days: &[i32], date: Option<AlarmDate>) -> Directive {
        let days = days.iter().map(|d| Day::Weekday(*d));
        let days = days.chain(date.map(Day::Date));
        let alarm = Alarm {
            alarm_id: id.into(),
            local_time: Some(AlarmTime {
                hours: 7,
                minutes: 30,
            }),
            activation_days: days.map(|d| ActivationDay { day: Some(d) }).collect(),
            title: String::new(),
        };
        raw("alarm_add_directive", &AlarmAdd { alarm: Some(alarm) })
    }

    fn callback(name: &str) -> Callback {
        Callback {
            name: name.into(),
            payload: json!({"a": 1}),
        }
    }

    #[test]
    fn directives_become_commands() {
        let timer = TimerSet {
            timer: Some(TimerDescription {
                timer_id: "ya-1".into(),
                duration: 60,
                remaining: 0,
                title: "чай".into(),
            }),
        };
        let tea = Command::AddTimer {
            seconds: 60,
            title: "чай".into(),
        };
        let gains = FixedBands {
            gains: vec![3.0, 1.5, 0.0, -1.0, 40.0],
        };
        let bands = AdjustableBands {
            bands: vec![Band { gain: 2.0 }; 5],
        };
        let zone = SetTimezone {
            timezone: Some(Timezone {
                name: "Asia/Novosibirsk".into(),
            }),
        };
        let blocked = SetBlocked { blocked: true };
        let cases = [
            (
                directive("sound_set_level", json!({"new_level": 7})),
                Act::Do(Command::Volume(7)),
            ),
            (
                directive("sound_quiter", json!({})),
                Act::Do(Command::VolumeStep(-1)),
            ),
            (
                raw("set_fixed_equalizer_bands_directive", &gains),
                Act::Do(Command::Equalizer([3.0, 1.5, 0.0, -1.0, 12.0])),
            ),
            (
                raw("set_adjustable_equalizer_bands_directive", &bands),
                Act::Do(Command::Equalizer([2.0; 5])),
            ),
            (
                directive(
                    "player_rewind",
                    json!({"type": "Backward", "amount_ms": 5000}),
                ),
                Act::Do(Command::Rewind(Rewind::Back(5000))),
            ),
            (
                raw("audio_set_speed_level_directive", &SetSpeed { speed: 1.5 }),
                Act::Do(Command::Speed(1.5)),
            ),
            (
                raw("timer_set_directive", &timer),
                Act::Add("ya-1".into(), tea.clone()),
            ),
            (
                directive(
                    "set_timer",
                    json!({"duration": 60.0, "timer_id": "ya-1", "title": "чай"}),
                ),
                Act::Add("ya-1".into(), tea),
            ),
            (
                directive("cancel_timer", json!({"timer_id": "ya-1"})),
                Act::Entry(Kind::Timer, "ya-1".into(), Change::Cancel),
            ),
            (
                raw("set_blocked_directive", &blocked),
                Act::Do(Command::ChildLock(true)),
            ),
            (
                raw("set_blocked_directive", &SetBlocked { blocked: false }),
                Act::Do(Command::ChildLock(false)),
            ),
            (
                raw("set_timezone", &zone),
                Act::Do(Command::TimeZone("Asia/Novosibirsk".into())),
            ),
        ];
        for (directive, act) in cases {
            assert_eq!(parse(&directive), Some(act), "{}", directive.name);
        }
        for unknown in ["audio_player_like_directive", "alarms_update", "set_timer"] {
            assert_eq!(parse(&directive(unknown, json!({}))), None, "{unknown}");
        }
    }

    #[test]
    fn quiet_is_forced_by_the_number_of_the_state() {
        for (force, quiet) in [(0, None), (1, Some(false)), (2, Some(true))] {
            let d = raw("set_do_not_disturb_directive", &SetQuiet { force });
            assert_eq!(parse(&d), Some(Act::Quiet(quiet)));
        }
        let told = |ring| Notify {
            notifications: vec![Notification { id: "n".into() }],
            ring,
        };
        for (ring, loud) in [(0, false), (1, true), (2, true)] {
            let act = parse(&raw("notify", &told(ring)));
            assert_eq!(act, Some(Act::Notify { count: 1, loud }));
        }
    }

    #[test]
    fn a_snoozed_alarm_rings_again() {
        let snooze = |duration| {
            let entry = EntryRef {
                id: "ya-1".into(),
                duration,
            };
            parse(&raw("alarm_snooze_directive", &entry))
        };
        assert_eq!(snooze(600), Some(Act::Snooze(600)));
        assert_eq!(snooze(0), Some(Act::Snooze(SNOOZE_S)));
        assert_eq!(
            parse(&directive(
                "alarm_snooze_directive",
                json!({"duration_sec": 420})
            )),
            Some(Act::Snooze(420))
        );
        assert_eq!(
            parse(&directive(
                "reminders_set_directive",
                json!({"id": "rem-1", "text": "Выпить воды", "epoch": "1900000000"})
            )),
            Some(Act::AddReminder {
                id: "rem-1".into(),
                at: 1_900_000_000,
                text: "Выпить воды".into(),
            })
        );
        let cancel = |id: Value| parse(&directive("reminders_cancel_directive", json!({"id": id})));
        let cancelled = |id: &str| Act::Entry(Kind::Reminder, id.into(), Change::Cancel);
        assert_eq!(
            cancel(json!(["a", "b"])),
            Some(Act::All(vec![cancelled("a"), cancelled("b")]))
        );
        assert_eq!(cancel(Value::Null), Some(Act::All(Vec::new())));
        assert_eq!(
            parse(&directive("stop_conversation_directive", json!({}))),
            Some(Act::NoFollowUp)
        );
    }

    #[test]
    fn an_alarm_is_on_days_or_on_a_date() {
        let date = AlarmDate {
            year: 2026,
            month: 12,
            day: 31,
        };
        let when = |act| match act {
            Some(Act::Add(
                _,
                Command::AddAlarm {
                    time, date, days, ..
                },
            )) => (time, date, days),
            other => panic!("{other:?}"),
        };
        assert_eq!(
            when(parse(&alarm("a", &[1, 5], None))),
            ("07:30".into(), None, vec![1, 5])
        );
        assert_eq!(
            when(parse(&alarm("a", &[], Some(date)))),
            ("07:30".into(), Some("2026-12-31".into()), vec![])
        );
    }

    #[test]
    fn the_melody_and_the_level_of_alarms_are_read() {
        let update = AlarmSoundUpdate {
            settings: Some(AlarmSound {
                level: Some(SoundLevel { max: 9 }),
                media: Some(AlarmMedia {
                    server_action: Some(ServerAction {
                        name: "melody".into(),
                        payload: json_struct(json!({"a": 1})),
                    }),
                }),
            }),
        };
        assert_eq!(
            parse(&raw("alarm_sound_settings_update_directive", &update)),
            Some(Act::AlarmSound {
                level: Some(9),
                melody: Melody::Chosen(callback("melody")),
            })
        );
    }

    #[test]
    fn a_stream_keeps_its_format_speed_loudness_and_callbacks() {
        let Some(Act::Play(stream, on)) = parse(&directive(
            "audio_play",
            json!({
                "stream": {
                    "id": "s", "url": "https://x/a", "format": "HLS", "playback_speed": 1.5,
                    "offset_ms": 4500, "duration_ms": 9000,
                    "normalization": {"integrated_loudness": -8.0, "true_peak": -1.0},
                },
                "metadata": {"title": "Песня", "subtitle": "Певец"},
                "callbacks": {"on_started": {"name": "started", "payload": {"a": 1}}},
            }),
        )) else {
            panic!("no stream")
        };
        let source = Source::Url {
            url: "https://x/a".into(),
            hls: true,
        };
        let expected = Stream {
            subtitle: "Певец".into(),
            offset_ms: 4500,
            duration_ms: Some(9000),
            speed: 1.5,
            gain_db: -6.0,
            ..Stream::new("s", source, "Песня")
        };
        assert_eq!(*stream, expected);
        assert_eq!(on.started, Some(callback("started")));
        assert_eq!(on.finished, None);
        let quiet = json!({"integrated_loudness": -20.0, "true_peak": -1.5});
        assert!((gain_db(&quiet) - 0.5).abs() < 1e-9, "short of clipping");
        let hot = json!({"integrated_loudness": -20.0, "true_peak": -0.2});
        assert_eq!(gain_db(&hot), 0.0);
        let dynamic = json!({"integrated_loudness": -24.0, "true_peak": -12.0});
        assert!((gain_db(&dynamic) - 10.0).abs() < 1e-9);
    }

    #[test]
    fn settings_of_the_app_become_commands() {
        let config = json!({
            "equalizer": {"enabled": true, "bands": [{"gain": 3}, {"gain": -20}]},
            "smart_volume": {"enabled": false},
            "alice_pro_subscription": true,
            "timezone": {"timezone_name": "Asia/Novosibirsk", "offset_sec": 25200},
        });
        assert_eq!(
            settings(&config),
            [
                Command::Equalizer([3.0, -12.0, 0.0, 0.0, 0.0]),
                Command::SmartVolume(false),
                Command::AlicePro(true),
                Command::TimeZone("Asia/Novosibirsk".into()),
            ]
        );
        for switch in ["enabled", "active"] {
            let off = json!({"equalizer": {switch: false, "bands": [{"gain": 3}]}});
            assert_eq!(settings(&off), [Command::Equalizer([0.0; 5])]);
        }
        assert!(settings(&json!({"timezone": "Mars/Base", "name": "Лайт"})).is_empty());
    }
}
