//! Speaker volume on the Yandex scale 0–10, set by the speaker's own volume
//! capability.

use std::path::Path;

use anyhow::{Context, bail};
use serde_json::{Value, json};

use crate::device::{sound_mute_directive, sound_set_level_directive};
use crate::schedule::Schedule;

/// Where maind keeps the volume it last set.
pub const QUASAR_DATA: &str = "/data/quasar/data";
const MAX_LEVEL: i64 = 10;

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

pub fn is_tool(name: &str) -> bool {
    matches!(name, "set_volume" | "mute_sound" | "get_volume")
}

pub fn call(schedule: &Schedule, data: &Path, name: &str, args: &Value) -> anyhow::Result<Value> {
    match name {
        "set_volume" => {
            let level = level(args)?;
            schedule.send(vec![sound_set_level_directive(level)])?;
            Ok(json!({ "level": level }))
        }
        "mute_sound" => {
            let muted = args
                .get("muted")
                .and_then(Value::as_bool)
                .context("muted is required")?;
            schedule.send(vec![sound_mute_directive(muted)])?;
            Ok(json!({ "muted": muted }))
        }
        "get_volume" => current(data),
        _ => bail!("no such tool: {name}"),
    }
}

fn level(args: &Value) -> anyhow::Result<u8> {
    let level = match (args.get("level"), args.get("percent")) {
        (_, Some(percent)) => {
            let percent = percent.as_i64().context("percent is a whole number")?;
            if !(0..=100).contains(&percent) {
                bail!("{percent} percent is not 0 to 100; ask the user again");
            }
            (percent + 5) / 10
        }
        (Some(level), None) => level.as_i64().context("level is a whole number")?,
        (None, None) => bail!("give a level or a percent"),
    };
    if !(0..=MAX_LEVEL).contains(&level) {
        bail!("volume goes from 0 to {MAX_LEVEL}, not {level}; ask the user again");
    }
    u8::try_from(level).context("level out of range")
}

fn current(data: &Path) -> anyhow::Result<Value> {
    let (level, muted) = level_now(data)?;
    Ok(json!({ "level": level, "muted": muted }))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn level_takes_levels_and_rounds_percent() {
        assert_eq!(level(&json!({"level": 7})).unwrap(), 7);
        assert_eq!(level(&json!({"level": 0})).unwrap(), 0);
        assert_eq!(level(&json!({"percent": 30})).unwrap(), 3);
        assert_eq!(level(&json!({"percent": 50})).unwrap(), 5);
        assert_eq!(level(&json!({"percent": 45})).unwrap(), 5);
        assert_eq!(level(&json!({"percent": 100})).unwrap(), 10);
    }

    #[test]
    fn level_above_ten_is_refused_so_the_model_asks_again() {
        let err = level(&json!({"level": 15})).unwrap_err().to_string();
        assert!(err.contains("ask the user again"), "{err}");
        assert!(level(&json!({"level": -1})).is_err());
        assert!(level(&json!({"percent": 150})).is_err());
        assert!(level(&json!({})).is_err());
    }

    #[test]
    fn set_volume_pushes_the_level() {
        let schedule = Schedule::load(None, jiff::tz::TimeZone::UTC).unwrap();
        let mut rx = schedule.subscribe();
        let out = call(
            &schedule,
            Path::new("."),
            "set_volume",
            &json!({"level": 4}),
        )
        .unwrap();
        assert_eq!(out["level"], 4);
        assert_eq!(rx.try_recv().unwrap()[0].name, "sound_set_level");
        call(
            &schedule,
            Path::new("."),
            "mute_sound",
            &json!({"muted": false}),
        )
        .unwrap();
        assert_eq!(rx.try_recv().unwrap()[0].name, "sound_unmute");
    }

    #[test]
    fn current_volume_is_read_from_maind_files() {
        let dir = std::env::temp_dir().join(format!("stationd-vol-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        assert!(current(&dir).is_err());
        std::fs::write(dir.join("last_vendor_volume"), "12\n").unwrap();
        std::fs::write(dir.join("is_speaker_muted"), "1").unwrap();
        assert_eq!(current(&dir).unwrap(), json!({"level": 6, "muted": true}));
        std::fs::write(dir.join("last_vendor_volume"), "1").unwrap();
        assert_eq!(current(&dir).unwrap()["level"], 1);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
