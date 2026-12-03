//! Whisper mode switched by voice: every reply whispers until switched off,
//! or only the current reply for «скажи шёпотом …».

use serde_json::{Value, json};

const TOOL: &str = "whisper_mode";

pub fn definition() -> Value {
    json!({
        "type": "function",
        "function": {
            "name": TOOL,
            "description": "Turn whisper mode on (говори шёпотом) or off (выключи шёпот, \
                говори нормально): all replies are whispered until it is turned off. \
                After it, answer with a few words. For a one-off «скажи шёпотом …» pass                 once: true, which whispers only this reply and then answer the request.",
            "parameters": {
                "type": "object",
                "properties": {
                    "on": {"type": "boolean"},
                    "once": {"type": "boolean", "description": "Only this reply"}
                },
                "required": ["on"]
            }
        }
    })
}
