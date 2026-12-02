//! Internet radio played by the speaker's own audio player.

use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use crate::device::{audio_play_directive, audio_stop_directive};
use crate::schedule::Schedule;

pub type Stations = BTreeMap<String, String>;

pub fn definitions(stations: &Stations) -> Vec<Value> {
    let names: Vec<&String> = stations.keys().collect();
    vec![
        json!({
            "type": "function",
            "function": {
                "name": "play_radio",
                "description": "Play an internet radio station on the speaker. Without a station, plays the first one.",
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

pub fn is_tool(name: &str) -> bool {
    matches!(name, "play_radio" | "stop_radio")
}

pub fn call(
    schedule: &Schedule,
    stations: &Stations,
    name: &str,
    args: &Value,
) -> anyhow::Result<Value> {
    if name == "stop_radio" {
        schedule.send(vec![audio_stop_directive()])?;
        return Ok(json!({"stopped": true}));
    }
    let asked = args
        .get("station")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let Some((station, url)) = find(stations, asked) else {
        let names: Vec<&String> = stations.keys().collect();
        anyhow::bail!("no station {asked:?}; known: {names:?}");
    };
    // A fresh stream id: a repeated one makes the player resume, not restart.
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    let id = format!("stationd-radio-{millis}");
    schedule.send(vec![audio_play_directive(&id, url, station)])?;
    Ok(json!({"playing": station}))
}

/// The station named `asked`, exactly or in part; the first one if unnamed.
fn find<'a>(stations: &'a Stations, asked: &str) -> Option<(&'a str, &'a str)> {
    let norm = |s: &str| s.trim().to_lowercase().replace('ё', "е");
    let asked = norm(asked);
    let named = |exact: bool| {
        stations.iter().find(|(name, _)| {
            let name = norm(name);
            name == asked || (!exact && (name.contains(&asked) || asked.contains(&name)))
        })
    };
    named(true)
        .or_else(|| named(false))
        .map(|(name, url)| (name.as_str(), url.as_str()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stations() -> Stations {
        [("Радио Рекорд", "r"), ("Рекорд Рок", "rr"), ("Шансон", "s")]
            .map(|(n, u)| (n.to_owned(), u.to_owned()))
            .into()
    }

    #[test]
    fn finds_stations_by_any_spelling() {
        let s = stations();
        assert_eq!(find(&s, "рекорд рок"), Some(("Рекорд Рок", "rr")));
        assert_eq!(find(&s, "Рекорд"), Some(("Радио Рекорд", "r")));
        assert_eq!(find(&s, "радио шансон"), Some(("Шансон", "s")));
        assert_eq!(find(&s, ""), Some(("Радио Рекорд", "r")));
        assert_eq!(find(&s, "Европа Плюс"), None);
    }

    #[test]
    fn unknown_station_lists_the_known_ones() {
        let schedule = Schedule::load(None, jiff::tz::TimeZone::UTC).unwrap();
        let err = call(
            &schedule,
            &stations(),
            "play_radio",
            &json!({"station": "Европа"}),
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("Шансон"), "{err}");
    }

    #[test]
    fn disconnected_speaker_is_an_error() {
        let schedule = Schedule::load(None, jiff::tz::TimeZone::UTC).unwrap();
        assert!(call(&schedule, &stations(), "stop_radio", &json!({})).is_err());
    }
}
