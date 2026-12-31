//! `TClientMessage`.

use prost_types::Struct;

use super::{Close, EventHeader, SpotterEnd, StreamControl, encode, new_id};

/// `TEvent.Type`.
pub const VOICE_INPUT: i32 = 1;
pub const TEXT_INPUT: i32 = 2;
pub const SERVER_ACTION: i32 = 6;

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
    #[prost(oneof = "Event", tags = "2, 3, 5, 9, 10, 11, 12, 13")]
    pub event: Option<Event>,
}

#[derive(Clone, PartialEq, prost::Oneof)]
pub enum Event {
    /// A server action too.
    #[prost(message, boxed, tag = "2")]
    TextInput(Box<AliceRequest>),
    #[prost(message, boxed, tag = "3")]
    VoiceInput(Box<AliceRequest>),
    #[prost(message, boxed, tag = "5")]
    SynchronizeState(Box<SynchronizeState>),
    #[prost(message, tag = "9")]
    Ack(Ack),
    #[prost(message, tag = "10")]
    Continue(RequestRef),
    #[prost(message, tag = "11")]
    Cancel(RequestRef),
    #[prost(message, boxed, tag = "12")]
    AsrRecognize(Box<AsrRecognize>),
    #[prost(message, boxed, tag = "13")]
    TtsGenerate(Box<TtsGenerate>),
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct Ack {
    #[prost(message, optional, tag = "1")]
    pub received: Option<EventHeader>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct RequestRef {
    #[prost(string, tag = "1")]
    pub request_message_id: String,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct AsrRecognize {
    #[prost(string, tag = "1")]
    pub lang: String,
    #[prost(string, tag = "2")]
    pub topic: String,
    #[prost(string, tag = "3")]
    pub format: String,
    #[prost(message, optional, tag = "7")]
    pub options: Option<AsrOptions>,
}

#[derive(Clone, Copy, PartialEq, Eq, prost::Message)]
pub struct AsrOptions {
    #[prost(bool, tag = "1")]
    pub partial_results: bool,
}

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

/// `TClientInfoProto`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct Application {
    #[prost(string, tag = "1")]
    pub app_id: String,
    #[prost(string, tag = "2")]
    pub app_version: String,
    #[prost(string, tag = "3")]
    pub os_version: String,
    #[prost(string, tag = "4")]
    pub platform: String,
    #[prost(string, tag = "5")]
    pub uuid: String,
    #[prost(string, tag = "6")]
    pub device_id: String,
    #[prost(string, tag = "7")]
    pub lang: String,
    #[prost(string, tag = "8")]
    pub client_time: String,
    #[prost(string, tag = "9")]
    pub timezone: String,
    #[prost(string, tag = "10")]
    pub epoch: String,
    #[prost(string, tag = "11")]
    pub device_model: String,
    #[prost(string, tag = "12")]
    pub device_manufacturer: String,
    #[prost(string, tag = "16")]
    pub quasmodrom_group: String,
    #[prost(string, tag = "17")]
    pub quasmodrom_subgroup: String,
    #[prost(string, tag = "19")]
    pub firmware: String,
    #[prost(string, tag = "21")]
    pub wifi_model: String,
    #[prost(uint32, tag = "23")]
    pub client_type: u32,
}

/// `TExperimentsProto`: a map from a name to a value.
#[derive(Clone, PartialEq, prost::Message)]
pub struct Experiments {
    #[prost(map = "string, message", tag = "1")]
    pub flags: std::collections::HashMap<String, Experiment>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct Experiment {
    #[prost(string, tag = "1")]
    pub value: String,
}

/// `TSynchronizeStateRequest`, the hello.
#[derive(Clone, PartialEq, prost::Message)]
pub struct SynchronizeState {
    #[prost(string, tag = "1")]
    pub oauth_token: String,
    #[prost(string, tag = "2")]
    pub api_key: String,
    #[prost(message, optional, tag = "3")]
    pub application: Option<Application>,
    #[prost(string, repeated, tag = "4")]
    pub supported_features: Vec<String>,
    #[prost(message, optional, tag = "6")]
    pub experiments: Option<Experiments>,
    #[prost(uint32, repeated, tag = "7")]
    pub supported_events: Vec<u32>,
    #[prost(message, repeated, tag = "8")]
    pub users: Vec<User>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct User {
    #[prost(string, tag = "1")]
    pub oauth_token: String,
    #[prost(string, tag = "2")]
    pub uid: String,
}

/// `TAliceRequestProto`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct AliceRequest {
    #[prost(message, optional, tag = "1")]
    pub header: Option<RequestHeader>,
    #[prost(message, optional, tag = "2")]
    pub application: Option<Application>,
    #[prost(message, optional, tag = "3")]
    pub request: Option<RequestBody>,
    #[prost(bool, tag = "15")]
    pub enable_spotter_validation: bool,
    #[prost(string, tag = "16")]
    pub spotter_phrase: String,
    #[prost(string, tag = "18")]
    pub lang: String,
    #[prost(string, tag = "19")]
    pub topic: String,
    #[prost(string, tag = "22")]
    pub format: String,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct RequestHeader {
    #[prost(string, tag = "1")]
    pub request_id: String,
    #[prost(uint32, tag = "3")]
    pub sequence_number: u32,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct RequestBody {
    #[prost(message, optional, tag = "1")]
    pub event: Option<Input>,
    #[prost(message, optional, tag = "3")]
    pub experiments: Option<Experiments>,
    #[prost(message, optional, tag = "4")]
    pub device_state: Option<DeviceState>,
    #[prost(message, optional, tag = "5")]
    pub options: Option<RequestOptions>,
    #[prost(bool, tag = "6")]
    pub voice_session: bool,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct RequestOptions {
    #[prost(string, tag = "1")]
    pub oauth_token: String,
    #[prost(string, repeated, tag = "4")]
    pub supported_features: Vec<String>,
}

/// `NAlice.TEvent`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct Input {
    #[prost(int32, tag = "1")]
    pub kind: i32,
    #[prost(string, tag = "5")]
    pub text: String,
    #[prost(message, optional, tag = "8")]
    pub payload: Option<Struct>,
    #[prost(string, tag = "9")]
    pub name: String,
}

/// `TDeviceState`: what Alice answers by.
#[derive(Clone, PartialEq, prost::Message)]
pub struct DeviceState {
    #[prost(string, tag = "1")]
    pub device_id: String,
    #[prost(uint32, tag = "2")]
    pub sound_level: u32,
    #[prost(bool, tag = "3")]
    pub sound_muted: bool,
    #[prost(string, tag = "7")]
    pub alarms_state: String,
    #[prost(message, optional, tag = "8")]
    pub alarm_state: Option<AlarmState>,
    #[prost(message, optional, tag = "10")]
    pub timers: Option<Timers>,
    #[prost(message, optional, tag = "22")]
    pub audio_player: Option<AudioPlayer>,
    #[prost(message, optional, tag = "24")]
    pub bluetooth: Option<Bluetooth>,
    #[prost(message, optional, tag = "37")]
    pub reminders: Option<Reminders>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct AlarmState {
    #[prost(string, tag = "1")]
    pub icalendar: String,
    #[prost(bool, tag = "2")]
    pub currently_playing: bool,
    #[prost(uint32, optional, tag = "4")]
    pub max_sound_level: Option<u32>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct Timers {
    #[prost(message, repeated, tag = "1")]
    pub active: Vec<Timer>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct Timer {
    #[prost(string, tag = "1")]
    pub timer_id: String,
    #[prost(uint64, tag = "2")]
    pub start_timestamp: u64,
    #[prost(uint32, tag = "3")]
    pub duration: u32,
    #[prost(uint32, tag = "4")]
    pub remaining: u32,
    #[prost(bool, tag = "5")]
    pub currently_playing: bool,
    #[prost(bool, tag = "6")]
    pub paused: bool,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct AudioPlayer {
    /// 2 is playing, 3 is paused.
    #[prost(int32, tag = "1")]
    pub state: i32,
    #[prost(int32, tag = "2")]
    pub offset_ms: i32,
    #[prost(message, optional, tag = "3")]
    pub currently_playing: Option<CurrentlyPlaying>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct CurrentlyPlaying {
    #[prost(string, tag = "1")]
    pub stream_id: String,
}

/// The connections are not known.
#[derive(Clone, Copy, PartialEq, Eq, prost::Message)]
pub struct Bluetooth {}

#[derive(Clone, PartialEq, prost::Message)]
pub struct Reminders {
    #[prost(message, repeated, tag = "1")]
    pub list: Vec<Reminder>,
    #[prost(int32, tag = "3")]
    pub sync_state: i32,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct Reminder {
    #[prost(string, tag = "1")]
    pub id: String,
    #[prost(string, tag = "2")]
    pub text: String,
    #[prost(string, tag = "3")]
    pub epoch: String,
    #[prost(string, tag = "4")]
    pub time_zone: String,
    #[prost(string, tag = "5")]
    pub origin: String,
}

/// An event with a message id of its own.
pub fn event(event: Event) -> Vec<u8> {
    let header = EventHeader {
        message_id: new_id(),
        ..EventHeader::default()
    };
    event_frame(header, event)
}

pub fn event_frame(header: EventHeader, event: Event) -> Vec<u8> {
    encode(&ClientMessage {
        message: Some(client_message::Message::Event(ClientEvent {
            header: Some(header),
            event: Some(event),
        })),
    })
}

/// The end of a phrase. A plain close, not `SpotterEnd`: only then does
/// Uniproxy mark the end of the utterance.
pub fn close(stream: u32) -> Vec<u8> {
    encode(&ClientMessage {
        message: Some(client_message::Message::StreamControl(StreamControl {
            stream_id: stream.into(),
            message_id: new_id(),
            close: Some(Close { reason: 0 }),
            spotter_end: None,
        })),
    })
}

/// Marks the end of the wake-word pre-roll so Uniproxy can validate the
/// spotter phrase and recognize the command that follows.
pub fn spotter_end(stream: u32) -> Vec<u8> {
    encode(&ClientMessage {
        message: Some(client_message::Message::StreamControl(StreamControl {
            stream_id: stream.into(),
            message_id: new_id(),
            close: None,
            spotter_end: Some(SpotterEnd {}),
        })),
    })
}
