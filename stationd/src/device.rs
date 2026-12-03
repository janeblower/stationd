//! Directives that make the speaker act on its own, sent in a server `Push`.
//!
//! Timers run on the speaker's own alarm capability, which rings its timer
//! sound. Speech cannot be pushed directly: aliced drops a `TtsSpeak` that
//! answers no request. A pushed server action makes aliced send a text request
//! back, and that request is answered with the speech.

use prost::Message;
use prost_types::{Struct, Value, value::Kind};

use crate::proto::{Directive, TimerDescription, TimerIdDirective, TimerSetDirective};

/// The server action whose request is answered by speaking its `text`.
pub const SAY_ACTION: &str = "stationd_say";
const SAY_FIELD: &str = "text";

pub fn say_directive(text: &str) -> Directive {
    let text = Value {
        kind: Some(Kind::StringValue(text.to_owned())),
    };
    Directive {
        directive_type: "server_action".into(),
        name: SAY_ACTION.into(),
        analytics_type: SAY_ACTION.into(),
        is_led_silent: false,
        payload: Some(Struct {
            fields: [(SAY_FIELD.to_owned(), text)].into(),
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
    const NAME: &str = "timer_cancel_directive";
    let raw = TimerIdDirective {
        name: NAME.into(),
        timer_id: id.to_owned(),
    };
    client_action(NAME, raw.encode_to_vec())
}

/// Plays `url` on the speaker's own player. Unlike the alarm capability, the
/// audio player reads the JSON payload.
pub fn audio_play_directive(id: &str, url: &str, title: &str) -> Directive {
    let format = if url.contains(".m3u8") { "HLS" } else { "MP3" };
    let payload = serde_json::json!({
        "stream": {"id": id, "url": url, "offset_ms": 0, "format": format},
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

fn json_struct(object: serde_json::Map<String, serde_json::Value>) -> Struct {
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
        let d = audio_play_directive("r1", "https://x/live/playlist.m3u8", "Рекорд");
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
        let mp3 = audio_play_directive("r2", "http://x/live.mp3", "")
            .payload
            .unwrap();
        assert_eq!(text(&mp3, &["stream", "format"]), "MP3");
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
    fn timer_cancel_names_the_timer() {
        let d = timer_cancel_directive("t1");
        let raw = TimerIdDirective::decode(d.payload_raw.as_slice()).unwrap();
        assert_eq!(
            (raw.name.as_str(), raw.timer_id.as_str()),
            ("timer_cancel_directive", "t1")
        );
    }
}
