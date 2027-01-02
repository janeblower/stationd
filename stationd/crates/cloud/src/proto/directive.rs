//! Directives: `TDirective` and the typed ones inside it.

use prost_types::Struct;

/// The payload is either a `Struct` or a typed directive in bytes.
#[derive(Clone, PartialEq, prost::Message)]
pub struct Directive {
    #[prost(string, tag = "1")]
    pub kind: String,
    #[prost(string, tag = "2")]
    pub name: String,
    #[prost(message, optional, tag = "5")]
    pub payload: Option<Struct>,
    #[prost(bytes = "vec", tag = "15")]
    pub payload_raw: Vec<u8>,
}

/// `TTimerSetDirective`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct TimerSet {
    #[prost(message, optional, tag = "2")]
    pub timer: Option<TimerDescription>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct TimerDescription {
    #[prost(string, tag = "1")]
    pub timer_id: String,
    #[prost(uint32, tag = "3")]
    pub duration: u32,
    #[prost(uint32, tag = "4")]
    pub remaining: u32,
    #[prost(string, tag = "10")]
    pub title: String,
}

/// `TTimerCancelDirective`, `TTimerPauseDirective`, `TTimerResumeDirective`,
/// `TAlarmCancelDirective` and `TAlarmSnoozeDirective`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct EntryRef {
    #[prost(string, tag = "2")]
    pub id: String,
    /// Of a snooze only, in seconds.
    #[prost(uint32, tag = "3")]
    pub duration: u32,
}

/// `TAlarmAddDirective`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct AlarmAdd {
    #[prost(message, optional, tag = "2")]
    pub alarm: Option<Alarm>,
}

/// `TAlarmUpdateDirective`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct AlarmUpdate {
    #[prost(message, repeated, tag = "2")]
    pub alarms: Vec<Alarm>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct Alarm {
    #[prost(string, tag = "1")]
    pub alarm_id: String,
    #[prost(message, optional, tag = "2")]
    pub local_time: Option<AlarmTime>,
    #[prost(message, repeated, tag = "5")]
    pub activation_days: Vec<ActivationDay>,
    #[prost(string, tag = "10")]
    pub title: String,
}

#[derive(Clone, Copy, PartialEq, Eq, prost::Message)]
pub struct AlarmTime {
    #[prost(uint32, tag = "1")]
    pub hours: u32,
    #[prost(uint32, tag = "2")]
    pub minutes: u32,
}

/// A weekday (1 = Monday) or one date.
#[derive(Clone, Copy, PartialEq, Eq, prost::Message)]
pub struct ActivationDay {
    #[prost(oneof = "Day", tags = "1, 2")]
    pub day: Option<Day>,
}

#[derive(Clone, Copy, PartialEq, Eq, prost::Oneof)]
pub enum Day {
    #[prost(int32, tag = "1")]
    Weekday(i32),
    #[prost(message, tag = "2")]
    Date(AlarmDate),
}

#[derive(Clone, Copy, PartialEq, Eq, prost::Message)]
pub struct AlarmDate {
    #[prost(uint32, tag = "1")]
    pub year: u32,
    #[prost(uint32, tag = "2")]
    pub month: u32,
    #[prost(uint32, tag = "3")]
    pub day: u32,
}

/// `TAlarmSoundSettingsUpdateDirective`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct AlarmSoundUpdate {
    #[prost(message, optional, tag = "2")]
    pub settings: Option<AlarmSound>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct AlarmSound {
    #[prost(message, optional, tag = "1")]
    pub level: Option<SoundLevel>,
    #[prost(message, optional, tag = "2")]
    pub media: Option<AlarmMedia>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct AlarmMedia {
    #[prost(message, optional, tag = "2")]
    pub server_action: Option<ServerAction>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct ServerAction {
    #[prost(string, tag = "1")]
    pub name: String,
    #[prost(message, optional, tag = "2")]
    pub payload: Option<Struct>,
}

/// `TAlarmUpdateSoundLevelDirective`.
#[derive(Clone, Copy, PartialEq, Eq, prost::Message)]
pub struct AlarmLevelUpdate {
    #[prost(message, optional, tag = "2")]
    pub level: Option<SoundLevel>,
}

#[derive(Clone, Copy, PartialEq, Eq, prost::Message)]
pub struct SoundLevel {
    #[prost(uint32, tag = "2")]
    pub max: u32,
}

/// `TSetBlockedDirective`.
#[derive(Clone, Copy, PartialEq, Eq, prost::Message)]
pub struct SetBlocked {
    #[prost(bool, tag = "1")]
    pub blocked: bool,
}

/// `TAudioSetSpeedLevelDirective`.
#[derive(Clone, Copy, PartialEq, prost::Message)]
pub struct SetSpeed {
    #[prost(double, tag = "1")]
    pub speed: f64,
}

/// `TSetFixedEqualizerBandsDirective`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct FixedBands {
    #[prost(double, repeated, tag = "1")]
    pub gains: Vec<f64>,
}

/// `TSetAdjustableEqualizerBandsDirective`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct AdjustableBands {
    #[prost(message, repeated, tag = "1")]
    pub bands: Vec<Band>,
}

#[derive(Clone, Copy, PartialEq, prost::Message)]
pub struct Band {
    #[prost(double, tag = "2")]
    pub gain: f64,
}

/// `TSetDoNotDisturbStateDirective`.
#[derive(Clone, Copy, PartialEq, Eq, prost::Message)]
pub struct SetQuiet {
    /// 1 forces it off, 2 on, 0 leaves it to the schedule.
    #[prost(int32, tag = "1")]
    pub force: i32,
}

/// `TNotifyDirective`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct Notify {
    #[prost(message, repeated, tag = "2")]
    pub notifications: Vec<Notification>,
    /// 0 is without a sound.
    #[prost(int32, tag = "3")]
    pub ring: i32,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct Notification {
    #[prost(string, tag = "1")]
    pub id: String,
}

/// `TSetTimezoneDirective`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct SetTimezone {
    #[prost(message, optional, tag = "1")]
    pub timezone: Option<Timezone>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct Timezone {
    #[prost(string, tag = "1")]
    pub name: String,
}
