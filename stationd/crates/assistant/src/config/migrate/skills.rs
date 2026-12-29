//! Connections, switches and settings of the built-in packages.

use std::path::Path;

use serde_json::{Map, Value, json};

use super::package;
use super::{New, entries, list, places, set, unless};

/// Tools of the packages 0.4 came with.
pub(super) const STOCK_TOOLS: [&str; 33] = [
    "set_timer",
    "set_reminder",
    "list_timers",
    "cancel_timer",
    "set_volume",
    "mute_sound",
    "get_volume",
    "pause_timer",
    "resume_timer",
    "set_alarm",
    "play_sound",
    "stop_sound",
    "sleep_timer",
    "whisper_mode",
    "ha_find",
    "ha_state",
    "ha_call",
    "todo_list",
    "todo_add",
    "todo_remove",
    "find_phone",
    "play_music",
    "pause_music",
    "resume_music",
    "stop_music",
    "now_playing",
    "get_news",
    "play_radio",
    "stop_radio",
    "pause_radio",
    "resume_radio",
    "web_search",
    "ask_alice",
];

const PACKAGES: [&str; 7] = [
    "device",
    "home_assistant",
    "music",
    "news",
    "radio",
    "search",
    "weather",
];

/// Domains `ha_call` reached by the skills of `home_assistant`.
const DOMAINS: [(&str, &[&str]); 4] = [
    ("light", &["light"]),
    ("switch", &["switch"]),
    ("scene", &["scene", "script"]),
    ("devices", &["cover", "climate", "media_player", "fan"]),
];

pub(super) fn convert(old: &Value, dir: &Path, old_dir: &Path, new: &mut New) {
    let plugins = match &old["plugins"] {
        Value::Null => from_skills(&old["skills"]),
        plugins => plugins.clone(),
    };
    for id in PACKAGES {
        for (skill, s) in entries(&plugins[id]["skills"]) {
            let on = s["enabled"] != false;
            if on == (skill == "night") {
                new.switch(skill, on);
            }
        }
    }
    let secret = |id: &str| {
        let name = format!("keys/connection-{id}");
        vec![old_dir.join(&name), dir.join(&name)]
    };
    home_assistant(&plugins["home_assistant"], dir, new);
    media(&plugins, new);
    search(&plugins["search"], new);
    let device = &plugins["device"]["skills"];
    for key in ["start", "end", "max_level", "tts_percent"] {
        let value = device["night"]["settings"][key].clone();
        new.integration("night", key, value);
    }
    let sounds = device["sounds"]["settings"]["sounds"].clone();
    new.integration("sounds", "sounds", sounds);
    for (connection, id) in [("yt_resolver", "music/token"), ("tavily", "search/key")] {
        new.keys
            .push((format!("integrations/{id}"), secret(connection)));
    }

    let domains = called_domains(&plugins);
    for (id, plugin) in entries(&plugins).filter(|(id, _)| !PACKAGES.contains(&id.as_str())) {
        package::convert(id, plugin, &domains, &secret, new);
    }
}

fn home_assistant(plugin: &Value, dir: &Path, new: &mut New) {
    let folder = "home_assistant";
    let connection = &plugin["connections"][folder];
    new.integration(folder, "url", connection["base_url"].clone());
    let domains = &plugin["skills"]["devices"]["ha_domains"];
    new.integration(folder, "domains", unless(domains, json!(DOMAINS[3].1)));
    if !connection["token_file"].is_null() {
        let id = format!("integrations/{folder}/token");
        new.keys.push((id, places(dir, &connection["token_file"])));
    }
    let todo = &plugin["skills"]["lists"]["settings"]["todo_entity"];
    let default = json!("todo.shopping_list");
    new.integration(folder, "todo_entity", unless(todo, default));
}

fn media(plugins: &Value, new: &mut New) {
    let music = &plugins["music"]["connections"]["yt_resolver"]["base_url"];
    new.integration("music", "url", music.clone());

    let weather = &plugins["weather"]["connections"]["open_meteo"];
    if weather.is_object() {
        let place = ["name", "latitude", "longitude"].map(|key| (key, weather[key].clone()));
        new.integration("weather", "place", set(place));
    }

    let feeds = json!([
        "https://rssexport.rbc.ru/rbcnews/news/30/full.rss",
        "https://tass.ru/rss/v2.xml",
        "https://ria.ru/export/rss2/archive/index.xml",
    ]);
    let news = &plugins["news"]["connections"]["rss"]["feeds"];
    new.integration("news", "feeds", unless(news, feeds));

    let radio = &plugins["radio"]["connections"]["radio"];
    new.integration("radio", "stations", unless(&radio["stations"], stations()));
    new.integration("radio", "default", radio["default"].clone());
}

/// The stations 0.4 came with.
fn stations() -> Value {
    [
        ("Радио Рекорд", "radiorecord.hostingradio.ru/record"),
        ("Рекорд Рок", "radiorecord.hostingradio.ru/record-rock"),
        ("Максимум", "maximum.hostingradio.ru/maximum"),
        ("Русское радио", "rusradio.hostingradio.ru/rusradio"),
        ("DFM", "dfm.hostingradio.ru/dfm"),
        ("Шансон", "chanson.hostingradio.ru/chanson"),
    ]
    .into_iter()
    .map(|(name, path)| {
        let url = format!("https://hls-01-{path}/112/playlist.m3u8");
        (name.to_owned(), Value::from(url))
    })
    .collect()
}

fn search(plugin: &Value, new: &mut New) {
    let settings = &plugin["skills"]["search"]["settings"];
    let mut sources: Vec<Value> = list(&settings["backends"]).cloned().collect();
    if !sources.is_empty() {
        if !sources.contains(&json!("alice")) {
            sources.push(json!("alice"));
        }
        let default = json!(["tavily", "model", "alice"]);
        new.integration("search", "sources", unless(&json!(sources), default));
    } else if settings["fallback_model"] == "" {
        // An empty name turned the model with search off.
        new.integration("search", "sources", json!(["tavily", "alice"]));
    }
    let model = set([
        ("provider", settings["fallback_provider"].clone()),
        ("model", settings["fallback_model"].clone()),
    ]);
    if model.as_object().is_some_and(|m| m.len() == 2) {
        new.integration("search", "model", model);
    }
}

/// The domains every script reached together, whichever skill had them.
fn called_domains(plugins: &Value) -> Vec<Value> {
    let mut domains: Vec<Value> = Vec::new();
    for (id, default) in DOMAINS {
        let skill = &plugins["home_assistant"]["skills"][id];
        if skill["enabled"] == false {
            continue;
        }
        match skill["ha_domains"].as_array() {
            Some(own) => domains.extend(own.iter().cloned()),
            None => domains.extend(default.iter().map(|d| json!(d))),
        }
    }
    for (_, plugin) in entries(plugins).filter(|(id, _)| !PACKAGES.contains(&id.as_str())) {
        for (_, skill) in entries(&plugin["skills"]) {
            let calls = list(&skill["tools"]).any(|t| t == "ha_call");
            if calls && skill["enabled"] != false {
                domains.extend(list(&skill["ha_domains"]).cloned());
            }
        }
    }
    domains.sort_by_key(ToString::to_string);
    domains.dedup();
    domains
}

/// The section `skills`, older than packages, as packages.
fn from_skills(old: &Value) -> Value {
    let mut plugins = json!({});
    for (skill, plugin, connection) in [
        ("weather", "weather", "open_meteo"),
        ("news", "news", "rss"),
        ("radio", "radio", "radio"),
        ("home_assistant", "home_assistant", "home_assistant"),
    ] {
        if old[skill].is_object() {
            plugins[plugin]["connections"][connection] = old[skill].clone();
        }
    }
    if let Some(domains) = old["home_assistant"]["domains"].as_array() {
        plugins["home_assistant"]["skills"] = ha_skills(domains);
    }
    for skill in list(&old["disabled"]).filter_map(Value::as_str) {
        let plugin = if PACKAGES.contains(&skill) {
            skill
        } else {
            "device"
        };
        plugins[plugin]["skills"][skill]["enabled"] = false.into();
    }
    plugins
}

/// A skill is on when the old list had all of its domains; what no such skill
/// covers goes to `devices`, so that the same ones are reached.
fn ha_skills(domains: &[Value]) -> Value {
    let mut skills = Map::new();
    let mut rest = domains.to_vec();
    for (id, own) in DOMAINS.iter().filter(|(id, _)| *id != "devices") {
        if own.iter().all(|d| domains.contains(&json!(d))) {
            rest.retain(|d| !own.iter().any(|o| d == o));
        } else {
            skills.insert((*id).into(), json!({"enabled": false}));
        }
    }
    let devices = if rest.is_empty() {
        json!({"enabled": false})
    } else {
        json!({"ha_domains": rest})
    };
    skills.insert("devices".into(), devices);
    skills.into()
}
