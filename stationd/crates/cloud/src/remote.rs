//! What the app and Home Assistant tell the speaker over the LAN.

use std::sync::Arc;

use serde_json::{Value, json};
use stationd_core::{By, Command, Phase, Rewind, State};
use stationd_helpers::journal::log;

use crate::actions::Callback;
use crate::live::{Asked, Live};

#[derive(Debug, Clone, PartialEq)]
pub enum Remote {
    /// Asks for the state, which every answer has.
    Look,
    Text(String),
    Play,
    Stop,
    Next,
    Previous,
    Rewind(u64),
    StopAlarm,
    Volume(u8),
    Bluetooth(bool),
    Action(Callback),
}

/// `None` for a command nothing here carries out.
pub fn parse(payload: &Value) -> Option<Remote> {
    let text = |key: &str| payload[key].as_str().unwrap_or_default();
    Some(match text("command") {
        "ping" | "update_state" | "updateState" => Remote::Look,
        "sendText" => Remote::Text(text("text").to_owned()),
        "play" => Remote::Play,
        "stop" | "pause" => Remote::Stop,
        "next" => Remote::Next,
        "prev" => Remote::Previous,
        "rewind" => {
            let seconds = payload["position"].as_f64().unwrap_or_default();
            Remote::Rewind((seconds.max(0.0) * 1000.0) as u64)
        }
        "repeat" => Remote::Text(
            match text("mode").to_ascii_lowercase().as_str() {
                "one" => "повтори этот трек",
                "all" => "включи повтор",
                _ => "выключи повтор",
            }
            .into(),
        ),
        "shuffle" => Remote::Text(
            match payload["mode"].as_bool() {
                Some(true) => "перемешай треки",
                _ => "выключи перемешивание",
            }
            .into(),
        ),
        "stopAlarm" => Remote::StopAlarm,
        "enableBluetooth" => Remote::Bluetooth(true),
        "disableBluetooth" => Remote::Bluetooth(false),
        "control" => match text("action").to_ascii_lowercase().as_str() {
            "play" | "resume" => Remote::Play,
            "pause" | "stop" => Remote::Stop,
            "next" => Remote::Next,
            "prev" | "previous" => Remote::Previous,
            _ => return None,
        },
        "setVolume" => {
            let volume = payload["volume"].as_f64()?;
            Remote::Volume((volume.clamp(0.0, 1.0) * 10.0).round() as u8)
        }
        "serverAction" => {
            let action = &payload["serverActionEventPayload"];
            let name = action["name"].as_str().unwrap_or(text("name"));
            if name.is_empty() {
                return None;
            }
            Remote::Action(Callback {
                name: name.to_owned(),
                payload: action["payload"].clone(),
            })
        }
        _ => return None,
    })
}

impl Live {
    /// Waits for nothing: a stop does not stand behind a question.
    pub fn command(self: &Arc<Self>, command: Remote) {
        let state = self.speaker.state();
        let done = match command {
            Remote::Look => return,
            Remote::Text(text) => return self.ask_later(Asked::Text(text)),
            Remote::Action(action) => return self.ask_later(Asked::Action(action)),
            Remote::Stop => {
                self.stop_asking();
                let stopped = self.run(Command::Stop);
                if state.now.is_some_and(|now| now.playing) {
                    self.run(Command::Pause)
                } else {
                    stopped
                }
            }
            Remote::StopAlarm => match state.phase {
                Phase::Ringing { .. } => self.run(Command::Stop),
                _ => return,
            },
            Remote::Play => match state.now {
                Some(now) if !now.playing => self.run(Command::Resume),
                Some(_) => return,
                None => return self.ask_later(Asked::Text("продолжи".into())),
            },
            // For a stream of the cloud's the speaker asks back what is next.
            Remote::Next => self.run(Command::Next),
            Remote::Previous => self.run(Command::Previous),
            Remote::Rewind(ms) => self.run(Command::Rewind(Rewind::To(ms))),
            Remote::Volume(level) => self.run(Command::Volume(level)),
            Remote::Bluetooth(on) => self.run(Command::Bluetooth(on)),
        };
        if let Err(why) = done {
            log(format_args!("glagol: {why}"));
        }
    }
}

/// The speaker as Glagol's clients see it.
pub fn state(state: &State, time_since_voice: u64) -> Value {
    let player = state.now.as_ref().map(|now| {
        let seconds = |ms: u64| ms as f64 / 1000.0;
        json!({
            "id": now.id,
            "title": now.title,
            "subtitle": now.subtitle,
            "duration": seconds(now.duration_ms.unwrap_or_default()),
            "progress": seconds(now.position_ms),
            "hasPause": now.playing,
            "hasPlay": !now.playing,
            "hasNext": now.by == By::Cloud,
            "hasPrev": now.by == By::Cloud,
            "hasProgressBar": now.duration_ms.is_some(),
            "showPlayer": true,
        })
    });
    let volume = if state.muted {
        0.0
    } else {
        f64::from(state.volume) / 10.0
    };
    json!({
        "aliceState": match state.phase {
            Phase::Idle | Phase::Ringing { .. } => "IDLE",
            Phase::Listening => "LISTENING",
            Phase::Thinking => "THINKING",
            Phase::Speaking => "SPEAKING",
        },
        "playing": state.now.as_ref().is_some_and(|now| now.playing),
        "playingAlarm": matches!(state.phase, Phase::Ringing { alarm: true }),
        "volume": volume,
        "playerState": player,
        "timeSinceLastVoiceActivity": time_since_voice,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_are_read_from_json() {
        for (payload, command) in [
            (json!({"command": "ping"}), Some(Remote::Look)),
            (
                json!({"command": "setVolume", "volume": 0.8}),
                Some(Remote::Volume(8)),
            ),
            (
                json!({"command": "rewind", "position": 1.5}),
                Some(Remote::Rewind(1500)),
            ),
            (
                json!({"command": "repeat", "mode": "One"}),
                Some(Remote::Text("повтори этот трек".into())),
            ),
            (
                json!({"command": "serverAction", "serverActionEventPayload":
                       {"name": "a", "payload": {"b": 1}}}),
                Some(Remote::Action(Callback {
                    name: "a".into(),
                    payload: json!({"b": 1}),
                })),
            ),
            (
                json!({"command": "enableBluetooth"}),
                Some(Remote::Bluetooth(true)),
            ),
            (
                json!({"command": "disableBluetooth"}),
                Some(Remote::Bluetooth(false)),
            ),
            (
                json!({"command": "control", "action": "next"}),
                Some(Remote::Next),
            ),
            (json!({"command": "serverAction"}), None),
            (json!({"command": "setAlarm"}), None),
            (Value::Null, None),
        ] {
            assert_eq!(parse(&payload), command, "{payload}");
        }
    }
}
