//! Directives as the cloud sends them.

use prost::Message;
use prost_types::value::Kind;

use crate::proto::activation_day::Day;
use crate::proto::{
    ActivationDay, Alarm, AlarmAddDirective, AlarmTime, Directive, TimerDescription,
    TimerIdDirective, TimerSetDirective, Timezone, json_value,
};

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

/// An alarm at the local `time` in `tz` on these weekdays (1 = Monday).
pub fn alarm_add_directive(
    id: &str,
    time: jiff::civil::Time,
    days: &[u8],
    tz: &jiff::tz::TimeZone,
    title: &str,
) -> Directive {
    const NAME: &str = "alarm_add_directive";
    let activation_days = days
        .iter()
        .map(|d| ActivationDay {
            day: Some(Day::Weekday(i32::from(*d))),
        })
        .collect();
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

pub fn audio_stop_directive() -> Directive {
    json_directive("audio_stop", serde_json::json!({}))
}

pub fn player_pause_directive() -> Directive {
    json_directive("player_pause", serde_json::json!({}))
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
