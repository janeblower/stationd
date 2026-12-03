//! Whisper mode switched by voice: every reply whispers until switched off,
//! or only the current reply for «скажи шёпотом …».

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

pub fn call(mode: &AtomicBool, once: &AtomicBool, args: &Value) -> anyhow::Result<Value> {
    let on = args
        .get("on")
        .and_then(Value::as_bool)
        .context("on is required")?;
    if on && args.get("once").and_then(Value::as_bool) == Some(true) {
        once.store(true, Ordering::Relaxed);
        return Ok(json!({ "whisper": "this reply" }));
    }
    mode.store(on, Ordering::Relaxed);
    Ok(json!({ "whisper": on }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_mode_sticks_until_switched_off() {
        let (mode, once) = (AtomicBool::new(false), AtomicBool::new(false));
        call(&mode, &once, &json!({"on": true})).unwrap();
        assert!(mode.load(Ordering::Relaxed));
        call(&mode, &once, &json!({"on": false})).unwrap();
        assert!(!mode.load(Ordering::Relaxed));
        assert!(call(&mode, &once, &json!({})).is_err());
        assert!(!once.load(Ordering::Relaxed));
    }

    #[test]
    fn once_whispers_one_reply_without_the_mode() {
        let (mode, once) = (AtomicBool::new(false), AtomicBool::new(false));
        call(&mode, &once, &json!({"on": true, "once": true})).unwrap();
        assert!(once.load(Ordering::Relaxed));
        assert!(!mode.load(Ordering::Relaxed));
    }
}
