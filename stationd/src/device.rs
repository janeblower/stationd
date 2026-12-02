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
