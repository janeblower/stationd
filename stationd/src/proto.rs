//! Minimal subset of the Uniproxy protobuf protocol of Alice.
//!
//! Only the fields stationd reads or writes are declared; unknown fields are
//! skipped by prost on decode. Field numbers follow `NAlice.NAliceApi.TClientMessage`
//! and `TServerMessage`, checked against fixtures generated from the full schema.

use prost_types::{Struct, Value, value::Kind};

/// Placeholder for protobuf messages whose content is irrelevant to stationd.
#[derive(Clone, Copy, PartialEq, Eq, prost::Message)]
pub struct Unit {}

#[derive(Clone, PartialEq, prost::Message)]
pub struct EventHeader {
    #[prost(string, tag = "1")]
    pub message_id: String,
    #[prost(string, tag = "2")]
    pub ref_message_id: String,
    #[prost(int64, optional, tag = "4")]
    pub stream_id: Option<i64>,
    #[prost(int64, optional, tag = "5")]
    pub ack: Option<i64>,
    #[prost(string, optional, tag = "8")]
    pub rt_log_id: Option<String>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct StreamControl {
    #[prost(int64, tag = "1")]
    pub stream_id: i64,
    #[prost(string, tag = "2")]
    pub message_id: String,
    #[prost(oneof = "stream_control::Action", tags = "3, 4")]
    pub action: Option<stream_control::Action>,
}

pub mod stream_control {
    #[derive(Clone, PartialEq, prost::Oneof)]
    pub enum Action {
        #[prost(message, tag = "3")]
        Close(super::Close),
        #[prost(message, tag = "4")]
        SpotterEnd(super::Unit),
    }
}

#[derive(Clone, Copy, PartialEq, Eq, prost::Message)]
pub struct Close {
    #[prost(enumeration = "CloseReason", tag = "1")]
    pub reason: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, prost::Enumeration)]
#[repr(i32)]
pub enum CloseReason {
    Ok = 0,
    InternalError = 1,
    StopRecording = 2,
    AudioSourceStopped = 3,
    Cancel = 4,
    NoSpeech = 5,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct ClientMessage {
    #[prost(oneof = "client_message::Message", tags = "1, 2")]
    pub message: Option<client_message::Message>,
}

pub mod client_message {
    #[derive(Clone, PartialEq, prost::Oneof)]
    pub enum Message {
        #[prost(message, tag = "1")]
        Event(super::ClientEvent),
        #[prost(message, tag = "2")]
        StreamControl(super::StreamControl),
    }
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct ClientEvent {
    #[prost(message, optional, tag = "1")]
    pub header: Option<EventHeader>,
    #[prost(oneof = "client_event::Event", tags = "2, 3, 5, 9, 10, 11, 12, 13")]
    pub event: Option<client_event::Event>,
}

pub mod client_event {
    #[derive(Clone, PartialEq, prost::Oneof)]
    pub enum Event {
        #[prost(message, tag = "2")]
        TextInput(super::AliceRequest),
        #[prost(message, tag = "3")]
        VoiceInput(super::AliceRequest),
        /// Carries the device OAuth token; its content is deliberately not decoded.
        #[prost(message, tag = "5")]
        SynchronizeStateRequest(super::Unit),
        #[prost(message, tag = "9")]
        Ack(super::Unit),
        #[prost(message, tag = "10")]
        ContinueRequest(super::RequestRef),
        #[prost(message, tag = "11")]
        CancelRequest(super::RequestRef),
        /// Recognition only, as stationd asks it of the real Uniproxy.
        #[prost(message, boxed, tag = "12")]
        AsrRecognize(Box<super::AsrRecognize>),
        /// Synthesis only, as stationd asks it of the real Uniproxy.
        #[prost(message, boxed, tag = "13")]
        TtsGenerate(Box<super::TtsGenerate>),
    }
}

/// `NAlice.NAliceApi.TAsrRecognize`, reduced to what a recognition needs.
#[derive(Clone, PartialEq, prost::Message)]
pub struct AsrRecognize {
    #[prost(string, tag = "1")]
    pub lang: String,
    #[prost(string, tag = "2")]
    pub topic: String,
    #[prost(string, tag = "3")]
    pub format: String,
}

/// `NAlice.NAliceApi.TTtsGenerate`; fields 5 and 9 are speed and volume.
#[derive(Clone, PartialEq, prost::Message)]
pub struct TtsGenerate {
    #[prost(string, tag = "1")]
    pub lang: String,
    #[prost(string, tag = "2")]
    pub emotion: String,
    #[prost(string, tag = "3")]
    pub format: String,
    #[prost(string, tag = "4")]
    pub quality: String,
    #[prost(double, tag = "5")]
    pub speed: f64,
    #[prost(string, tag = "7")]
    pub text: String,
    #[prost(string, tag = "8")]
    pub voice: String,
    #[prost(double, tag = "9")]
    pub volume: f64,
}

/// `TAliceRequestProto`, reduced to its header.
#[derive(Clone, PartialEq, prost::Message)]
pub struct AliceRequest {
    #[prost(message, optional, tag = "1")]
    pub header: Option<AliceRequestHeader>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct AudioPlayer {
    /// `TPlayerState`: Unknown, Idle, Playing, Paused, Buffering, Stopped, Finished.
    #[prost(int32, optional, tag = "1")]
    pub player_state: Option<i32>,
    #[prost(int32, optional, tag = "2")]
    pub offset_ms: Option<i32>,
    #[prost(message, optional, tag = "3")]
    pub currently_playing: Option<CurrentlyPlaying>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct CurrentlyPlaying {
    #[prost(string, optional, tag = "1")]
    pub stream_id: Option<String>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct AliceRequestHeader {
    #[prost(string, optional, tag = "1")]
    pub request_id: Option<String>,
    #[prost(string, optional, tag = "2")]
    pub prev_req_id: Option<String>,
    #[prost(uint32, optional, tag = "3")]
    pub sequence_number: Option<u32>,
}

/// `TContinueRequest` and `TCancelRequest` share field 1; the cancel reason is ignored.
#[derive(Clone, PartialEq, prost::Message)]
pub struct RequestRef {
    #[prost(string, tag = "1")]
    pub request_message_id: String,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct ServerMessage {
    #[prost(oneof = "server_message::Message", tags = "1, 2")]
    pub message: Option<server_message::Message>,
}

pub mod server_message {
    #[derive(Clone, PartialEq, prost::Oneof)]
    pub enum Message {
        #[prost(message, tag = "1")]
        Event(super::ServerEvent),
        #[prost(message, tag = "2")]
        StreamControl(super::StreamControl),
    }
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct ServerEvent {
    #[prost(message, optional, tag = "1")]
    pub header: Option<EventHeader>,
    #[prost(oneof = "server_event::Event", tags = "2, 3, 5, 13, 14, 16, 24")]
    pub event: Option<server_event::Event>,
}

pub mod server_event {
    #[derive(Clone, PartialEq, prost::Oneof)]
    pub enum Event {
        #[prost(message, boxed, tag = "2")]
        AliceResponse(Box<super::AliceResponse>),
        #[prost(message, tag = "3")]
        DeferredAliceResponse(super::DeferredAliceResponse),
        #[prost(message, tag = "5")]
        Push(super::Push),
        #[prost(message, tag = "13")]
        AsrResult(super::AsrResult),
        #[prost(message, tag = "14")]
        TtsSpeak(super::TtsSpeak),
        #[prost(message, tag = "16")]
        SpotterValidation(super::SpotterValidation),
        #[prost(message, tag = "24")]
        SynchronizeStateResponse(super::SynchronizeStateResponse),
    }
}

/// `TDeferedAliceResponseProto`: an answer sent after a response that held
/// only a speech placeholder, reduced to its text and request.
#[derive(Clone, PartialEq, prost::Message)]
pub struct DeferredAliceResponse {
    #[prost(message, optional, tag = "1")]
    pub answer: Option<DeferredAnswer>,
    #[prost(string, tag = "6")]
    pub request_id: String,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct DeferredAnswer {
    #[prost(string, tag = "1")]
    pub text: String,
}

/// `TPush`: directives the server sends on its own, outside any request.
#[derive(Clone, PartialEq, prost::Message)]
pub struct Push {
    #[prost(string, repeated, tag = "1")]
    pub push_ids: Vec<String>,
    #[prost(message, repeated, tag = "3")]
    pub directives: Vec<Directive>,
}

/// Whether the cloud heard the wake word too.
#[derive(Clone, Copy, PartialEq, Eq, prost::Message)]
pub struct SpotterValidation {
    #[prost(enumeration = "SpotterResult", tag = "1")]
    pub result: i32,
    #[prost(bool, optional, tag = "3")]
    pub canceled_cause_of_multiactivation: Option<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, prost::Enumeration)]
#[repr(i32)]
pub enum SpotterResult {
    SpottingRejected = 0,
    Ok = 1,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct SynchronizeStateResponse {
    #[prost(string, tag = "1")]
    pub session_id: String,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct TtsSpeak {
    #[prost(string, tag = "1")]
    pub format: String,
    #[prost(bool, tag = "2")]
    pub is_whisper: bool,
    #[prost(int32, optional, tag = "6")]
    pub sound_level: Option<i32>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct AsrResult {
    #[prost(message, repeated, tag = "4")]
    pub recognition: Vec<AsrRecognition>,
    #[prost(enumeration = "AsrResponseCode", optional, tag = "1")]
    pub response_code: Option<i32>,
    #[prost(uint32, optional, tag = "2")]
    pub messages_count: Option<u32>,
    #[prost(bool, optional, tag = "3")]
    pub end_of_utt: Option<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, prost::Enumeration)]
#[repr(i32)]
pub enum AsrResponseCode {
    Ok = 0,
    InternalError = 1,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct AsrRecognition {
    #[prost(message, repeated, tag = "2")]
    pub words: Vec<AsrWord>,
    #[prost(float, optional, tag = "1")]
    pub confidence: Option<f32>,
    #[prost(string, optional, tag = "3")]
    pub normalized: Option<String>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct AsrWord {
    #[prost(string, optional, tag = "1")]
    pub value: Option<String>,
    #[prost(float, optional, tag = "2")]
    pub confidence: Option<f32>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct AliceResponse {
    #[prost(message, optional, tag = "1")]
    pub header: Option<AliceResponseHeader>,
    #[prost(message, optional, tag = "2")]
    pub voice_response: Option<VoiceResponse>,
    #[prost(message, optional, tag = "3")]
    pub response: Option<Response>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct AliceResponseHeader {
    #[prost(string, optional, tag = "1")]
    pub request_id: Option<String>,
    #[prost(string, optional, tag = "2")]
    pub response_id: Option<String>,
    #[prost(uint32, optional, tag = "3")]
    pub sequence_number: Option<u32>,
    #[prost(string, optional, tag = "4")]
    pub dialog_id: Option<String>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct VoiceResponse {
    #[prost(message, optional, tag = "1")]
    pub output_speech: Option<OutputSpeech>,
    #[prost(bool, tag = "2")]
    pub should_listen: bool,
    #[prost(bool, tag = "9")]
    pub has_voice_response: bool,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct OutputSpeech {
    #[prost(string, optional, tag = "2")]
    pub text: Option<String>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct Response {
    #[prost(message, repeated, tag = "1")]
    pub cards: Vec<Card>,
    #[prost(message, repeated, tag = "2")]
    pub directives: Vec<Directive>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct Card {
    #[prost(string, tag = "1")]
    pub card_type: String,
    #[prost(string, optional, tag = "2")]
    pub text: Option<String>,
    #[prost(string, optional, tag = "6")]
    pub card_id: Option<String>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct Directive {
    #[prost(string, tag = "1")]
    pub directive_type: String,
    #[prost(string, tag = "2")]
    pub name: String,
    #[prost(string, tag = "3")]
    pub analytics_type: String,
    #[prost(bool, tag = "8")]
    pub is_led_silent: bool,
    #[prost(message, optional, tag = "5")]
    pub payload: Option<prost_types::Struct>,
    /// The typed directive itself.
    #[prost(bytes = "vec", tag = "15")]
    pub payload_raw: Vec<u8>,
}

/// `TAlarmCapability.TTimerSetDirective`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct TimerSetDirective {
    #[prost(string, tag = "1")]
    pub name: String,
    #[prost(message, optional, tag = "2")]
    pub timer: Option<TimerDescription>,
}

/// `NAlice.NData.TTimerDescription`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct TimerDescription {
    #[prost(string, tag = "1")]
    pub timer_id: String,
    #[prost(uint64, tag = "2")]
    pub start_timestamp: u64,
    #[prost(uint32, tag = "3")]
    pub duration: u32,
    #[prost(uint32, tag = "4")]
    pub remaining: u32,
    #[prost(string, tag = "10")]
    pub title: String,
}

/// `TTimerCancelDirective`, `TTimerPauseDirective`, `TTimerResumeDirective`,
/// and `TAlarmCancelDirective`, whose second field is the alarm id.
#[derive(Clone, PartialEq, prost::Message)]
pub struct TimerIdDirective {
    #[prost(string, tag = "1")]
    pub name: String,
    #[prost(string, tag = "2")]
    pub timer_id: String,
}

/// `TAlarmCapability.TAlarmAddDirective`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct AlarmAddDirective {
    #[prost(string, tag = "1")]
    pub name: String,
    #[prost(message, optional, tag = "2")]
    pub alarm: Option<Alarm>,
}

/// `NAlice.NData.TAlarm`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct Alarm {
    #[prost(string, tag = "1")]
    pub alarm_id: String,
    #[prost(message, optional, tag = "2")]
    pub local_time: Option<AlarmTime>,
    #[prost(message, repeated, tag = "5")]
    pub activation_days: Vec<ActivationDay>,
    #[prost(message, optional, tag = "7")]
    pub timezone: Option<Timezone>,
    #[prost(string, tag = "10")]
    pub title: String,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct AlarmTime {
    #[prost(uint32, tag = "1")]
    pub hours: u32,
    #[prost(uint32, tag = "2")]
    pub minutes: u32,
    #[prost(uint32, tag = "3")]
    pub seconds: u32,
}

/// `TAlarm.TActivationDay`: a weekday (1 = Monday) or one date.
#[derive(Clone, PartialEq, prost::Message)]
pub struct ActivationDay {
    #[prost(oneof = "activation_day::Day", tags = "1, 2")]
    pub day: Option<activation_day::Day>,
}

pub mod activation_day {
    #[derive(Clone, PartialEq, prost::Oneof)]
    pub enum Day {
        #[prost(int32, tag = "1")]
        Weekday(i32),
        #[prost(message, tag = "2")]
        Date(super::AlarmDate),
    }
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct AlarmDate {
    #[prost(uint32, tag = "1")]
    pub year: u32,
    #[prost(uint32, tag = "2")]
    pub month: u32,
    #[prost(uint32, tag = "3")]
    pub day: u32,
}

/// `NAlice.NData.TTimezone`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct Timezone {
    #[prost(string, tag = "1")]
    pub timezone_name: String,
    #[prost(int64, tag = "2")]
    pub offset_seconds: i64,
}

pub(crate) fn json_struct(object: serde_json::Map<String, serde_json::Value>) -> Struct {
    Struct {
        fields: object
            .into_iter()
            .map(|(k, v)| (k, json_value(v)))
            .collect(),
    }
}

pub(crate) fn json_value(value: serde_json::Value) -> Value {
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

/// The inverse of [`json_struct`]. Whole numbers come out as integers.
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn struct_json_inverts_json_struct() {
        let json = serde_json::json!({"a": {"b": [1, true, null, 0.5]}, "c": "d", "n": -3});
        let serde_json::Value::Object(o) = json.clone() else {
            unreachable!()
        };
        assert_eq!(struct_json(&json_struct(o)), json);
    }
}
