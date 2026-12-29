//! What old configs hold, turned into today's on load so that they keep
//! working until they are saved again.

use std::collections::{BTreeMap, BTreeSet};

use serde::Deserialize;
use serde_json::Value;

use stationd_skills::legacy::config::{
    Connection, HA, HomeAssistantConnection, OpenMeteoConnection, Plugin, RadioConnection,
    RssConnection, Skill, builtin_package,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Skills {
    timeout_ms: Option<u64>,
    #[serde(default)]
    disabled: BTreeSet<String>,
    weather: Option<OpenMeteoConnection>,
    home_assistant: Option<HomeAssistant>,
    news: Option<RssConnection>,
    radio: Option<RadioConnection>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HomeAssistant {
    base_url: String,
    token_file: String,
    domains: Option<Vec<String>>,
    cache_s: Option<u64>,
}

/// Skills `disabled` could name, with the plugin each now lives in.
const SWITCHED: [(&str, &str); 6] = [
    ("weather", "weather"),
    ("news", "news"),
    ("radio", "radio"),
    ("timers", "device"),
    ("reminders", "device"),
    ("volume", "device"),
];

/// Drops what a speaker with maind needed.
pub(super) fn forget_maind(config: &mut Value) {
    let drop = |section: Option<&mut Value>, keys: &[&str]| {
        if let Some(Value::Object(section)) = section {
            section.retain(|k, _| !keys.contains(&k.as_str()));
        }
    };
    if let Some(Value::Object(providers)) = config.get_mut("providers") {
        for p in providers.values_mut().filter(|p| p["kind"] == "alice") {
            drop(Some(p), &["url", "addresses", "mark"]);
        }
    }
    drop(config.get_mut("platform"), &["own", "mic_clips_mb"]);
    drop(
        config.get_mut("local_asr"),
        &["log", "min_score", "command_min_score", "wait_ms"],
    );
    drop(Some(config), &["listen", "voice"]);
}

/// Moves an old `skills` section into `tool_timeout_ms` and `plugins`.
pub(super) fn migrate(config: &mut Value) -> Result<(), String> {
    let Some(root) = config.as_object_mut() else {
        return Ok(());
    };
    let Some(old) = root.remove("skills") else {
        return Ok(());
    };
    if root.contains_key("plugins") {
        return Err("skills: the old section and plugins cannot both be set".into());
    }
    let old: Skills = serde_json::from_value(old).map_err(|e| format!("skills: {e}"))?;
    if let Some(name) = old
        .disabled
        .iter()
        .find(|n| !SWITCHED.iter().any(|(s, _)| s == n))
    {
        return Err(format!("skills.disabled: unknown skill {name}"));
    }
    let mut plugins: BTreeMap<String, Plugin> = BTreeMap::new();
    for (skill, id) in SWITCHED.iter().filter(|(s, _)| old.disabled.contains(*s)) {
        let p = plugins.entry((*id).to_owned()).or_default();
        p.skills.insert((*skill).to_owned(), Skill::switched(false));
    }
    let mut connections = vec![
        old.weather
            .map(|w| ("weather", "open_meteo", Connection::OpenMeteo(w))),
        old.news.map(|n| ("news", "rss", Connection::Rss(n))),
        old.radio.map(|r| ("radio", "radio", Connection::Radio(r))),
    ];
    if let Some(ha) = old.home_assistant {
        if let Some(domains) = &ha.domains {
            let p = plugins.entry("home_assistant".into()).or_default();
            p.skills = ha_skills(domains);
        }
        let c = Connection::HomeAssistant(HomeAssistantConnection {
            base_url: ha.base_url,
            token_file: ha.token_file,
            cache_s: ha.cache_s.unwrap_or(30),
        });
        connections.push(Some(("home_assistant", "home_assistant", c)));
    }
    for (id, name, c) in connections.into_iter().flatten() {
        let p = plugins.entry(id.to_owned()).or_default();
        p.connections.insert(name.to_owned(), c);
    }
    if let Some(ms) = old.timeout_ms {
        root.entry("tool_timeout_ms").or_insert(ms.into());
    }
    if !plugins.is_empty() {
        let plugins = serde_json::to_value(plugins).map_err(|e| e.to_string())?;
        root.insert("plugins".into(), plugins);
    }
    Ok(())
}

/// A skill was on when the old list had all of its domains; domains no
/// enabled skill covers go to "devices", so `ha_call` reaches the same ones.
fn ha_skills(domains: &[String]) -> BTreeMap<String, Skill> {
    let has = |d: &&str| domains.iter().any(|x| x == d);
    let ha_skills = builtin_package(HA)
        .into_iter()
        .flat_map(|b| &b.plugin.skills);
    let mut skills = BTreeMap::new();
    let mut covered = BTreeSet::new();
    for (id, s) in ha_skills.clone().filter(|(id, _)| *id != "devices") {
        let domains = s.ha_domains.iter().flatten();
        if domains.clone().all(|d| has(&d.as_str())) {
            covered.extend(domains.map(String::as_str));
        } else {
            skills.insert(id.clone(), Skill::switched(false));
        }
    }
    let rest: Vec<String> = domains
        .iter()
        .filter(|d| !covered.contains(d.as_str()))
        .cloned()
        .collect();
    let devices = ha_skills.clone().find(|(id, _)| *id == "devices");
    let default = devices.is_some_and(|(_, s)| s.ha_domains.as_ref() == Some(&rest));
    if rest.is_empty() {
        skills.insert("devices".into(), Skill::switched(false));
    } else if !default {
        let skill = Skill {
            ha_domains: Some(rest),
            ..Skill::switched(true)
        };
        skills.insert("devices".into(), skill);
    }
    skills
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn migrated(skills: Value) -> Value {
        let mut config = json!({"timezone": "x", "skills": skills});
        migrate(&mut config).unwrap();
        config
    }

    #[test]
    fn old_sections_become_plugins() {
        let c = migrated(json!({
            "timeout_ms": 5000,
            "disabled": ["timers", "news"],
            "weather": {"name": "Москва", "latitude": 55.7, "longitude": 37.6},
            "news": {},
            "radio": {"default": "DFM"},
            "home_assistant": {"base_url": "https://ha", "token_file": "keys/ha"}
        }));
        assert!(c.get("skills").is_none());
        assert_eq!(c["tool_timeout_ms"], 5000);
        let p = &c["plugins"];
        assert_eq!(
            p["weather"]["connections"]["open_meteo"]["type"],
            "open_meteo"
        );
        assert_eq!(p["weather"]["connections"]["open_meteo"]["name"], "Москва");
        assert!(
            p["news"]["connections"]["rss"]["feeds"]
                .as_array()
                .unwrap()
                .len()
                >= 2
        );
        assert_eq!(p["news"]["skills"]["news"]["enabled"], false);
        assert_eq!(p["radio"]["connections"]["radio"]["default"], "DFM");
        assert_eq!(p["device"]["skills"]["timers"]["enabled"], false);
        assert!(p["device"]["skills"].get("volume").is_none());
        let ha = &p["home_assistant"];
        assert_eq!(ha["connections"]["home_assistant"]["cache_s"], 30);
        assert!(
            ha.get("skills").is_none(),
            "default domains keep every skill on"
        );
    }

    #[test]
    fn ha_domains_map_onto_skills() {
        let skills = |domains: Value| {
            migrated(json!({"home_assistant":
                {"base_url": "https://ha", "token_file": "t", "domains": domains}}))
                ["plugins"]["home_assistant"]["skills"]
                .clone()
        };
        assert_eq!(
            skills(json!(["light", "switch"])),
            json!({"scene": {"enabled": false}, "devices": {"enabled": false}})
        );
        assert_eq!(
            skills(json!(["light", "scene", "cover"])),
            json!({"switch": {"enabled": false}, "scene": {"enabled": false},
                   "devices": {"enabled": true, "ha_domains": ["scene", "cover"]}})
        );
    }

    #[test]
    fn unknown_names_and_fields_are_errors() {
        let mut c = json!({"skills": {"disabled": ["alarm"]}});
        assert!(migrate(&mut c).unwrap_err().contains("alarm"));
        let mut c = json!({"skills": {"wether": {}}});
        assert!(migrate(&mut c).unwrap_err().contains("wether"));
        let mut c = json!({"skills": {}, "plugins": {}});
        assert!(migrate(&mut c).unwrap_err().contains("both"));
    }

    #[test]
    fn a_config_of_a_speaker_with_maind_loses_its_keys() {
        let mut c = json!({
            "listen": "x", "timezone": "UTC", "voice": {"mode": "own"},
            "platform": {"own": true, "wifi_country": "RU"},
            "local_asr": {"log": "l", "min_score": -1, "golos_min_score": -2,
                          "command_min_score": -1, "wait_ms": 1},
            "providers": {"a": {"kind": "alice", "url": "u", "addresses": [], "mark": 1,
                                "enabled": true},
                          "v": {"kind": "websocket", "url": "ws://h"}},
        });
        forget_maind(&mut c);
        let left = json!({
            "timezone": "UTC", "platform": {"wifi_country": "RU"},
            "local_asr": {"golos_min_score": -2},
            "providers": {"a": {"kind": "alice", "enabled": true},
                          "v": {"kind": "websocket", "url": "ws://h"}},
        });
        assert_eq!(c, left);
    }

    #[test]
    fn configs_without_skills_are_untouched() {
        let mut c = json!({"timezone": "x"});
        migrate(&mut c).unwrap();
        assert_eq!(c, json!({"timezone": "x"}));
        assert!(migrated(json!({})).get("plugins").is_none());
    }
}
