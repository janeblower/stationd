//! The subset of Uniproxy's protobuf protocol stationd reads and writes.
//! Field numbers follow `NAlice.NAliceApi.TClientMessage` and
//! `TServerMessage`; unknown fields are skipped on decode.
//!
//! A frame is `AAPI` and a message, or the big-endian id of a stream and a
//! piece of its Ogg/Opus.

use prost::Message;
use prost_types::{Struct, Value, value::Kind};

pub mod client;
pub mod directive;
pub mod server;

const PREFIX: &[u8; 4] = b"AAPI";

#[derive(Clone, PartialEq, prost::Message)]
pub struct EventHeader {
    #[prost(string, tag = "1")]
    pub message_id: String,
    #[prost(string, tag = "2")]
    pub ref_message_id: String,
    #[prost(int64, optional, tag = "4")]
    pub stream_id: Option<i64>,
    #[prost(string, optional, tag = "8")]
    pub rt_log_id: Option<String>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct StreamControl {
    #[prost(int64, tag = "1")]
    pub stream_id: i64,
    #[prost(string, tag = "2")]
    pub message_id: String,
    #[prost(message, optional, tag = "3")]
    pub close: Option<Close>,
    /// Marks the boundary between wake-word pre-roll and live command audio
    /// for server-side `SpotterValidation` (`TActionSpotterEnd`).
    #[prost(message, optional, tag = "4")]
    pub spotter_end: Option<SpotterEnd>,
}

/// Reason 0 is the usual end.
#[derive(Clone, Copy, PartialEq, Eq, prost::Message)]
pub struct Close {
    #[prost(int32, tag = "1")]
    pub reason: i32,
}

/// Empty action marking the end of the wake-word audio segment.
#[derive(Clone, Copy, PartialEq, Eq, prost::Message)]
pub struct SpotterEnd {}

/// A frame of either side.
#[derive(Debug, PartialEq)]
pub enum Frame<M> {
    Message(M),
    Audio(i64, Vec<u8>),
}

/// `None` for what is no frame.
pub fn decode<M: Message + Default>(frame: &[u8]) -> Option<Frame<M>> {
    if let Some(body) = frame.strip_prefix(PREFIX) {
        return M::decode(body).ok().map(Frame::Message);
    }
    let (stream, audio) = frame.split_first_chunk::<4>()?;
    let stream = u32::from_be_bytes(*stream).into();
    Some(Frame::Audio(stream, audio.to_vec()))
}

pub fn encode(message: &impl Message) -> Vec<u8> {
    [PREFIX.as_slice(), &message.encode_to_vec()].concat()
}

pub fn audio(stream: u32, data: &[u8]) -> Vec<u8> {
    [&stream.to_be_bytes(), data].concat()
}

pub fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// A protobuf `Struct`; `None` for what is no object.
pub fn json_struct(value: serde_json::Value) -> Option<Struct> {
    match json_value(value).kind {
        Some(Kind::StructValue(object)) => Some(object),
        _ => None,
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
        J::Object(object) => Kind::StructValue(Struct {
            fields: object
                .into_iter()
                .map(|(k, v)| (k, json_value(v)))
                .collect(),
        }),
    };
    Value { kind: Some(kind) }
}

/// The inverse of [`json_struct`]. Whole numbers come out as integers.
pub fn struct_json(s: &Struct) -> serde_json::Value {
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

#[cfg(test)]
mod tests {
    use super::server::{Event, ServerMessage, server_message};
    use super::*;

    // Encoded with the full schema; the values are made up.
    const ALICE_RESPONSE: &str = "0abc010a110a06732d7265737012076d2d766f69636512a6010a130a057265712d311206726573702d31180b220012120a0e120cd0bfd180d0b8d0b2d0b5d18248011a7b0a230a0b73696d706c655f74657874120cd0bfd180d0b8d0b2d0b5d1823206636172642d3112540a0d636c69656e745f616374696f6e12147474735f706c61795f706c616365686f6c6465721a147474735f706c61795f706c616365686f6c6465722a150a130a076368616e6e656c12081a064469616c6f674001";
    const ASR_RESULT: &str = "0a440a100a05732d61737212076d2d766f6963656a3008001001180122280d0000803f12130a0cd0bfd180d0b8d0b2d0b5d182150000803f1a0cd09fd180d0b8d0b2d0b5d182";
    const TTS_SPEAK: &str =
        "0a220a120a05732d74747312076d2d766f6963652002720c0a0a617564696f2f6f707573";
    const SYNC_RESPONSE: &str = "0a1d0a100a06732d73796e6312066d2d73796e63c201080a06736573732d31";
    const SERVER_CLOSE: &str = "120d08021207732d636c6f73651a00";

    fn server(hex_body: &str) -> ServerMessage {
        ServerMessage::decode(hex::decode(hex_body).unwrap().as_slice()).unwrap()
    }

    fn event(hex_body: &str) -> (EventHeader, Event) {
        match server(hex_body).message {
            Some(server_message::Message::Event(e)) => (e.header.unwrap(), e.event.unwrap()),
            other => panic!("expected event, got {other:?}"),
        }
    }

    #[test]
    fn events_of_the_full_schema_are_read() {
        let (_, Event::AliceResponse(r)) = event(ALICE_RESPONSE) else {
            panic!()
        };
        let voice = r.voice_response.unwrap();
        assert_eq!(voice.output_speech.unwrap().text, "привет");
        assert!(voice.has_voice_response && !voice.should_listen);
        let body = r.response.unwrap();
        assert_eq!(body.cards[0].text, "привет");
        assert_eq!(body.directives[0].name, "tts_play_placeholder");
        let payload = struct_json(body.directives[0].payload.as_ref().unwrap());
        assert_eq!(payload["channel"], "Dialog");

        let (_, Event::AsrResult(asr)) = event(ASR_RESULT) else {
            panic!()
        };
        assert!(asr.end_of_utt);
        assert_eq!(asr.text(), "Привет");

        let (header, Event::TtsSpeak(_)) = event(TTS_SPEAK) else {
            panic!()
        };
        assert_eq!(header.stream_id, Some(2));
        assert!(matches!(
            event(SYNC_RESPONSE).1,
            Event::SynchronizeStateResponse(_)
        ));
        let Some(server_message::Message::StreamControl(end)) = server(SERVER_CLOSE).message else {
            panic!()
        };
        assert_eq!((end.stream_id, end.close.is_some()), (2, true));
    }

    #[test]
    fn frames_are_messages_or_audio() {
        let message = server(SERVER_CLOSE);
        let frame = encode(&message);
        assert_eq!(hex::encode(&frame[4..]), SERVER_CLOSE);
        assert_eq!(decode(&frame), Some(Frame::Message(message)));

        let frame = audio(16, b"OggS");
        assert_eq!(frame, [0, 0, 0, 16, b'O', b'g', b'g', b'S']);
        let decoded = decode::<ServerMessage>(&frame);
        assert_eq!(decoded, Some(Frame::Audio(16, b"OggS".to_vec())));
        assert_eq!(decode::<ServerMessage>(&[0, 1]), None);
    }

    #[test]
    fn struct_json_inverts_json_struct() {
        let json = serde_json::json!({"a": {"b": [1, true, null, 0.5]}, "c": "d", "n": -3});
        assert_eq!(struct_json(&json_struct(json.clone()).unwrap()), json);
    }
}
