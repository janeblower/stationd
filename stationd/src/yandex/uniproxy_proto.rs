//! Standalone `NAlice.NAliceApi` protobuf builders for native UniProxy sessions
//! (no `aliced` required).
//!
//! Field tags match `NAlice.NAliceApi` (`TClientMessage`, `TServerMessage`,
//! `TSynchronizeStateRequest`, `TClientInfoProto`, `TAliceRequestProto`,
//! `TDeviceState`, `TGoAway`) verified against `maind` and `crate::fixtures`.

use prost::Message;
use prost_types::Struct;

use crate::proto::{
    AliceEvent, AliceRequestHeader, AudioPlayer, ClientEvent, ClientMessage, Close, CloseReason,
    EventHeader, RequestRef, StreamControl, Unit, client_event::Event as C, client_message,
    stream_control,
};
use crate::wire::PREFIX;
use crate::yandex::identity::DeviceIdentity;

/// `TEvent.Type` enum values in `NAlice.TEvent`.
pub const EVENT_TYPE_VOICE_INPUT: i32 = 1;
pub const EVENT_TYPE_TEXT_INPUT: i32 = 2;
pub const EVENT_TYPE_SERVER_ACTION: i32 = 8;

/// `TSynchronizeStateRequest.supported_proto_alice_api_events` (field 7, packed).
/// Captured from live Station Lite `maind` (`4778262442`): without this field,
/// `wss://uniproxy.alice.yandex.net/uni.ws` does not emit AAPI protobuf replies.
pub const SUPPORTED_PROTO_ALICE_API_EVENTS: &[u32] = &[
    3, 5, 6, 7, 9, 13, 15, 17, 18, 20, 21, 23, 25, 27, 28, 30, 37, 38, 41, 49, 60, 62, 67,
];

/// Default `supportedFeatures` from Station Lite (`yandexmicro`) `quasar.cfg`.
pub const YANDEXMICRO_SUPPORTED_FEATURES: &[&str] = &[
    "relative_volume_change",
    "absolute_volume_change",
    "change_alarm_sound",
    "change_alarm_sound_level",
    "music_player_allow_shots",
    "audio_client",
    "audio_client_hls",
    "tts_play_placeholder",
    "publicly_available",
    "directive_sequencer",
    "bluetooth_player",
    "set_alarm_semantic_frame_v2",
    "set_alarm_semantic_frame_v3",
    "muzpult",
    "thin_fm_radio_client",
    "notifications",
    "audio_bitrate192",
    "audio_bitrate320",
    "prefetch_invalidation",
    "play_tts_sound_level",
    "supports_streaming_response",
    "supports_directive_payload_raw",
    "supports_inner_directive_payload_raw",
];

/// Default `experiments` flags from Station Lite `quasar.cfg`.
pub const YANDEXMICRO_EXPERIMENTS: &[&str] = &[
    "music",
    "general_conversation",
    "quasar",
    "enable_reminders_todos",
    "enable_partials",
    "music_session",
    "music_partials",
    "music_recognizer",
    "ambient_sound",
    "change_alarm_sound",
    "change_alarm_sound_music",
    "change_alarm_sound_radio",
    "mm_use_directive_payload_raw",
];

/// `NAlice.TClientInfoProto` (embedded as `Application` in `TSynchronizeStateRequest`
/// and `TAliceRequestProto`).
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
    pub timestamp: String,
    #[prost(string, tag = "11")]
    pub device_model: String,
    #[prost(string, tag = "12")]
    pub device_manufacturer: String,
    #[prost(string, tag = "16")]
    pub quasar_platform: String,
    #[prost(string, tag = "17")]
    pub quasar_env: String,
    #[prost(string, tag = "19")]
    pub firmware_version: String,
    #[prost(string, tag = "21")]
    pub device_vendor: String,
    #[prost(uint32, tag = "23")]
    pub client_type: u32,
}

impl Application {
    pub fn from_identity(id: &DeviceIdentity, lang: &str, timezone: &str) -> Self {
        let now = jiff::Timestamp::now();
        Self {
            app_id: id.app_id.clone(),
            app_version: id.app_version.clone(),
            os_version: id.os_version.clone(),
            platform: id.os.clone(),
            uuid: id.uuid.clone(),
            device_id: id.device_id.clone(),
            lang: lang.to_owned(),
            client_time: now.strftime("%Y%m%dT%H%M%S").to_string(),
            timezone: timezone.to_owned(),
            timestamp: now.as_second().to_string(),
            device_model: id.device_type.clone(),
            device_manufacturer: id.manufacturer.clone(),
            quasar_platform: "production".into(),
            quasar_env: "production".into(),
            firmware_version: id.software_version.clone(),
            device_vendor: "Amlogic".into(),
            client_type: 1,
        }
    }
}

/// `NAlice.TExperimentsProto`: map of experiment name -> `TValue { tag 1 = string }`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct ExperimentsProto {
    #[prost(message, repeated, tag = "1")]
    pub storage: Vec<ExperimentEntry>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct ExperimentEntry {
    #[prost(string, tag = "1")]
    pub key: String,
    #[prost(message, optional, tag = "2")]
    pub value: Option<ExperimentValue>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct ExperimentValue {
    #[prost(string, tag = "1")]
    pub string: String,
}

/// `TSynchronizeStateRequest.TUserAccount` (field 8).
#[derive(Clone, PartialEq, prost::Message)]
pub struct SyncUserAccount {
    #[prost(string, tag = "1")]
    pub oauth_token: String,
    #[prost(string, tag = "2")]
    pub uid: String,
}

/// Full `NAlice.NAliceApi.TSynchronizeStateRequest`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct SynchronizeStateRequestFull {
    #[prost(string, tag = "1")]
    pub oauth_token: String,
    #[prost(string, tag = "2")]
    pub api_key: String,
    #[prost(message, optional, tag = "3")]
    pub application: Option<Application>,
    #[prost(string, repeated, tag = "4")]
    pub supported_features: Vec<String>,
    #[prost(message, optional, tag = "6")]
    pub experiments: Option<ExperimentsProto>,
    #[prost(uint32, repeated, tag = "7")]
    pub supported_proto_alice_api_events: Vec<u32>,
    #[prost(message, repeated, tag = "8")]
    pub user_accounts: Vec<SyncUserAccount>,
}

/// `NAlice.NAliceApi.TDeviceState` with speaker volume, mute, alarms, timers,
/// audio player, and Bluetooth state (verified against `maind` `0x95eda6`).
#[derive(Clone, PartialEq, prost::Message)]
pub struct DeviceStateFull {
    #[prost(string, tag = "1")]
    pub device_id: String,
    #[prost(int32, tag = "2")]
    pub sound_level: i32,
    #[prost(bool, tag = "3")]
    pub sound_muted: bool,
    #[prost(bool, tag = "4")]
    pub is_tv_plugged_in: bool,
    #[prost(string, tag = "7")]
    pub alarms_state: String,
    #[prost(message, optional, tag = "8")]
    pub alarm_state: Option<AlarmStateFull>,
    #[prost(message, optional, tag = "10")]
    pub timers: Option<TimersState>,
    #[prost(message, optional, tag = "22")]
    pub audio_player: Option<AudioPlayer>,
    #[prost(message, optional, tag = "24")]
    pub bluetooth: Option<BluetoothState>,
    #[prost(message, optional, tag = "37")]
    pub device_reminders: Option<DeviceRemindersState>,
}

/// `NAlice.NAliceApi.TDeviceState.TAlarmState` (`maind` `0x95a576`).
#[derive(Clone, PartialEq, prost::Message)]
pub struct AlarmStateFull {
    #[prost(string, tag = "1")]
    pub icalendar: String,
    #[prost(bool, tag = "2")]
    pub currently_playing: bool,
    #[prost(int32, tag = "4")]
    pub max_sound_level: i32,
    #[prost(bool, tag = "5")]
    pub max_sound_level_is_set: bool,
    #[prost(bool, tag = "6")]
    pub sound_alarm_setting_is_set: bool,
}

/// `NAlice.NData.NReminders.TDeviceRemindersState` (`maind` `0x97b680`).
#[derive(Clone, PartialEq, prost::Message)]
pub struct DeviceRemindersState {
    #[prost(message, repeated, tag = "1")]
    pub list: Vec<ReminderItem>,
    #[prost(int32, tag = "3")]
    pub sync_status: i32,
}

/// `NAlice.NData.NReminders.TDeviceRemindersState.TItem` (`maind` `0x97b164`).
#[derive(Clone, PartialEq, prost::Message)]
pub struct ReminderItem {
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

/// `NAlice.NData.TAlarmSoundSettings.TMediaSettings.TServerAction` (`maind` `0xa5a040`).
#[derive(Clone, PartialEq, prost::Message)]
pub struct AlarmServerAction {
    #[prost(string, tag = "1")]
    pub name: String,
    #[prost(message, optional, tag = "2")]
    pub payload: Option<Struct>,
    #[prost(bool, tag = "3")]
    pub ignore_answer: bool,
}

/// `NAlice.NData.TAlarmSoundSettings.TMediaSettings` (`maind` `0xa5a490`).
#[derive(Clone, PartialEq, prost::Message)]
pub struct AlarmMediaSettings {
    #[prost(message, optional, tag = "1")]
    pub server_action: Option<AlarmServerAction>,
    #[prost(message, optional, tag = "2")]
    pub default_sound: Option<Unit>,
}

/// `NAlice.NData.TAlarmSoundSettings.TSoundLevelInfo` (`maind` `0xa5a782`).
#[derive(Clone, PartialEq, prost::Message)]
pub struct AlarmSoundLevelInfo {
    #[prost(int32, tag = "1")]
    pub min_level: i32,
    #[prost(int32, tag = "2")]
    pub max_level: i32,
    #[prost(int32, tag = "3")]
    pub step_ms: i32,
    #[prost(float, tag = "4")]
    pub start_gain: f32,
    #[prost(float, tag = "5")]
    pub end_gain: f32,
}

/// `NAlice.NData.TAlarmSoundSettings` (`maind` `0xa5ab24`).
#[derive(Clone, PartialEq, prost::Message)]
pub struct AlarmSoundSettings {
    #[prost(message, optional, tag = "1")]
    pub media_settings: Option<AlarmMediaSettings>,
    #[prost(message, optional, tag = "2")]
    pub sound_level_info: Option<AlarmSoundLevelInfo>,
}

/// `NAlice.TAlarmCapability.TAlarmSoundSettingsUpdateDirective` (`maind` `0xa57768`).
#[derive(Clone, PartialEq, prost::Message)]
pub struct AlarmSoundSettingsUpdateDirective {
    #[prost(string, tag = "1")]
    pub name: String,
    #[prost(message, optional, tag = "2")]
    pub settings: Option<AlarmSoundSettings>,
}

/// `NAlice.TAlarmCapability.TAlarmUpdateSoundLevelDirective` (`maind` `0xa57a50`).
#[derive(Clone, PartialEq, prost::Message)]
pub struct AlarmUpdateSoundLevelDirective {
    #[prost(string, tag = "1")]
    pub name: String,
    #[prost(message, optional, tag = "2")]
    pub sound_level_info: Option<AlarmSoundLevelInfo>,
}

/// `NAlice.TBuiltInButtonsCapability.TSetBlockedDirective` (`maind` `0x91c982`).
#[derive(Clone, PartialEq, prost::Message)]
pub struct SetBlockedDirective {
    #[prost(bool, tag = "1")]
    pub is_blocked: bool,
}

/// `NAlice.TAudioPlayerCapability.TAudioSetSpeedLevelDirective` (`maind` `0x984bfc`).
#[derive(Clone, PartialEq, prost::Message)]
pub struct AudioSetSpeedLevelDirective {
    #[prost(double, tag = "1")]
    pub speed: f64,
    #[prost(string, tag = "1000")]
    pub name: String,
}

/// `NAlice.NAliceApi.TDeviceState.TTimers` (`maind` `0x959eba`).
#[derive(Clone, PartialEq, prost::Message)]
pub struct TimersState {
    #[prost(message, repeated, tag = "1")]
    pub active_timers: Vec<ActiveTimerState>,
}

/// `NAlice.NAliceApi.TDeviceState.TTimers.TTimer` (`maind` `0x959ac6`).
#[derive(Clone, PartialEq, prost::Message)]
pub struct ActiveTimerState {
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

/// `NAlice.NAliceApi.TDeviceState.TBluetooth` (`maind` `0x95bb7e`).
#[derive(Clone, PartialEq, prost::Message)]
pub struct BluetoothState {
    #[prost(message, repeated, tag = "1")]
    pub current_connections: Vec<BluetoothConnection>,
}

/// `NAlice.NAliceApi.TDeviceState.TBluetooth.TConnection`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct BluetoothConnection {
    #[prost(string, tag = "1")]
    pub name: String,
}

/// `NAlice.TEqualizerCapability.TSetFixedEqualizerBandsDirective` (`maind` `0xe31524`).
#[derive(Clone, PartialEq, prost::Message)]
pub struct SetFixedEqualizerBandsDirective {
    #[prost(double, repeated, tag = "1")]
    pub gains: Vec<f64>,
    #[prost(string, tag = "1000")]
    pub name: String,
}

/// `NAlice.TEqualizerCapability.TBandState` (`maind` `0xe30f8a`).
#[derive(Clone, PartialEq, prost::Message)]
pub struct EqualizerBandState {
    #[prost(double, tag = "1")]
    pub gain: f64,
    #[prost(double, tag = "2")]
    pub freq: f64,
    #[prost(double, tag = "3")]
    pub width: f64,
    #[prost(int32, tag = "4")]
    pub band_type: i32,
}

/// `NAlice.TEqualizerCapability.TSetAdjustableEqualizerBandsDirective` (`maind` `0xe31270`).
#[derive(Clone, PartialEq, prost::Message)]
pub struct SetAdjustableEqualizerBandsDirective {
    #[prost(message, repeated, tag = "1")]
    pub bands: Vec<EqualizerBandState>,
    #[prost(string, tag = "1000")]
    pub name: String,
}

/// `NAlice.TDoNotDisturbCapability.TSetDoNotDisturbStateDirective` (`maind` `0xcbc184`).
#[derive(Clone, PartialEq, prost::Message)]
pub struct SetDoNotDisturbStateDirective {
    #[prost(int32, tag = "1")]
    pub state: i32,
    #[prost(string, tag = "1000")]
    pub name: String,
}

/// `NAlice.TNotificationCapability.TNotification` (`maind` `0xd5a378`).
#[derive(Clone, PartialEq, prost::Message)]
pub struct NotificationItem {
    #[prost(string, tag = "1")]
    pub id: String,
}

/// `NAlice.TNotificationCapability.TNotifyDirective` (`maind` `0xd5a864`).
#[derive(Clone, PartialEq, prost::Message)]
pub struct NotifyDirective {
    #[prost(string, tag = "1")]
    pub name: String,
    #[prost(message, repeated, tag = "2")]
    pub notifications: Vec<NotificationItem>,
    #[prost(int32, tag = "3")]
    pub ring: i32,
    #[prost(string, tag = "4")]
    pub version_id: String,
}

/// `NAlice.TEvent` for VoiceInput / TextInput / ServerAction.
#[derive(Clone, PartialEq, prost::Message)]
pub struct FullAliceEvent {
    #[prost(int32, tag = "1")]
    pub event_type: i32,
    #[prost(string, optional, tag = "5")]
    pub text: Option<String>,
    #[prost(message, optional, tag = "8")]
    pub payload: Option<Struct>,
    #[prost(string, optional, tag = "9")]
    pub name: Option<String>,
}

/// `NAlice.NAliceApi.TAdditionalOptions`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct AdditionalOptions {
    #[prost(string, tag = "1")]
    pub oauth_token: String,
    #[prost(string, repeated, tag = "4")]
    pub supported_features: Vec<String>,
}

/// `NAlice.NAliceApi.TRequest` inside `TAliceRequestProto`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct FullAliceRequestBody {
    #[prost(message, optional, tag = "1")]
    pub event: Option<FullAliceEvent>,
    #[prost(message, optional, tag = "3")]
    pub experiments: Option<ExperimentsProto>,
    #[prost(message, optional, tag = "4")]
    pub device_state: Option<DeviceStateFull>,
    #[prost(message, optional, tag = "5")]
    pub additional_options: Option<AdditionalOptions>,
    #[prost(bool, tag = "6")]
    pub voice_session: bool,
}

/// Full `NAlice.NAliceApi.TAliceRequestProto` for `TextInput` / `VoiceInput`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct FullAliceRequest {
    #[prost(message, optional, tag = "1")]
    pub header: Option<AliceRequestHeader>,
    #[prost(message, optional, tag = "2")]
    pub application: Option<Application>,
    #[prost(message, optional, tag = "3")]
    pub request: Option<FullAliceRequestBody>,
    #[prost(string, tag = "18")]
    pub lang: String,
    #[prost(string, tag = "19")]
    pub topic: String,
    #[prost(string, tag = "20")]
    pub format: String,
}

/// Standalone `TClientEvent` supporting full `SynchronizeStateRequest`, `VoiceInput`,
/// `TextInput`, and `Ack`.
#[derive(Clone, PartialEq, prost::Message)]
struct OutClientMessage {
    #[prost(oneof = "out_client_message::Message", tags = "1, 2")]
    message: Option<out_client_message::Message>,
}

mod out_client_message {
    #[derive(Clone, PartialEq, prost::Oneof)]
    pub enum Message {
        #[prost(message, tag = "1")]
        Event(super::OutClientEvent),
        #[prost(message, tag = "2")]
        StreamControl(crate::proto::StreamControl),
    }
}

#[derive(Clone, PartialEq, prost::Message)]
struct OutClientEvent {
    #[prost(message, optional, tag = "1")]
    header: Option<EventHeader>,
    #[prost(oneof = "out_client_event::Event", tags = "2, 3, 5, 9, 10, 11")]
    event: Option<out_client_event::Event>,
}

mod out_client_event {
    #[derive(Clone, PartialEq, prost::Oneof)]
    pub enum Event {
        #[prost(message, boxed, tag = "2")]
        TextInput(Box<super::FullAliceRequest>),
        #[prost(message, boxed, tag = "3")]
        VoiceInput(Box<super::FullAliceRequest>),
        #[prost(message, boxed, tag = "5")]
        SynchronizeStateRequest(Box<super::SynchronizeStateRequestFull>),
        #[prost(message, tag = "9")]
        Ack(super::AckPayload),
        #[prost(message, tag = "10")]
        ContinueRequest(crate::proto::RequestRef),
        #[prost(message, tag = "11")]
        CancelRequest(crate::proto::RequestRef),
    }
}

#[derive(Clone, PartialEq, prost::Message)]
struct AckPayload {
    #[prost(message, optional, tag = "1")]
    header: Option<EventHeader>,
}

pub fn experiments_proto(flags: &[&str]) -> ExperimentsProto {
    ExperimentsProto {
        storage: flags
            .iter()
            .map(|&f| ExperimentEntry {
                key: f.to_owned(),
                value: Some(ExperimentValue { string: "1".into() }),
            })
            .collect(),
    }
}

fn encode_aapi(msg: &OutClientMessage) -> Vec<u8> {
    let mut out = PREFIX.to_vec();
    msg.encode(&mut out)
        .expect("Vec<u8> grows on demand, protobuf encode cannot fail");
    out
}

/// Encodes a complete standalone `SynchronizeStateRequest` AAPI frame.
#[allow(clippy::too_many_arguments)]
pub fn encode_sync_state(
    message_id: &str,
    oauth_token: &str,
    uid: u64,
    api_key: &str,
    identity: &DeviceIdentity,
    lang: &str,
    timezone: &str,
) -> Vec<u8> {
    let mut app = Application::from_identity(identity, lang, timezone);
    app.lang.clear();
    let sync = SynchronizeStateRequestFull {
        oauth_token: oauth_token.to_owned(),
        api_key: api_key.to_owned(),
        application: Some(app),
        supported_features: YANDEXMICRO_SUPPORTED_FEATURES
            .iter()
            .map(|s| (*s).to_owned())
            .collect(),
        experiments: Some(experiments_proto(YANDEXMICRO_EXPERIMENTS)),
        supported_proto_alice_api_events: SUPPORTED_PROTO_ALICE_API_EVENTS.to_vec(),
        user_accounts: vec![SyncUserAccount {
            oauth_token: oauth_token.to_owned(),
            uid: uid.to_string(),
        }],
    };
    encode_aapi(&OutClientMessage {
        message: Some(out_client_message::Message::Event(OutClientEvent {
            header: Some(EventHeader {
                message_id: message_id.to_owned(),
                rt_log_id: Some(message_id.to_owned()),
                ..Default::default()
            }),
            event: Some(out_client_event::Event::SynchronizeStateRequest(Box::new(
                sync,
            ))),
        })),
    })
}

/// Encodes a streaming `VoiceInput` AAPI frame bound to `stream_id`.
#[allow(clippy::too_many_arguments)]
pub fn encode_voice_input(
    message_id: &str,
    request_id: &str,
    stream_id: i64,
    oauth_token: &str,
    identity: &DeviceIdentity,
    device_state: DeviceStateFull,
    lang: &str,
    timezone: &str,
    topic: &str,
) -> Vec<u8> {
    let req = FullAliceRequest {
        header: Some(AliceRequestHeader {
            request_id: Some(request_id.to_owned()),
            prev_req_id: None,
            sequence_number: Some(1),
        }),
        application: Some(Application::from_identity(identity, lang, timezone)),
        request: Some(FullAliceRequestBody {
            event: Some(FullAliceEvent {
                event_type: EVENT_TYPE_VOICE_INPUT,
                text: None,
                payload: None,
                name: None,
            }),
            experiments: Some(experiments_proto(YANDEXMICRO_EXPERIMENTS)),
            device_state: Some(device_state),
            additional_options: Some(AdditionalOptions {
                oauth_token: oauth_token.to_owned(),
                supported_features: YANDEXMICRO_SUPPORTED_FEATURES
                    .iter()
                    .map(|s| (*s).to_owned())
                    .collect(),
            }),
            voice_session: true,
        }),
        lang: lang.to_owned(),
        topic: topic.to_owned(),
        format: "audio/opus".into(),
    };
    encode_aapi(&OutClientMessage {
        message: Some(out_client_message::Message::Event(OutClientEvent {
            header: Some(EventHeader {
                message_id: message_id.to_owned(),
                stream_id: Some(stream_id),
                rt_log_id: Some(request_id.to_owned()),
                ..Default::default()
            }),
            event: Some(out_client_event::Event::VoiceInput(Box::new(req))),
        })),
    })
}

/// Encodes a `TextInput` or `ServerAction` AAPI frame.
#[allow(clippy::too_many_arguments)]
pub fn encode_text_or_action(
    message_id: &str,
    request_id: &str,
    oauth_token: &str,
    identity: &DeviceIdentity,
    device_state: DeviceStateFull,
    lang: &str,
    timezone: &str,
    topic: &str,
    event: FullAliceEvent,
) -> Vec<u8> {
    let voice_session = event.event_type != EVENT_TYPE_SERVER_ACTION;
    let req = FullAliceRequest {
        header: Some(AliceRequestHeader {
            request_id: Some(request_id.to_owned()),
            prev_req_id: None,
            sequence_number: Some(1),
        }),
        application: Some(Application::from_identity(identity, lang, timezone)),
        request: Some(FullAliceRequestBody {
            event: Some(event),
            experiments: Some(experiments_proto(YANDEXMICRO_EXPERIMENTS)),
            device_state: Some(device_state),
            additional_options: Some(AdditionalOptions {
                oauth_token: oauth_token.to_owned(),
                supported_features: YANDEXMICRO_SUPPORTED_FEATURES
                    .iter()
                    .map(|s| (*s).to_owned())
                    .collect(),
            }),
            voice_session,
        }),
        lang: lang.to_owned(),
        topic: topic.to_owned(),
        format: if voice_session {
            "audio/opus".into()
        } else {
            String::new()
        },
    };
    encode_aapi(&OutClientMessage {
        message: Some(out_client_message::Message::Event(OutClientEvent {
            header: Some(EventHeader {
                message_id: message_id.to_owned(),
                rt_log_id: Some(request_id.to_owned()),
                ..Default::default()
            }),
            event: Some(out_client_event::Event::TextInput(Box::new(req))),
        })),
    })
}

pub fn encode_spotter_end(stream_id: i64, message_id: &str) -> Vec<u8> {
    encode_aapi(&OutClientMessage {
        message: Some(out_client_message::Message::StreamControl(StreamControl {
            stream_id,
            message_id: message_id.to_owned(),
            action: Some(stream_control::Action::SpotterEnd(Unit {})),
        })),
    })
}

pub fn encode_stream_close(stream_id: i64, message_id: &str, reason: CloseReason) -> Vec<u8> {
    encode_aapi(&OutClientMessage {
        message: Some(out_client_message::Message::StreamControl(StreamControl {
            stream_id,
            message_id: message_id.to_owned(),
            action: Some(stream_control::Action::Close(Close {
                reason: reason as i32,
            })),
        })),
    })
}

pub fn encode_continue(message_id: &str, request_message_id: &str) -> Vec<u8> {
    encode_aapi(&OutClientMessage {
        message: Some(out_client_message::Message::Event(OutClientEvent {
            header: Some(EventHeader {
                message_id: message_id.to_owned(),
                ..Default::default()
            }),
            event: Some(out_client_event::Event::ContinueRequest(RequestRef {
                request_message_id: request_message_id.to_owned(),
            })),
        })),
    })
}

pub fn encode_cancel(message_id: &str, request_message_id: &str) -> Vec<u8> {
    encode_aapi(&OutClientMessage {
        message: Some(out_client_message::Message::Event(OutClientEvent {
            header: Some(EventHeader {
                message_id: message_id.to_owned(),
                ..Default::default()
            }),
            event: Some(out_client_event::Event::CancelRequest(RequestRef {
                request_message_id: request_message_id.to_owned(),
            })),
        })),
    })
}

pub fn encode_ack(message_id: &str, ref_message_id: &str) -> Vec<u8> {
    encode_aapi(&OutClientMessage {
        message: Some(out_client_message::Message::Event(OutClientEvent {
            header: Some(EventHeader {
                message_id: message_id.to_owned(),
                ..Default::default()
            }),
            event: Some(out_client_event::Event::Ack(AckPayload {
                header: Some(EventHeader {
                    message_id: ref_message_id.to_owned(),
                    ..Default::default()
                }),
            })),
        })),
    })
}

/// Helper to check whether an `Event` in `ClientMessage` decodes cleanly with
/// `stationd`'s minimal `crate::proto::ClientMessage` schema (used by tests).
#[cfg(test)]
fn decode_minimal(frame: &[u8]) -> ClientMessage {
    ClientMessage::decode(frame.strip_prefix(PREFIX.as_slice()).unwrap()).unwrap()
}

/// Builds a `ServerAction` `FullAliceEvent` (e.g. directive callbacks).
pub fn server_action_event(name: &str, payload: Option<Struct>) -> FullAliceEvent {
    FullAliceEvent {
        event_type: EVENT_TYPE_SERVER_ACTION,
        text: None,
        payload,
        name: Some(name.to_owned()),
    }
}

/// Builds a `TextInput` `FullAliceEvent`.
pub fn text_input_event(text: &str) -> FullAliceEvent {
    FullAliceEvent {
        event_type: EVENT_TYPE_TEXT_INPUT,
        text: Some(text.to_owned()),
        payload: None,
        name: None,
    }
}

/// Keep unused import clean when compiled outside tests.
#[allow(dead_code)]
fn _touch_proto(
    _: Option<(
        &AliceEvent,
        &ClientEvent,
        &ClientMessage,
        &C,
        &client_message::Message,
    )>,
) {
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::{ClientFrame, decode_client};

    fn test_identity() -> DeviceIdentity {
        DeviceIdentity {
            device_id: "L00TEST0000001".into(),
            device_type: "yandexmicro".into(),
            manufacturer: "Yandex".into(),
            software_version: "0.369.1.46.4778262442.20261013.297".into(),
            os: "Linux".into(),
            os_version: "1.0".into(),
            app_id: "aliced".into(),
            app_version: "1.0".into(),
            localization: "ru".into(),
            uuid: "0123456789abcdef0123456789abcdef".into(),
            chip_id: None,
        }
    }

    #[test]
    fn sync_state_and_voice_input_match_stationd_wire_schema() {
        let id = test_identity();
        let sync = encode_sync_state(
            "m-sync",
            "oauth-tok",
            42,
            "api-key",
            &id,
            "ru-RU",
            "Europe/Moscow",
        );
        let ClientFrame::Proto(msg) = decode_client(&sync).unwrap() else {
            panic!("expected proto frame");
        };
        let Some(client_message::Message::Event(ev)) = msg.message else {
            panic!("expected event");
        };
        assert_eq!(ev.header.unwrap().message_id, "m-sync");
        assert!(matches!(ev.event, Some(C::SynchronizeStateRequest(_))));

        let voice = encode_voice_input(
            "m-voice",
            "req-1",
            1,
            "oauth-tok",
            &id,
            DeviceStateFull {
                device_id: id.device_id.clone(),
                sound_level: 5,
                ..DeviceStateFull::default()
            },
            "ru-RU",
            "Europe/Moscow",
            "quasar-general",
        );
        let decoded = decode_minimal(&voice);
        let Some(client_message::Message::Event(ev)) = decoded.message else {
            panic!("expected voice event");
        };
        assert_eq!(ev.header.as_ref().unwrap().stream_id, Some(1));
        let Some(C::VoiceInput(req)) = ev.event else {
            panic!("expected VoiceInput");
        };
        assert_eq!(req.header.unwrap().request_id.as_deref(), Some("req-1"));
    }

    #[test]
    fn spotter_end_close_and_ack_decode_cleanly() {
        let se = encode_spotter_end(1, "m-se");
        let ClientFrame::Proto(m) = decode_client(&se).unwrap() else {
            panic!();
        };
        assert!(matches!(
            m.message,
            Some(client_message::Message::StreamControl(StreamControl {
                stream_id: 1,
                action: Some(stream_control::Action::SpotterEnd(_)),
                ..
            }))
        ));

        let ack = encode_ack("m-ack", "s-push");
        let ClientFrame::Proto(m) = decode_client(&ack).unwrap() else {
            panic!();
        };
        assert!(matches!(
            m.message,
            Some(client_message::Message::Event(ClientEvent {
                event: Some(C::Ack(_)),
                ..
            }))
        ));
    }
}
