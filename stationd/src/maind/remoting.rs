//! The few `quasar.proto.Remoting` fields stationd reads and sends on :9875.
//!
//! The same connection carries AliceCapability messages with the user's
//! OAuth token, so only the object id and the spotter's method and phrase
//! are decoded; prost skips every other field.

use prost::Message;

use super::frame::{self, Envelope};

/// `QuasarMessage.Type` of a Remoting payload.
pub const TYPE_REMOTING: i32 = 210;
/// `SpotterCapabilityListenerMethod.Method.ON_PHRASE_SPOTTED`.
const ON_PHRASE_SPOTTED: i32 = 2;
/// `AliceCapabilityMethod.Method.BLOCK` and `UNBLOCK`.
const BLOCK: i32 = 7;
const UNBLOCK: i32 = 8;
/// `DirectiveSequencerMethod.Method.ADD_DIRECTIVES`.
const ADD_DIRECTIVES: i32 = 0;
/// The blocker's name; maind keeps one block per source.
const SOURCE: &str = "stationd";

#[derive(Clone, PartialEq, Message)]
struct Remoting {
    #[prost(string, tag = "7")]
    remote_object_id: String,
    #[prost(message, optional, tag = "15")]
    spotter_capability_listener_method: Option<SpotterListener>,
}

#[derive(Clone, PartialEq, Message)]
struct SpotterListener {
    #[prost(int32, tag = "1")]
    method: i32,
    #[prost(string, tag = "3")]
    spotted_phrase: String,
}

/// Only what stationd sends: kept apart from [`Remoting`] so that reading
/// never decodes AliceCapability fields.
#[derive(Clone, PartialEq, Message)]
struct AliceCommand {
    #[prost(string, tag = "7")]
    remote_object_id: String,
    #[prost(message, optional, tag = "8")]
    alice_capability_method: Option<AliceMethod>,
}

#[derive(Clone, PartialEq, Message)]
struct AliceMethod {
    #[prost(int32, tag = "1")]
    method: i32,
    #[prost(string, tag = "4")]
    source_id: String,
}

/// Keeps aliced from starting voice requests; it holds after the
/// connection closes, until [`unblock`] or a restart of maind.
pub fn block() -> Vec<u8> {
    alice_method(BLOCK)
}

pub fn unblock() -> Vec<u8> {
    alice_method(UNBLOCK)
}

fn alice_method(method: i32) -> Vec<u8> {
    let cmd = AliceCommand {
        remote_object_id: "AliceCapability".into(),
        alice_capability_method: Some(AliceMethod {
            method,
            source_id: SOURCE.into(),
        }),
    };
    frame::encode(TYPE_REMOTING, &cmd.encode_to_vec())
}

#[derive(Clone, PartialEq, Message)]
struct SequencerCommand {
    #[prost(string, tag = "7")]
    remote_object_id: String,
    #[prost(message, optional, tag = "23")]
    directive_sequencer_method: Option<SequencerMethod>,
    /// maind drops a DirectiveSequencer call that has no process id.
    #[prost(string, tag = "25")]
    process_id: String,
}

#[derive(Clone, PartialEq, Message)]
struct SequencerMethod {
    /// ADD_DIRECTIVES is 0, so it is sent explicitly: maind checks it is set.
    #[prost(int32, optional, tag = "1")]
    method: Option<i32>,
    #[prost(message, repeated, tag = "3")]
    directives: Vec<QuasarDirective>,
}

/// `quasar.proto.Directive`.
#[derive(Clone, PartialEq, Message)]
struct QuasarDirective {
    #[prost(string, tag = "1")]
    name: String,
    #[prost(string, tag = "3")]
    directive_type: String,
    #[prost(string, tag = "4")]
    request_id: String,
    #[prost(string, optional, tag = "6")]
    json_payload: Option<String>,
    /// Defaults to true in maind's proto2 schema.
    #[prost(bool, optional, tag = "11")]
    is_led_silent: Option<bool>,
    #[prost(bytes = "vec", optional, tag = "25")]
    raw_payload: Option<Vec<u8>>,
}

/// Has maind's DirectiveSequencer carry out `directives` as aliced would
/// a Uniproxy push of them.
pub fn add_directives(directives: &[crate::proto::Directive]) -> Vec<u8> {
    let directives = directives
        .iter()
        .map(|d| {
            let raw = !d.payload_raw.is_empty();
            QuasarDirective {
                name: d.name.clone(),
                directive_type: d.directive_type.clone(),
                request_id: uuid::Uuid::new_v4().to_string(),
                json_payload: (!raw).then(|| {
                    d.payload.as_ref().map_or_else(
                        || "{}".into(),
                        |p| crate::device::struct_json(p).to_string(),
                    )
                }),
                is_led_silent: Some(d.is_led_silent),
                raw_payload: raw.then(|| d.payload_raw.clone()),
            }
        })
        .collect();
    let cmd = SequencerCommand {
        remote_object_id: "DirectiveSequencer".into(),
        directive_sequencer_method: Some(SequencerMethod {
            method: Some(ADD_DIRECTIVES),
            directives,
        }),
        process_id: SOURCE.into(),
    };
    frame::encode(TYPE_REMOTING, &cmd.encode_to_vec())
}

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// The activation phrase, such as «алиса».
    Spotted(String),
    /// Anything else: the Remoting object id, or the envelope type.
    Other(String),
}

pub fn parse(env: &Envelope) -> Event {
    if env.kind != TYPE_REMOTING {
        return Event::Other(format!("type {}", env.kind));
    }
    let Ok(msg) = Remoting::decode(env.payload.as_slice()) else {
        return Event::Other("bad Remoting".into());
    };
    match msg.spotter_capability_listener_method {
        Some(s) if s.method == ON_PHRASE_SPOTTED => Event::Spotted(s.spotted_phrase),
        _ => Event::Other(msg.remote_object_id),
    }
}

/// The spotter's «алиса», captured under BLOCK (silence-aliced test 2),
/// byte for byte.
#[cfg(test)]
pub(crate) fn spotted_alisa() -> Vec<u8> {
    [
        &hex::decode("34000000e20f2d3a1b").unwrap()[..],
        b"ActivationSpotterCapability",
        &hex::decode("7a0e08021a0a").unwrap(),
        "алиса".as_bytes(),
        &hex::decode("e80fd201").unwrap(),
    ]
    .concat()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn envelope(frame: &[u8]) -> Envelope {
        assert_eq!(
            u32::from_le_bytes(frame[..4].try_into().unwrap()) as usize,
            frame.len() - 4
        );
        Envelope::decode(&frame[4..]).unwrap()
    }

    fn field(tag: u8, bytes: &[u8]) -> Vec<u8> {
        [&[tag, bytes.len() as u8][..], bytes].concat()
    }

    #[test]
    fn reads_the_spotted_phrase() {
        let frame = spotted_alisa();
        assert_eq!(parse(&envelope(&frame)), Event::Spotted("алиса".into()));
    }

    #[test]
    fn keeps_the_token_out_of_the_event() {
        // Remoting{7: "AliceCapability", 18 alice_capability_listener_method: {1: 0, 5: token}}
        let listener = [&[0x08, 0x00][..], &field(0x2a, b"fake-oauth-token")].concat();
        let payload = [
            field(0x3a, b"AliceCapability"),
            [&[0x92, 0x01, listener.len() as u8][..], &listener].concat(),
        ]
        .concat();
        let frame = super::super::frame::encode(TYPE_REMOTING, &payload);
        let env = envelope(&frame);
        let event = parse(&env);
        assert_eq!(event, Event::Other("AliceCapability".into()));
        let line = format!("{event:?} {env:?}");
        assert!(!line.contains("fake-oauth-token"), "{line}");
    }

    #[test]
    fn block_and_unblock_match_the_tested_frames() {
        // silence-aliced, as sent on the speaker.
        let frame = |m: &str| {
            hex::decode(format!(
                "26000000e20f1f3a0f416c6963654361706162696c697479420c08{m}220873746174696f6e64e80fd201"
            ))
            .unwrap()
        };
        assert_eq!(block(), frame("07"));
        assert_eq!(unblock(), frame("08"));
    }

    #[test]
    fn adds_directives_with_json_or_raw_payload() {
        use crate::device::{sound_set_level_directive, timer_cancel_directive};
        let frame = add_directives(&[sound_set_level_directive(3), timer_cancel_directive("t1")]);
        let cmd = SequencerCommand::decode(envelope(&frame).payload.as_slice()).unwrap();
        assert_eq!(cmd.remote_object_id, "DirectiveSequencer");
        assert_eq!(cmd.process_id, "stationd");
        let method = cmd.directive_sequencer_method.unwrap();
        assert_eq!(method.method, Some(ADD_DIRECTIVES));
        let [level, cancel] = &method.directives[..] else {
            panic!("{:?}", method.directives)
        };
        assert_eq!(level.name, "sound_set_level");
        assert_eq!(level.json_payload.as_deref(), Some(r#"{"new_level":3}"#));
        assert_eq!(level.raw_payload, None);
        assert_eq!(
            level.is_led_silent,
            Some(sound_set_level_directive(3).is_led_silent)
        );
        assert_eq!(cancel.directive_type, "client_action");
        assert_eq!(cancel.json_payload, None);
        assert_eq!(
            cancel.raw_payload.as_deref(),
            Some(&timer_cancel_directive("t1").payload_raw[..])
        );
        assert_ne!(level.request_id, cancel.request_id);
    }

    #[test]
    fn names_other_types_by_number() {
        let frame = super::super::frame::encode(3, &field(0x0a, b"state"));
        assert_eq!(parse(&envelope(&frame)), Event::Other("type 3".into()));
    }
}
