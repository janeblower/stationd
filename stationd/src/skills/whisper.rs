//! Whisper mode switched by voice: every reply whispers until switched off.

use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::Context;
use serde_json::{Value, json};

pub const TOOL: &str = "whisper_mode";

pub fn definition() -> Value {
    json!({
        "type": "function",
        "function": {
            "name": TOOL,
            "description": "Turn whisper mode on (говори шёпотом) or off (выключи шёпот, \
                говори нормально): all replies are whispered until it is turned off. \
                After it, answer with a few words.",
            "parameters": {
                "type": "object",
                "properties": {"on": {"type": "boolean"}},
                "required": ["on"]
            }
        }
    })
}

pub fn call(mode: &AtomicBool, args: &Value) -> anyhow::Result<Value> {
    let on = args
        .get("on")
        .and_then(Value::as_bool)
        .context("on is required")?;
    mode.store(on, Ordering::Relaxed);
    Ok(json!({ "whisper": on }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_mode_sticks_until_switched_off() {
        let mode = AtomicBool::new(false);
        call(&mode, &json!({"on": true})).unwrap();
        assert!(mode.load(Ordering::Relaxed));
        call(&mode, &json!({"on": false})).unwrap();
        assert!(!mode.load(Ordering::Relaxed));
        assert!(call(&mode, &json!({})).is_err());
    }
}
