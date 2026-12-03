//! Speaker volume on the Yandex scale 0–10: the tool definitions, and the
//! level maind last set. The scripts in `builtin/device` change it.

use std::path::Path;

use anyhow::Context;
use serde_json::{Value, json};

/// Where maind keeps the volume it last set.
pub const QUASAR_DATA: &str = "/data/quasar/data";

pub fn definitions() -> Vec<Value> {
    vec![
        json!({
            "type": "function",
            "function": {
                "name": "set_volume",
                "description": "Set the speaker volume, by level or by percent. \
                    минимум = level 1, максимум = level 10, на ноль = level 0, \
                    на половину = 50 percent. A level above 10 is refused: ask again. \
                    After it, answer with one or two words, like «Готово».",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "level": {"type": "integer", "description": "0 to 10"},
                        "percent": {"type": "integer", "description": "0 to 100, if said in percent"}
                    },
                    "required": []
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "mute_sound",
                "description": "Mute (выключи звук) or unmute (включи звук) the speaker.",
                "parameters": {
                    "type": "object",
                    "properties": {"muted": {"type": "boolean"}},
                    "required": ["muted"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "get_volume",
                "description": "The current speaker volume level 0–10 and whether it is muted.",
                "parameters": {"type": "object", "properties": {}, "required": []}
            }
        }),
    ]
}

/// The level 0–10 and whether muted, as maind last set them. maind keeps
/// its own scale 0–20, two steps per Yandex level.
pub fn level_now(data: &Path) -> anyhow::Result<(u8, bool)> {
    let read = |file: &str| {
        let path = data.join(file);
        std::fs::read_to_string(&path)
            .with_context(|| format!("read {}", path.display()))
            .and_then(|s| {
                s.trim()
                    .parse::<u32>()
                    .with_context(|| format!("parse {}", path.display()))
            })
    };
    let platform = read("last_vendor_volume")?;
    let muted = read("is_speaker_muted").unwrap_or(0) != 0;
    Ok((u8::try_from(platform.div_ceil(2)).unwrap_or(u8::MAX), muted))
}
