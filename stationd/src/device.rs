//! Directives that make the speaker act on its own, sent in a server `Push`.
//!
//! Timers run on the speaker's own alarm capability, which rings its timer
//! sound. Speech cannot be pushed directly: aliced drops a `TtsSpeak` that
//! answers no request. A pushed server action makes aliced send a text request
//! back, and that request is answered with the speech.

use prost::Message;
use prost_types::{Struct, Value, value::Kind};

use crate::proto::{
    ActivationDay, Alarm, AlarmAddDirective, AlarmDate, AlarmTime, AliceRequestBody, DeviceState,
    Directive, TimerDescription, TimerIdDirective, TimerSetDirective, Timezone,
    activation_day::Day,
};

/// The server action whose request is answered by speaking its `text`.
pub const SAY_ACTION: &str = "stationd_say";
const SAY_FIELD: &str = "text";

/// Rings a timer or an alarm in stationd itself (`voice.mode = "own"`); it
/// never goes to aliced.
pub const RING_ACTION: &str = "stationd_ring";
const ALARM_FIELD: &str = "alarm";

/// Stops what stationd is ringing or saying, as the speaker's action
/// button does.
pub const STOP_ACTION: &str = "stationd_stop";

/// Says that stationd's own player (`platform.own`) came to the end of
/// the stream `id`, or lost it.
pub const PLAYED_ACTION: &str = "stationd_played";

pub fn say_directive(text: &str) -> Directive {
    server_action(
        SAY_ACTION,
        [(SAY_FIELD, Kind::StringValue(text.to_owned()))],
    )
}

pub fn ring_directive(alarm: bool, title: &str) -> Directive {
    server_action(
        RING_ACTION,
        [
            (ALARM_FIELD, Kind::BoolValue(alarm)),
            ("title", Kind::StringValue(title.to_owned())),
        ],
    )
}

pub fn stop_directive() -> Directive {
    server_action(STOP_ACTION, [])
}

pub fn played_directive(id: &str) -> Directive {
    server_action(PLAYED_ACTION, [("id", Kind::StringValue(id.to_owned()))])
}

/// Whether a [`ring_directive`] rings an alarm, not a timer; `None` for
/// any other directive.
pub fn rings_alarm(d: &Directive) -> Option<bool> {
    if d.name != RING_ACTION {
        return None;
    }
    match d.payload.as_ref()?.fields.get(ALARM_FIELD)?.kind.as_ref()? {
        Kind::BoolValue(alarm) => Some(*alarm),
        _ => None,
    }
}

/// The stream a [`played_directive`] ended; `None` for any other directive.
pub fn played_id(d: &Directive) -> Option<&str> {
    if d.name != PLAYED_ACTION {
        return None;
    }
    match d.payload.as_ref()?.fields.get("id")?.kind.as_ref()? {
        Kind::StringValue(id) => Some(id),
        _ => None,
    }
}

/// A directive stationd carries out itself, if its voice is its own.
pub fn is_stationd_action(d: &Directive) -> bool {
    [SAY_ACTION, RING_ACTION, STOP_ACTION, PLAYED_ACTION].contains(&d.name.as_str())
}

fn server_action<const N: usize>(name: &str, fields: [(&str, Kind); N]) -> Directive {
    Directive {
        directive_type: "server_action".into(),
        name: name.into(),
        analytics_type: name.into(),
        is_led_silent: false,
        payload: Some(Struct {
            fields: fields
                .into_iter()
                .map(|(k, v)| (k.to_owned(), Value { kind: Some(v) }))
                .collect(),
        }),
        payload_raw: Vec::new(),
    }
}

/// The text of a [`say_directive`] payload as aliced sends it back.
pub fn said_text(payload: Option<&Struct>) -> Option<&str> {
    match payload?.fields.get(SAY_FIELD)?.kind.as_ref()? {
        Kind::StringValue(text) => Some(text),
        _ => None,
    }
}

/// A timer of `seconds` started at unix time `now`.
pub fn timer_set_directive(id: &str, now: u64, seconds: u32, title: &str) -> Directive {
    const NAME: &str = "timer_set_directive";
    let timer = TimerDescription {
        timer_id: id.to_owned(),
        start_timestamp: now,
        duration: seconds,
        remaining: seconds,
        title: title.to_owned(),
    };
    let raw = TimerSetDirective {
        name: NAME.into(),
        timer: Some(timer),
    };
    client_action(NAME, raw.encode_to_vec())
}

pub fn timer_cancel_directive(id: &str) -> Directive {
    id_directive("timer_cancel_directive", id)
}

pub fn timer_pause_directive(id: &str) -> Directive {
    id_directive("timer_pause_directive", id)
}

pub fn timer_resume_directive(id: &str) -> Directive {
    id_directive("timer_resume_directive", id)
}

pub fn alarm_cancel_directive(id: &str) -> Directive {
    id_directive("alarm_cancel_directive", id)
}

/// When an alarm rings: on these weekdays (1 = Monday), or once on a date.
#[derive(Debug, Clone, PartialEq)]
pub enum AlarmDays {
    Weekdays(Vec<u8>),
    Once(jiff::civil::Date),
}

/// An alarm at the local `time` in `tz`. The speaker rings it itself and
/// raises the volume step by step while it rings.
pub fn alarm_add_directive(
    id: &str,
    time: jiff::civil::Time,
    days: &AlarmDays,
    tz: &jiff::tz::TimeZone,
    title: &str,
) -> Directive {
    const NAME: &str = "alarm_add_directive";
    let activation_days = match days {
        AlarmDays::Weekdays(days) => days
            .iter()
            .map(|d| ActivationDay {
                day: Some(Day::Weekday(i32::from(*d))),
            })
            .collect(),
        AlarmDays::Once(date) => vec![ActivationDay {
            day: Some(Day::Date(AlarmDate {
                year: u32::try_from(date.year()).unwrap_or_default(),
                month: u32::try_from(date.month()).unwrap_or_default(),
                day: u32::try_from(date.day()).unwrap_or_default(),
            })),
        }],
    };
    let offset = tz.to_offset(jiff::Timestamp::now()).seconds();
    let alarm = Alarm {
        alarm_id: id.to_owned(),
        local_time: Some(AlarmTime {
            hours: u32::try_from(time.hour()).unwrap_or_default(),
            minutes: u32::try_from(time.minute()).unwrap_or_default(),
            seconds: 0,
        }),
        activation_days,
        timezone: Some(Timezone {
            timezone_name: tz.iana_name().unwrap_or("UTC").to_owned(),
            offset_seconds: i64::from(offset),
        }),
        title: title.to_owned(),
    };
    let raw = AlarmAddDirective {
        name: NAME.into(),
        alarm: Some(alarm),
    };
    client_action(NAME, raw.encode_to_vec())
}

fn id_directive(name: &str, id: &str) -> Directive {
    let raw = TimerIdDirective {
        name: name.into(),
        timer_id: id.to_owned(),
    };
    client_action(name, raw.encode_to_vec())
}

/// The speaker's audio player as a request reported it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Player {
    pub state: &'static str,
    pub stream_id: String,
    pub offset_ms: i64,
}

const PLAYER_STATES: [&str; 7] = [
    "unknown",
    "idle",
    "playing",
    "paused",
    "buffering",
    "stopped",
    "finished",
];

/// The audio player in a request's device state, if aliced sent one.
pub fn player_of(body: &AliceRequestBody) -> Option<Player> {
    let state = match (&body.device_state, &body.device_state_raw) {
        (Some(state), _) => state.clone(),
        (None, Some(raw)) => DeviceState::decode(raw.as_slice()).ok()?,
        (None, None) => return None,
    };
    let p = state.audio_player?;
    let state = usize::try_from(p.player_state.unwrap_or_default())
        .ok()
        .and_then(|i| PLAYER_STATES.get(i))
        .unwrap_or(&PLAYER_STATES[0]);
    Some(Player {
        state,
        stream_id: p
            .currently_playing
            .and_then(|c| c.stream_id)
            .unwrap_or_default(),
        offset_ms: i64::from(p.offset_ms.unwrap_or_default().max(0)),
    })
}

/// Plays `url` on the speaker's own player from `offset_ms`. Unlike the alarm
/// capability, the audio player reads the JSON payload.
pub fn audio_play_directive(id: &str, url: &str, title: &str, offset_ms: u64) -> Directive {
    let format = if url.contains(".m3u8") { "HLS" } else { "MP3" };
    let payload = serde_json::json!({
        "stream": {"id": id, "url": url, "offset_ms": offset_ms, "format": format},
        "metadata": {"title": title},
        "background_mode": "Ducking",
        "provider_name": "stationd",
        "screen_type": "Music",
        "callbacks": {},
    });
    json_directive("audio_play", payload)
}

/// A field of an [`audio_play_directive`]'s `stream`.
pub fn stream_field<'a>(d: &'a Directive, key: &str) -> Option<&'a Kind> {
    match d.payload.as_ref()?.fields.get("stream")?.kind.as_ref()? {
        Kind::StructValue(s) => s.fields.get(key)?.kind.as_ref(),
        _ => None,
    }
}

pub fn audio_stop_directive() -> Directive {
    json_directive("audio_stop", serde_json::json!({}))
}

/// Pauses the player as the speaker's own «пауза» does: a lone
/// `player_pause` is ignored without the `clear_queue` after it.
pub fn player_pause_directives() -> Vec<Directive> {
    vec![
        json_directive("player_pause", serde_json::json!({})),
        json_directive("clear_queue", serde_json::json!({})),
    ]
}

pub fn player_continue_directive() -> Directive {
    json_directive("player_continue", serde_json::json!({}))
}

/// Sets the volume to `level` on the Yandex scale 0–10.
pub fn sound_set_level_directive(level: u8) -> Directive {
    json_directive("sound_set_level", serde_json::json!({"new_level": level}))
}

pub fn sound_mute_directive(mute: bool) -> Directive {
    let name = if mute { "sound_mute" } else { "sound_unmute" };
    json_directive(name, serde_json::json!({}))
}

fn json_directive(name: &str, payload: serde_json::Value) -> Directive {
    let payload = match json_value(payload).kind {
        Some(Kind::StructValue(s)) => Some(s),
        _ => None,
    };
    Directive {
        directive_type: "client_action".into(),
        name: name.into(),
        analytics_type: name.into(),
        is_led_silent: false,
        payload,
        payload_raw: Vec::new(),
    }
}

pub(crate) fn json_struct(object: serde_json::Map<String, serde_json::Value>) -> Struct {
    Struct {
        fields: object
            .into_iter()
            .map(|(k, v)| (k, json_value(v)))
            .collect(),
    }
}

fn json_value(value: serde_json::Value) -> Value {
    use serde_json::Value as J;
    let kind = match value {
        J::Null => Kind::NullValue(0),
        J::Bool(b) => Kind::BoolValue(b),
        J::Number(n) => Kind::NumberValue(n.as_f64().unwrap_or_default()),
        J::String(s) => Kind::StringValue(s),
        J::Array(items) => Kind::ListValue(prost_types::ListValue {
            values: items.into_iter().map(json_value).collect(),
        }),
        J::Object(object) => Kind::StructValue(json_struct(object)),
    };
    Value { kind: Some(kind) }
}

/// The inverse of [`json_struct`]. Whole numbers come out as integers:
/// maind reads `new_level` and the like as ints.
pub(crate) fn struct_json(s: &Struct) -> serde_json::Value {
    s.fields
        .iter()
        .map(|(k, v)| (k.clone(), value_json(v)))
        .collect::<serde_json::Map<_, _>>()
        .into()
}

fn value_json(value: &Value) -> serde_json::Value {
    use serde_json::Value as J;
    match &value.kind {
        None | Some(Kind::NullValue(_)) => J::Null,
        Some(Kind::BoolValue(b)) => J::Bool(*b),
        Some(Kind::NumberValue(n)) if n.fract() == 0.0 && n.abs() < 9e15 => J::from(*n as i64),
        Some(Kind::NumberValue(n)) => J::from(*n),
        Some(Kind::StringValue(s)) => J::String(s.clone()),
        Some(Kind::ListValue(l)) => J::Array(l.values.iter().map(value_json).collect()),
        Some(Kind::StructValue(s)) => struct_json(s),
    }
}

/// The alarm capability rejects a JSON payload; it decodes `payload_raw` only.
fn client_action(name: &str, payload_raw: Vec<u8>) -> Directive {
    Directive {
        directive_type: "client_action".into(),
        name: name.into(),
        analytics_type: name.into(),
        is_led_silent: false,
        payload: None,
        payload_raw,
    }
}

/// Where maind keeps the volume it last set.
pub const QUASAR_DATA: &str = "/data/quasar/data";

/// The level 0–10 and whether muted, as maind last set them. maind keeps
/// its own scale 0–20, two steps per Yandex level.
pub fn volume_now(data: &std::path::Path) -> anyhow::Result<(u8, bool)> {
    use anyhow::Context;
    let read = |file: &str| {
        let path = data.join(file);
        std::fs::read_to_string(&path)
            .with_context(|| format!("read {}", path.display()))
            .and_then(|s| {
                s.trim()
                    .parse::<u32>()
                    .with_context(|| format!("parse {}", path.display()))
            })
    };
    let platform = read("last_vendor_volume")?;
    let muted = read("is_speaker_muted").unwrap_or(0) != 0;
    Ok((u8::try_from(platform.div_ceil(2)).unwrap_or(u8::MAX), muted))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn said_text_reads_back_the_say_payload() {
        let d = say_directive("Купить хлеб");
        assert_eq!(said_text(d.payload.as_ref()), Some("Купить хлеб"));
        assert_eq!(said_text(None), None);
        assert_eq!(said_text(Some(&Struct::default())), None);
    }

    #[test]
    fn a_ring_says_whether_it_is_an_alarm() {
        assert_eq!(rings_alarm(&ring_directive(true, "работа")), Some(true));
        assert_eq!(rings_alarm(&ring_directive(false, "")), Some(false));
        assert_eq!(rings_alarm(&say_directive("Пора")), None);
        let ring = ring_directive(false, "чай");
        assert_eq!(said_text(ring.payload.as_ref()), None, "never spoken");
        assert!(is_stationd_action(&ring_directive(false, "")));
        assert!(is_stationd_action(&say_directive("Пора")));
        assert!(is_stationd_action(&stop_directive()));
        assert!(!is_stationd_action(&audio_stop_directive()));
    }

    #[test]
    fn timer_set_carries_the_typed_directive() {
        let d = timer_set_directive("t1", 1_700_000_000, 90, "чай");
        assert_eq!(d.name, "timer_set_directive");
        assert!(d.payload.is_none());
        let raw = TimerSetDirective::decode(d.payload_raw.as_slice()).unwrap();
        assert_eq!(raw.name, "timer_set_directive");
        let timer = raw.timer.unwrap();
        assert_eq!(timer.timer_id, "t1");
        assert_eq!(timer.start_timestamp, 1_700_000_000);
        assert_eq!((timer.duration, timer.remaining), (90, 90));
        assert_eq!(timer.title, "чай");
    }

    fn field<'a>(s: &'a Struct, path: &[&str]) -> Option<&'a Kind> {
        let (last, parents) = path.split_last()?;
        let mut s = s;
        for p in parents {
            match s.fields.get(*p)?.kind.as_ref()? {
                Kind::StructValue(inner) => s = inner,
                _ => return None,
            }
        }
        s.fields.get(*last)?.kind.as_ref()
    }

    fn text(s: &Struct, path: &[&str]) -> String {
        match field(s, path) {
            Some(Kind::StringValue(t)) => t.clone(),
            other => panic!("{path:?}: {other:?}"),
        }
    }

    #[test]
    fn audio_play_carries_the_stream_as_json() {
        let d = audio_play_directive("r1", "https://x/live/playlist.m3u8", "Рекорд", 0);
        assert_eq!(
            (d.directive_type.as_str(), d.name.as_str()),
            ("client_action", "audio_play")
        );
        assert!(d.payload_raw.is_empty());
        let p = d.payload.unwrap();
        assert_eq!(text(&p, &["stream", "id"]), "r1");
        assert_eq!(text(&p, &["stream", "url"]), "https://x/live/playlist.m3u8");
        assert_eq!(text(&p, &["stream", "format"]), "HLS");
        assert_eq!(text(&p, &["metadata", "title"]), "Рекорд");
        let mp3 = audio_play_directive("r2", "http://x/live.mp3", "", 4500)
            .payload
            .unwrap();
        assert_eq!(text(&mp3, &["stream", "format"]), "MP3");
        assert_eq!(
            field(&mp3, &["stream", "offset_ms"]),
            Some(&Kind::NumberValue(4500.0))
        );
    }

    #[test]
    fn the_player_is_read_from_either_form_of_the_device_state() {
        use crate::proto::{AudioPlayer, CurrentlyPlaying};
        let state = DeviceState {
            audio_player: Some(AudioPlayer {
                player_state: Some(3),
                offset_ms: Some(61_000),
                currently_playing: Some(CurrentlyPlaying {
                    stream_id: Some("stationd-music-1".into()),
                }),
            }),
        };
        let paused = Some(Player {
            state: "paused",
            stream_id: "stationd-music-1".into(),
            offset_ms: 61_000,
        });
        let body = AliceRequestBody {
            device_state: Some(state.clone()),
            ..AliceRequestBody::default()
        };
        assert_eq!(player_of(&body), paused);
        let raw = AliceRequestBody {
            device_state_raw: Some(state.encode_to_vec()),
            ..AliceRequestBody::default()
        };
        assert_eq!(player_of(&raw), paused);
        assert_eq!(player_of(&AliceRequestBody::default()), None);
        let garbled = AliceRequestBody {
            device_state_raw: Some(vec![0xff, 0xff]),
            ..AliceRequestBody::default()
        };
        assert_eq!(player_of(&garbled), None);
        let odd = AliceRequestBody {
            device_state: Some(DeviceState {
                audio_player: Some(AudioPlayer {
                    player_state: Some(42),
                    ..AudioPlayer::default()
                }),
            }),
            ..AliceRequestBody::default()
        };
        assert_eq!(player_of(&odd).map(|p| p.state), Some("unknown"));
    }

    #[test]
    fn audio_stop_is_a_plain_client_action() {
        let d = audio_stop_directive();
        assert_eq!(
            (d.directive_type.as_str(), d.name.as_str()),
            ("client_action", "audio_stop")
        );
    }

    #[test]
    fn json_struct_keeps_nested_values() {
        let serde_json::Value::Object(o) =
            serde_json::json!({"a": {"b": [1, true, null]}, "c": "d"})
        else {
            unreachable!()
        };
        let s = json_struct(o);
        assert_eq!(text(&s, &["c"]), "d");
        let Some(Kind::ListValue(list)) = field(&s, &["a", "b"]) else {
            panic!()
        };
        assert_eq!(list.values[0].kind, Some(Kind::NumberValue(1.0)));
        assert_eq!(list.values[2].kind, Some(Kind::NullValue(0)));
    }

    #[test]
    fn struct_json_inverts_json_struct() {
        let json = serde_json::json!({"a": {"b": [1, true, null, 0.5]}, "c": "d", "n": -3});
        let serde_json::Value::Object(o) = json.clone() else {
            unreachable!()
        };
        assert_eq!(struct_json(&json_struct(o)), json);
    }

    #[test]
    fn volume_directives_carry_the_level_as_json() {
        let d = sound_set_level_directive(7);
        assert_eq!(
            (d.directive_type.as_str(), d.name.as_str()),
            ("client_action", "sound_set_level")
        );
        let p = d.payload.unwrap();
        assert_eq!(field(&p, &["new_level"]), Some(&Kind::NumberValue(7.0)));
        assert_eq!(sound_mute_directive(true).name, "sound_mute");
        assert_eq!(sound_mute_directive(false).name, "sound_unmute");
    }

    #[test]
    fn alarm_add_carries_time_days_and_zone() {
        let tz = jiff::tz::TimeZone::get("Asia/Bangkok").unwrap();
        let time = jiff::civil::time(6, 30, 0, 0);
        let d = alarm_add_directive("a1", time, &AlarmDays::Weekdays(vec![1, 5]), &tz, "работа");
        assert_eq!(d.name, "alarm_add_directive");
        let raw = AlarmAddDirective::decode(d.payload_raw.as_slice()).unwrap();
        let alarm = raw.alarm.unwrap();
        assert_eq!(alarm.alarm_id, "a1");
        let t = alarm.local_time.unwrap();
        assert_eq!((t.hours, t.minutes), (6, 30));
        let days: Vec<_> = alarm.activation_days.into_iter().map(|d| d.day).collect();
        assert_eq!(days, [Some(Day::Weekday(1)), Some(Day::Weekday(5))]);
        let zone = alarm.timezone.unwrap();
        assert_eq!(
            (zone.timezone_name.as_str(), zone.offset_seconds),
            ("Asia/Bangkok", 7 * 3600)
        );
        let once = alarm_add_directive(
            "a2",
            time,
            &AlarmDays::Once(jiff::civil::date(2026, 12, 4)),
            &tz,
            "",
        );
        let raw = AlarmAddDirective::decode(once.payload_raw.as_slice()).unwrap();
        let day = raw.alarm.unwrap().activation_days[0].day.clone();
        assert_eq!(
            day,
            Some(Day::Date(AlarmDate {
                year: 2026,
                month: 12,
                day: 4
            }))
        );
    }

    #[test]
    fn timer_pause_resume_and_alarm_cancel_name_their_target() {
        for (d, name) in [
            (timer_pause_directive("t1"), "timer_pause_directive"),
            (timer_resume_directive("t1"), "timer_resume_directive"),
            (alarm_cancel_directive("t1"), "alarm_cancel_directive"),
        ] {
            let raw = TimerIdDirective::decode(d.payload_raw.as_slice()).unwrap();
            assert_eq!(
                (d.name.as_str(), raw.name.as_str(), raw.timer_id.as_str()),
                (name, name, "t1")
            );
        }
    }

    #[test]
    fn timer_cancel_names_the_timer() {
        let d = timer_cancel_directive("t1");
        let raw = TimerIdDirective::decode(d.payload_raw.as_slice()).unwrap();
        assert_eq!(
            (raw.name.as_str(), raw.timer_id.as_str()),
            ("timer_cancel_directive", "t1")
        );
    }
}
