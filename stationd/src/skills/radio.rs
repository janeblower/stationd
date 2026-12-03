//! Internet radio played by the speaker's own audio player: the tool
//! definitions and what the scripts in `builtin/radio` read.

use serde_json::{Value, json};

use crate::config::RadioConnection;

pub fn definitions(radio: &RadioConnection) -> Vec<Value> {
    let names: Vec<&String> = radio.stations.keys().collect();
    let description = format!(
        "Play an internet radio station on the speaker. Without a station, plays {}.",
        radio.default_station().unwrap_or_default()
    );
    vec![
        json!({
            "type": "function",
            "function": {
                "name": "play_radio",
                "description": description,
                "parameters": {
                    "type": "object",
                    "properties": {"station": {"type": "string", "enum": names}},
                    "required": []
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "stop_radio",
                "description": "Stop the radio or other music playing on the speaker.",
                "parameters": {"type": "object", "properties": {}, "required": []}
            }
        }),
    ]
}

/// What the scripts read of the connection: the stations and the one
/// played when none is named.
pub fn view(radio: &RadioConnection) -> Value {
    json!({"stations": radio.stations, "default": radio.default_station()})
}
