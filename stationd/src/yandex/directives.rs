//! Native Yandex `DirectiveSequencer`: executes ordered directives from
//! `AliceResponse` / `Push` with `tts_play_placeholder` synchronization and
//! maps them onto `stationd`'s hardware subsystems (volume, player, schedule,
//! ring, bluetooth).

use std::future::Future;
use std::pin::Pin;

use prost::Message;
use prost_types::value::Kind;

use crate::proto::{AlarmAddDirective, Directive, TimerIdDirective, TimerSetDirective};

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
    ClearQueue,
    TimerSet(TimerSetDirective),
    TimerCancel(String),
    TimerPause(String),
    TimerResume(String),
    AlarmAdd(AlarmAddDirective),
    AlarmCancel(String),
    AlarmStop,
    AlarmSnooze,
    BluetoothSet(bool),
    DoNotDisturb(bool),
    LedAnimation(String),
    /// Stack engine callback (`@@mm_stack_engine_get_next`) queued for track end.
    StackEngineGetNext(Option<prost_types::Struct>),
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
        "player_continue" => DirectiveAction::PlayerContinue,
        "player_next_track" => DirectiveAction::PlayerNext,
        "player_previous_track" => DirectiveAction::PlayerPrevious,
        "clear_queue" => DirectiveAction::ClearQueue,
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
        "bluetooth_player_enable" | "start_bluetooth" => DirectiveAction::BluetoothSet(true),
        "bluetooth_player_disable" | "stop_bluetooth" => DirectiveAction::BluetoothSet(false),
        "do_not_disturb_on" => DirectiveAction::DoNotDisturb(true),
        "do_not_disturb_off" => DirectiveAction::DoNotDisturb(false),
        "draw_animation_directive" => {
            let name = payload_str(d, "name").unwrap_or_default();
            DirectiveAction::LedAnimation(name)
        }
        "@@mm_stack_engine_get_next" => DirectiveAction::StackEngineGetNext(d.payload.clone()),
        _ => unknown(d),
    }
}

/// Executes a sequence of directives in order. When `tts_play_placeholder` is
/// reached, `wait_tts` is awaited before executing subsequent directives (so
/// e.g. music starts AFTER Alice finishes saying "Включаю!").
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::{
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
}
