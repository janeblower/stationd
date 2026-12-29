//! Native Yandex `DirectiveSequencer`: executes ordered directives from
//! `AliceResponse` / `Push` with `tts_play_placeholder` synchronization and
//! maps them onto `stationd`'s hardware subsystems (volume, player, schedule,
//! ring, bluetooth).

use std::future::Future;
use std::pin::Pin;

use prost::Message;
use prost_types::value::Kind;

use crate::legacy::uniproxy_proto::{
    AlarmSoundSettingsUpdateDirective, AlarmUpdateSoundLevelDirective, AudioSetSpeedLevelDirective,
    NotifyDirective, SetAdjustableEqualizerBandsDirective, SetBlockedDirective,
    SetDoNotDisturbStateDirective, SetFixedEqualizerBandsDirective,
};
use crate::proto::{AlarmAddDirective, Directive, TimerIdDirective, TimerSetDirective};
use stationd_core::legacy::Stream;
use stationd_player::dsp::DspChain;
use stationd_player::legacy::player::RewindMode;

/// Normalized action produced by the sequencer for each Yandex directive.
#[derive(Debug, Clone, PartialEq)]
pub enum DirectiveAction {
    /// Synchronization barrier: wait until the response's TTS audio finishes.
    TtsPlaceholder,
    VolumeSet(u8),
    VolumeDelta(i8),
    VolumeMute(bool),
    AudioPlay {
        directive: Directive,
    },
    AudioStop,
    PlayerPause,
    PlayerContinue,
    PlayerNext,
    PlayerPrevious,
    PlayerRewind {
        mode: RewindMode,
        amount_ms: u64,
    },
    PlaybackSpeed(f64),
    PlayerRepeat(String),
    PlayerShuffle(bool),
    PlayerLike(bool),
    PlayerDislike(bool),
    ClearQueue,
    EqualizerFixed(Vec<f64>),
    TimerSet(TimerSetDirective),
    TimerCancel(String),
    TimerPause(String),
    TimerResume(String),
    AlarmAdd(AlarmAddDirective),
    AlarmCancel(String),
    AlarmStop,
    AlarmSnooze,
    AlarmSetMaxLevel(u8),
    AlarmSetSound {
        server_action: Option<(String, Option<prost_types::Struct>)>,
        max_level: Option<u8>,
    },
    AlarmResetSound,
    ButtonsBlocked(bool),
    /// `set_speech_mode_options_directive` (whisper / normal reply mode).
    SpeechMode {
        whisper: bool,
    },
    /// `invalidate_auto_listen_directive`: cancel pending `should_listen` follow-up.
    InvalidateAutoListen,
    /// `enable_command_phrases_directive` / `disable_command_phrases_directive`.
    CommandPhrasesEnabled(bool),
    /// `alice_block_directive` / `alice_unblock_directive`.
    AliceBlock(bool),
    BluetoothSet(bool),
    /// BlueZ AVRCP MediaPlayer1 command (`Play`, `Pause`, `Next`, `Previous`).
    BluetoothMedia(&'static str),
    DoNotDisturb(bool),
    /// Cloud notifications (`count` unread, `ring`: 0=none, 1=proactive, 2=passive).
    Notify {
        count: usize,
        ring: i32,
    },
    LedAnimation(String),
    /// Stack engine callback (`@@mm_stack_engine_get_next`) queued for track end.
    StackEngineGetNext(Option<prost_types::Struct>),
    /// Server-pushed or deferred `server_action` (e.g. `reminders_on_shoot_semantic_frame`,
    /// `@@mm_semantic_frame`, `@@mm_typed_callback`) sent back to UniProxy.
    ServerAction {
        name: String,
        payload: Option<prost_types::Struct>,
    },
    /// Unhandled or custom directive passed through for logging / extension.
    Unknown {
        name: String,
        directive: Directive,
    },
}

/// Parses a single Yandex `Directive` into a typed [`DirectiveAction`].
pub fn parse_directive(d: &Directive) -> DirectiveAction {
    match d.name.as_str() {
        "tts_play_placeholder" => DirectiveAction::TtsPlaceholder,
        "sound_set_level" => {
            if let Some(level) = payload_u8(d, "new_level") {
                DirectiveAction::VolumeSet(level.min(10))
            } else {
                unknown(d)
            }
        }
        "sound_louder" => DirectiveAction::VolumeDelta(1),
        // Note: Yandex backend literally sends "sound_quiter" (typo in Yandex API).
        "sound_quiter" | "sound_quieter" => DirectiveAction::VolumeDelta(-1),
        "sound_mute" => DirectiveAction::VolumeMute(true),
        "sound_unmute" => DirectiveAction::VolumeMute(false),
        "audio_play" => DirectiveAction::AudioPlay {
            directive: d.clone(),
        },
        "audio_stop" => DirectiveAction::AudioStop,
        "player_pause" => DirectiveAction::PlayerPause,
        "player_continue" | "audio_player_continue_directive" => DirectiveAction::PlayerContinue,
        "player_next_track" | "audio_player_next_directive" => DirectiveAction::PlayerNext,
        "player_previous_track" | "audio_player_previous_directive" => {
            DirectiveAction::PlayerPrevious
        }
        "audio_player_rewind" | "player_rewind" => {
            let mode = match payload_str(d, "type")
                .unwrap_or_default()
                .to_ascii_lowercase()
                .as_str()
            {
                "backward" => RewindMode::Backward,
                "absolute" => RewindMode::Absolute,
                _ => RewindMode::Forward,
            };
            let amount_ms = payload_u64(d, "amount_ms")
                .or_else(|| payload_u64(d, "amount").map(|s| s * 1000))
                .unwrap_or(10_000);
            DirectiveAction::PlayerRewind { mode, amount_ms }
        }
        "audio_set_speed_level_directive" => {
            if !d.payload_raw.is_empty()
                && let Ok(parsed) = AudioSetSpeedLevelDirective::decode(d.payload_raw.as_slice())
                && parsed.speed > 0.0
            {
                return DirectiveAction::PlaybackSpeed(parsed.speed.clamp(0.5, 2.0));
            }
            if let Some(speed) = payload_f64(d, "speed")
                .or_else(|| payload_f64(d, "playback_speed"))
                .filter(|&s| s > 0.0)
            {
                return DirectiveAction::PlaybackSpeed(speed.clamp(0.5, 2.0));
            }
            unknown(d)
        }
        "audio_player_repeat_one_directive" => DirectiveAction::PlayerRepeat("one".into()),
        "audio_player_repeat_all_directive" => DirectiveAction::PlayerRepeat("all".into()),
        "audio_player_unrepeat_directive" => DirectiveAction::PlayerRepeat("none".into()),
        "audio_player_shuffle_directive" => DirectiveAction::PlayerShuffle(true),
        "audio_player_unshuffle_directive" => DirectiveAction::PlayerShuffle(false),
        "audio_player_like_directive" => DirectiveAction::PlayerLike(true),
        "audio_player_unlike_directive" => DirectiveAction::PlayerLike(false),
        "audio_player_dislike_directive" => DirectiveAction::PlayerDislike(true),
        "audio_player_undislike_directive" => DirectiveAction::PlayerDislike(false),
        "clear_queue" => DirectiveAction::ClearQueue,
        "set_fixed_equalizer_bands_directive" => {
            if !d.payload_raw.is_empty()
                && let Ok(parsed) =
                    SetFixedEqualizerBandsDirective::decode(d.payload_raw.as_slice())
            {
                return DirectiveAction::EqualizerFixed(parsed.gains);
            }
            if let Some(gains) = payload_f64_list(d, "gains") {
                return DirectiveAction::EqualizerFixed(gains);
            }
            unknown(d)
        }
        "set_adjustable_equalizer_bands_directive" => {
            if !d.payload_raw.is_empty()
                && let Ok(parsed) =
                    SetAdjustableEqualizerBandsDirective::decode(d.payload_raw.as_slice())
            {
                return DirectiveAction::EqualizerFixed(
                    parsed.bands.into_iter().map(|b| b.gain).collect(),
                );
            }
            if let Some(gains) = payload_band_gains(d) {
                return DirectiveAction::EqualizerFixed(gains);
            }
            unknown(d)
        }
        "timer_set_directive" | "set_timer" => {
            if !d.payload_raw.is_empty()
                && let Ok(parsed) = TimerSetDirective::decode(d.payload_raw.as_slice())
            {
                return DirectiveAction::TimerSet(parsed);
            }
            if let Some(duration) = payload_u32(d, "duration") {
                return DirectiveAction::TimerSet(TimerSetDirective {
                    name: d.name.clone(),
                    timer: Some(crate::proto::TimerDescription {
                        timer_id: payload_str(d, "timer_id")
                            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
                        start_timestamp: payload_u64(d, "timestamp").unwrap_or_default(),
                        duration,
                        remaining: duration,
                        title: payload_str(d, "title").unwrap_or_default(),
                    }),
                });
            }
            unknown(d)
        }
        "timer_cancel_directive" | "cancel_timer" => {
            extract_id(d, "timer_id").map_or_else(|| unknown(d), DirectiveAction::TimerCancel)
        }
        "timer_pause_directive" | "pause_timer" => {
            extract_id(d, "timer_id").map_or_else(|| unknown(d), DirectiveAction::TimerPause)
        }
        "timer_resume_directive" | "resume_timer" => {
            extract_id(d, "timer_id").map_or_else(|| unknown(d), DirectiveAction::TimerResume)
        }
        "alarm_add_directive" => {
            if !d.payload_raw.is_empty()
                && let Ok(parsed) = AlarmAddDirective::decode(d.payload_raw.as_slice())
            {
                DirectiveAction::AlarmAdd(parsed)
            } else {
                unknown(d)
            }
        }
        "alarm_cancel_directive" => {
            extract_id(d, "alarm_id").map_or_else(|| unknown(d), DirectiveAction::AlarmCancel)
        }
        "alarm_stop" | "timer_stop_playing" => DirectiveAction::AlarmStop,
        "alarm_snooze" => DirectiveAction::AlarmSnooze,
        "alarm_set_max_level" => {
            if let Some(level) = payload_u8(d, "new_level") {
                DirectiveAction::AlarmSetMaxLevel(level.clamp(1, 10))
            } else {
                unknown(d)
            }
        }
        "alarm_update_sound_level_directive" => {
            if !d.payload_raw.is_empty()
                && let Ok(parsed) = AlarmUpdateSoundLevelDirective::decode(d.payload_raw.as_slice())
                && let Some(info) = parsed.sound_level_info
                && info.max_level > 0
            {
                return DirectiveAction::AlarmSetMaxLevel(info.max_level.clamp(1, 10) as u8);
            }
            if let Some(level) = payload_u8(d, "max_level").or_else(|| payload_u8(d, "new_level")) {
                return DirectiveAction::AlarmSetMaxLevel(level.clamp(1, 10));
            }
            unknown(d)
        }
        "alarm_sound_settings_update_directive" => {
            if !d.payload_raw.is_empty()
                && let Ok(parsed) =
                    AlarmSoundSettingsUpdateDirective::decode(d.payload_raw.as_slice())
                && let Some(settings) = parsed.settings
            {
                if settings
                    .media_settings
                    .as_ref()
                    .and_then(|m| m.default_sound)
                    .is_some()
                {
                    return DirectiveAction::AlarmResetSound;
                }
                let server_action = settings
                    .media_settings
                    .and_then(|m| m.server_action)
                    .filter(|sa| !sa.name.is_empty())
                    .map(|sa| (sa.name, sa.payload));
                let max_level = settings
                    .sound_level_info
                    .filter(|i| i.max_level > 0)
                    .map(|i| i.max_level.clamp(1, 10) as u8);
                return DirectiveAction::AlarmSetSound {
                    server_action,
                    max_level,
                };
            }
            unknown(d)
        }
        "alarm_set_sound" => {
            let sa = d
                .payload
                .as_ref()
                .and_then(|p| p.fields.get("server_action"))
                .and_then(|v| match v.kind.as_ref() {
                    Some(Kind::StructValue(s)) => {
                        let name = match s.fields.get("name")?.kind.as_ref()? {
                            Kind::StringValue(n) if !n.is_empty() => n.clone(),
                            _ => return None,
                        };
                        let payload =
                            s.fields
                                .get("payload")
                                .and_then(|pv| match pv.kind.as_ref() {
                                    Some(Kind::StructValue(ps)) => Some(ps.clone()),
                                    _ => None,
                                });
                        Some((name, payload))
                    }
                    _ => None,
                });
            DirectiveAction::AlarmSetSound {
                server_action: sa,
                max_level: None,
            }
        }
        "alarm_reset_sound" => DirectiveAction::AlarmResetSound,
        "set_blocked_directive" => {
            if !d.payload_raw.is_empty()
                && let Ok(parsed) = SetBlockedDirective::decode(d.payload_raw.as_slice())
            {
                return DirectiveAction::ButtonsBlocked(parsed.is_blocked);
            }
            if let Some(blocked) =
                payload_bool(d, "is_blocked").or_else(|| payload_bool(d, "blocked"))
            {
                return DirectiveAction::ButtonsBlocked(blocked);
            }
            unknown(d)
        }
        "bluetooth_player_enable" | "start_bluetooth" => DirectiveAction::BluetoothSet(true),
        "bluetooth_player_disable" | "stop_bluetooth" => DirectiveAction::BluetoothSet(false),
        "bluetooth_player_play" | "bluetooth_player_continue" | "bluetooth_player_resume" => {
            DirectiveAction::BluetoothMedia("Play")
        }
        "bluetooth_player_pause" => DirectiveAction::BluetoothMedia("Pause"),
        "bluetooth_player_next" => DirectiveAction::BluetoothMedia("Next"),
        "bluetooth_player_prev" => DirectiveAction::BluetoothMedia("Previous"),
        "do_not_disturb_on" => DirectiveAction::DoNotDisturb(true),
        "do_not_disturb_off" => DirectiveAction::DoNotDisturb(false),
        "set_do_not_disturb_state_directive" | "set_do_not_disturb_directive" => {
            if !d.payload_raw.is_empty()
                && let Ok(parsed) = SetDoNotDisturbStateDirective::decode(d.payload_raw.as_slice())
            {
                return DirectiveAction::DoNotDisturb(parsed.state != 0);
            }
            if let Some(on) = payload_bool(d, "enabled").or_else(|| payload_bool(d, "state")) {
                return DirectiveAction::DoNotDisturb(on);
            }
            unknown(d)
        }
        "notify_directive" | "update_notification_state" => {
            if !d.payload_raw.is_empty()
                && let Ok(parsed) = NotifyDirective::decode(d.payload_raw.as_slice())
            {
                return DirectiveAction::Notify {
                    count: parsed.notifications.len(),
                    ring: parsed.ring,
                };
            }
            let count = d
                .payload
                .as_ref()
                .and_then(|s| s.fields.get("notifications"))
                .and_then(|v| match v.kind.as_ref() {
                    Some(Kind::ListValue(l)) => Some(l.values.len()),
                    _ => None,
                })
                .unwrap_or(0);
            let ring = payload_u32(d, "ring").map_or(1, |r| r as i32);
            DirectiveAction::Notify { count, ring }
        }
        "draw_animation_directive" => {
            let name = payload_str(d, "name").unwrap_or_default();
            DirectiveAction::LedAnimation(name)
        }
        "set_speech_mode_options_directive" => {
            let whisper = payload_bool(d, "is_whisper")
                .or_else(|| payload_bool(d, "whisper"))
                .unwrap_or_else(|| {
                    payload_str(d, "mode").is_some_and(|m| m.eq_ignore_ascii_case("whisper"))
                });
            DirectiveAction::SpeechMode { whisper }
        }
        "invalidate_auto_listen_directive" => DirectiveAction::InvalidateAutoListen,
        "enable_command_phrases_directive" => DirectiveAction::CommandPhrasesEnabled(true),
        "disable_command_phrases_directive" => DirectiveAction::CommandPhrasesEnabled(false),
        "alice_block_directive" => DirectiveAction::AliceBlock(true),
        "alice_unblock_directive" => DirectiveAction::AliceBlock(false),
        "@@mm_stack_engine_get_next" => DirectiveAction::StackEngineGetNext(d.payload.clone()),
        "reminders_on_shoot_semantic_frame" | "@@mm_semantic_frame" | "@@mm_typed_callback" => {
            DirectiveAction::ServerAction {
                name: d.name.clone(),
                payload: d.payload.clone(),
            }
        }
        _ if d.directive_type == "server_action" && !d.name.is_empty() => {
            DirectiveAction::ServerAction {
                name: d.name.clone(),
                payload: d.payload.clone(),
            }
        }
        _ => unknown(d),
    }
}

/// Executes a sequence of directives in order. When `tts_play_placeholder` is
/// reached, `wait_tts` is awaited before executing subsequent directives (so
/// e.g. audio starts AFTER Alice finishes saying "Включаю!").
pub async fn run_sequence<E, T>(directives: &[Directive], mut wait_tts: T, mut execute: E)
where
    T: FnMut() -> Pin<Box<dyn Future<Output = ()> + Send>>,
    E: FnMut(DirectiveAction) -> Pin<Box<dyn Future<Output = ()> + Send>>,
{
    let mut waited_tts = false;
    for d in directives {
        match parse_directive(d) {
            DirectiveAction::TtsPlaceholder => {
                if !waited_tts {
                    waited_tts = true;
                    wait_tts().await;
                }
            }
            action => execute(action).await,
        }
    }
    if !waited_tts {
        wait_tts().await;
    }
}

fn unknown(d: &Directive) -> DirectiveAction {
    DirectiveAction::Unknown {
        name: d.name.clone(),
        directive: d.clone(),
    }
}

fn extract_id(d: &Directive, json_key: &str) -> Option<String> {
    if !d.payload_raw.is_empty()
        && let Ok(parsed) = TimerIdDirective::decode(d.payload_raw.as_slice())
        && !parsed.timer_id.is_empty()
    {
        return Some(parsed.timer_id);
    }
    payload_str(d, json_key)
}

fn payload_str(d: &Directive, key: &str) -> Option<String> {
    match d.payload.as_ref()?.fields.get(key)?.kind.as_ref()? {
        Kind::StringValue(s) => Some(s.clone()),
        _ => None,
    }
}

fn payload_u8(d: &Directive, key: &str) -> Option<u8> {
    match d.payload.as_ref()?.fields.get(key)?.kind.as_ref()? {
        Kind::NumberValue(n) if *n >= 0.0 => Some(n.round().min(255.0) as u8),
        _ => None,
    }
}

fn payload_u32(d: &Directive, key: &str) -> Option<u32> {
    match d.payload.as_ref()?.fields.get(key)?.kind.as_ref()? {
        Kind::NumberValue(n) if *n >= 0.0 => Some(n.round() as u32),
        _ => None,
    }
}

fn payload_u64(d: &Directive, key: &str) -> Option<u64> {
    match d.payload.as_ref()?.fields.get(key)?.kind.as_ref()? {
        Kind::NumberValue(n) if *n >= 0.0 => Some(n.round() as u64),
        _ => None,
    }
}

fn payload_f64(d: &Directive, key: &str) -> Option<f64> {
    match d.payload.as_ref()?.fields.get(key)?.kind.as_ref()? {
        Kind::NumberValue(n) => Some(*n),
        _ => None,
    }
}

fn payload_bool(d: &Directive, key: &str) -> Option<bool> {
    match d.payload.as_ref()?.fields.get(key)?.kind.as_ref()? {
        Kind::BoolValue(b) => Some(*b),
        Kind::NumberValue(n) => Some(*n != 0.0),
        _ => None,
    }
}

fn payload_f64_list(d: &Directive, key: &str) -> Option<Vec<f64>> {
    let Kind::ListValue(list) = d.payload.as_ref()?.fields.get(key)?.kind.as_ref()? else {
        return None;
    };
    let vals: Vec<f64> = list
        .values
        .iter()
        .filter_map(|v| match v.kind.as_ref() {
            Some(Kind::NumberValue(n)) => Some(*n),
            _ => None,
        })
        .collect();
    (!vals.is_empty()).then_some(vals)
}

fn payload_band_gains(d: &Directive) -> Option<Vec<f64>> {
    let Kind::ListValue(list) = d.payload.as_ref()?.fields.get("bands")?.kind.as_ref()? else {
        return None;
    };
    let vals: Vec<f64> = list
        .values
        .iter()
        .filter_map(|v| match v.kind.as_ref() {
            Some(Kind::StructValue(s)) => match s.fields.get("gain")?.kind.as_ref()? {
                Kind::NumberValue(n) => Some(*n),
                _ => None,
            },
            Some(Kind::NumberValue(n)) => Some(*n),
            _ => None,
        })
        .collect();
    (!vals.is_empty()).then_some(vals)
}

/// A field of an `audio_play` directive's `stream`.
pub(crate) fn stream_field<'a>(d: &'a Directive, key: &str) -> Option<&'a Kind> {
    match d.payload.as_ref()?.fields.get("stream")?.kind.as_ref()? {
        Kind::StructValue(s) => s.fields.get(key)?.kind.as_ref(),
        _ => None,
    }
}

/// What an `audio_play` directive plays.
pub(crate) fn stream_of(d: &Directive, title: &str) -> Stream {
    let text = |key| match stream_field(d, key) {
        Some(Kind::StringValue(s)) => s.as_str(),
        _ => "",
    };
    let number = |key| match stream_field(d, key) {
        Some(Kind::NumberValue(n)) if *n > 0.0 => Some(*n),
        _ => None,
    };
    let offset_ms = number("offset_ms").unwrap_or_default() as u64;
    Stream {
        hls: text("format") == "HLS",
        speed: number("playback_speed").unwrap_or(1.0),
        gain_db: gain_db(d),
        ..Stream::new(text("id"), text("url"), title, offset_ms)
    }
}

/// The gain that evens out the loudness `stream.normalization` tells.
fn gain_db(d: &Directive) -> f64 {
    let Some(Kind::StructValue(norm)) = stream_field(d, "normalization") else {
        return 0.0;
    };
    let num = |k: &str| match norm.fields.get(k)?.kind.as_ref()? {
        Kind::NumberValue(n) => Some(*n),
        _ => None,
    };
    match (num("integrated_loudness"), num("true_peak")) {
        (Some(lufs), peak) => DspChain::normalization_db(lufs, peak.unwrap_or(0.0)),
        _ => 0.0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::legacy::test_directives::{
        audio_play_directive, sound_mute_directive, sound_set_level_directive,
        timer_cancel_directive, timer_set_directive,
    };
    use std::sync::{Arc, Mutex};

    fn bare(name: &str) -> Directive {
        Directive {
            directive_type: "client_action".into(),
            name: name.into(),
            analytics_type: name.into(),
            is_led_silent: false,
            payload: None,
            payload_raw: Vec::new(),
        }
    }

    #[test]
    fn parses_volume_timer_and_player_directives() {
        assert_eq!(
            parse_directive(&sound_set_level_directive(7)),
            DirectiveAction::VolumeSet(7)
        );
        assert_eq!(
            parse_directive(&bare("sound_louder")),
            DirectiveAction::VolumeDelta(1)
        );
        assert_eq!(
            parse_directive(&bare("sound_quiter")),
            DirectiveAction::VolumeDelta(-1)
        );
        assert_eq!(
            parse_directive(&sound_mute_directive(true)),
            DirectiveAction::VolumeMute(true)
        );
        assert_eq!(
            parse_directive(&timer_cancel_directive("t-42")),
            DirectiveAction::TimerCancel("t-42".into())
        );
        match parse_directive(&timer_set_directive("t-1", 100, 60, "чай")) {
            DirectiveAction::TimerSet(ts) => {
                assert_eq!(ts.timer.unwrap().duration, 60);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[tokio::test]
    async fn sequencer_honors_tts_play_placeholder_order() {
        let log = Arc::new(Mutex::new(Vec::<String>::new()));
        let directives = vec![
            sound_set_level_directive(6),
            bare("tts_play_placeholder"),
            audio_play_directive("tr-1", "https://example/1.mp3", "Song", 0),
        ];

        let l1 = log.clone();
        let l2 = log.clone();
        run_sequence(
            &directives,
            move || {
                let l = l1.clone();
                Box::pin(async move {
                    l.lock().unwrap().push("TTS_DONE".into());
                })
            },
            move |action| {
                let l = l2.clone();
                Box::pin(async move {
                    match action {
                        DirectiveAction::VolumeSet(v) => l.lock().unwrap().push(format!("VOL:{v}")),
                        DirectiveAction::AudioPlay { .. } => l.lock().unwrap().push("PLAY".into()),
                        other => l.lock().unwrap().push(format!("OTHER:{other:?}")),
                    }
                })
            },
        )
        .await;

        assert_eq!(*log.lock().unwrap(), vec!["VOL:6", "TTS_DONE", "PLAY"]);
    }

    #[test]
    fn a_stream_keeps_its_format_speed_and_loudness() {
        let song = audio_play_directive("s", "https://x/a.m3u8", "", 4_500);
        let hls = stream_of(&song, "Песня");
        assert_eq!(
            hls,
            Stream::new("s", "https://x/a.m3u8", "Песня", 4_500),
            "at its own speed and loudness"
        );
        let payload = serde_json::json!({"stream": {
            "id": "s", "url": "https://x/a", "format": "HLS", "playback_speed": 1.5,
            "normalization": {"integrated_loudness": -8.0, "true_peak": -1.0},
        }});
        let serde_json::Value::Object(payload) = payload else {
            unreachable!()
        };
        let stream = stream_of(
            &Directive {
                payload: Some(crate::proto::json_struct(payload)),
                ..Default::default()
            },
            "",
        );
        assert!(stream.hls && stream.gain_db < 0.0, "{stream:?}");
        assert_eq!((stream.speed, stream.offset_ms), (1.5, 0));
    }

    #[test]
    fn parses_speech_mode_auto_listen_command_phrases_and_block_directives() {
        assert_eq!(
            parse_directive(&bare("invalidate_auto_listen_directive")),
            DirectiveAction::InvalidateAutoListen
        );
        assert_eq!(
            parse_directive(&bare("enable_command_phrases_directive")),
            DirectiveAction::CommandPhrasesEnabled(true)
        );
        assert_eq!(
            parse_directive(&bare("disable_command_phrases_directive")),
            DirectiveAction::CommandPhrasesEnabled(false)
        );
        assert_eq!(
            parse_directive(&bare("alice_block_directive")),
            DirectiveAction::AliceBlock(true)
        );
        assert_eq!(
            parse_directive(&bare("alice_unblock_directive")),
            DirectiveAction::AliceBlock(false)
        );
        let mut fields = std::collections::BTreeMap::new();
        fields.insert(
            "mode".into(),
            prost_types::Value {
                kind: Some(Kind::StringValue("whisper".into())),
            },
        );
        let whisper_dir = Directive {
            name: "set_speech_mode_options_directive".into(),
            payload: Some(prost_types::Struct { fields }),
            ..Default::default()
        };
        assert_eq!(
            parse_directive(&whisper_dir),
            DirectiveAction::SpeechMode { whisper: true }
        );
    }
}
