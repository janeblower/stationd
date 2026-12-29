//! Providers, the chains and the router.

use std::collections::BTreeMap;
use std::path::Path;

use reqwest::Url;
use serde_json::{Value, json};
use stationd_providers::{PRESETS, Preset, Proto, Wire, preset};

use super::super::ALICE;
use super::super::check::is_word;
use super::{New, entries, list, places, set, unless};

/// Of the helpers on the speaker itself, which are asked without a config.
const LOCAL_PORTS: std::ops::RangeInclusive<u16> = 2700..=2702;

/// Decision models that are asked when none are named.
const DECIDING: [(&str, &str); 3] = [
    ("openrouter", "perplexity/pplx-decider-flash-v1.3:free"),
    ("commandcode", "typesafe/jev"),
    ("openrouter", "typesafe/jev-1.14"),
];

/// The default rules of 0.4 that name no tool: the folders have them now.
const OLD_RULES: [&str; 10] = [
    r"^(поставь |заведи |установи )?(таймер|будильник)|^(разбуди|напомни)",
    r"^(сделай )?(громче|тише)|^громкость",
    r"^(включи|выключи|зажги|погаси) (свет|лампу|люстру|торшер|ночник)",
    r"^(какая )?погода|^что с погодой",
    r"^(добавь|запиши|внеси|убери|удали|вычеркни) .*списо?к|^(что (у меня )?в списке|прочитай список)",
    r"^(найди|позвони на|где) (мой )?телефон",
    r"^(расскажи |какие |свежие |главные )?(последние |свежие |главные )?новости|^что нового",
    r"^(сколько (сейчас )?времени|сколько время|который (сейчас )?час|какое сегодня число|какой сегодня день)",
    r"^(найди|поищи|посмотри|глянь|узнай)( мне)?,? (в интернете|в сети|в гугле|в яндексе)|^(погугли|загугли)|что (пишут|говорят) (в интернете|в сети)",
    r"^(спроси|узнай|уточни)( у)? алис",
];

/// The routes of 0.4 that go on under their names.
const ROUTES: [&str; 9] = [
    "home", "lists", "phone", "music", "search", "alice", "weather", "news", "chat",
];

/// What the route `device` of 0.4 is now.
const DEVICE: [&str; 3] = ["timers", "volume", "whisper"];

/// The provider of today by its old name; `None` for one that is gone.
type Names = BTreeMap<String, Option<String>>;

pub(super) fn convert(old: &Value, dir: &Path, new: &mut New) {
    let names = providers(old, dir, new);
    let models = chain(&old["llm"], &names, |r, id| model(r, id, new));
    let hearing = chain(&old["stt"], &names, |r, id| {
        set([
            ("provider", id.into()),
            ("model", r["model"].clone()),
            ("language", r["language"].clone()),
            ("timeout_ms", unless(&r["timeout_ms"], json!(4000))),
        ])
    });
    let (voices, alices_voice) = voices(old, &names);
    router(&old["router"], &names, new);
    let alice = set([
        ("enabled", alice_enabled(old, &models)),
        ("voice", alices_voice),
    ]);
    for (key, value) in [
        ("models", json!(models)),
        ("hearing", json!(hearing)),
        ("voices", json!(voices)),
        ("alice", alice),
    ] {
        new.config.insert(key.into(), value);
    }
}

fn providers(old: &Value, dir: &Path, new: &mut New) -> Names {
    let mut names = Names::new();
    for (name, p) in entries(&old["providers"]) {
        let kind = p["kind"].as_str().unwrap_or("openai");
        if kind == ALICE {
            names.insert(name.clone(), (p["enabled"] == true).then(|| ALICE.into()));
            continue;
        }
        let Some((preset, url)) = service(kind, p) else {
            if !is_local(p) {
                new.lost.push(format!("сервис речи «{name}» ({kind})"));
            }
            names.insert(name.clone(), None);
            continue;
        };
        let id = free_id(name, &names);
        let preset = if preset == id { "" } else { preset };
        let provider = set([("preset", preset.into()), ("url", url.into())]);
        new.config["providers"][&id] = provider;
        if kind == "openai" {
            let key = format!("providers/{id}");
            new.keys.push((key, places(dir, &p["key_file"])));
        }
        names.insert(name.clone(), Some(id));
    }
    names
}

/// The preset of an old provider and its address where the preset has another.
fn service(kind: &str, p: &Value) -> Option<(&'static str, Option<String>)> {
    let url = |key: &str| {
        let url = p[key].as_str().unwrap_or_default().trim();
        url.trim_end_matches('/').to_owned()
    };
    match kind {
        "openai" => {
            let url = url("base_url");
            let known = PRESETS.iter().find(|preset| same_host(preset, &url));
            Some(match known {
                Some(preset) => (preset.id, (preset.url != Some(&url)).then_some(url)),
                None => ("openai-compatible", Some(url)),
            })
        }
        "wyoming" => Some(("wyoming", Some(url("address")))),
        "home_assistant" => Some(("home_assistant", None)),
        "websocket" if !is_local(p) && *p.get("protocol").unwrap_or(&json!("vosk")) == "vosk" => {
            Some(("vosk", Some(url("url"))))
        }
        _ => None,
    }
}

fn same_host(preset: &Preset, url: &str) -> bool {
    let host = |url: &str| Url::parse(url).ok()?.host_str().map(str::to_owned);
    preset
        .url
        .and_then(host)
        .is_some_and(|h| host(url) == Some(h))
}

fn is_local(p: &Value) -> bool {
    let url = p["url"].as_str().and_then(|u| Url::parse(u).ok());
    url.is_some_and(|url| {
        matches!(url.host_str(), Some("127.0.0.1" | "localhost"))
            && url.port().is_some_and(|port| LOCAL_PORTS.contains(&port))
    })
}

/// `name` as an id of today that no other provider has.
fn free_id(name: &str, taken: &Names) -> String {
    let mut id: String = name
        .to_lowercase()
        .chars()
        .map(|c| if is_word(&c.to_string()) { c } else { '-' })
        .take(28)
        .collect();
    let used = |id: &str| id == ALICE || taken.values().flatten().any(|t| t == id);
    if id.is_empty() || used(&id) {
        let free = (2..).map(|n| format!("{id}-{n}")).find(|id| !used(id));
        id = free.unwrap_or(id);
    }
    id
}

/// The routes of a stage without those whose provider is gone. Alice comes
/// last by herself.
fn chain(routes: &Value, names: &Names, mut each: impl FnMut(&Value, &str) -> Value) -> Vec<Value> {
    let mut chain: Vec<Value> = list(routes)
        .filter_map(|r| {
            let id = names.get(r["provider"].as_str()?)?.as_deref()?;
            Some(each(r, id))
        })
        .collect();
    while chain.last().is_some_and(|r| r["provider"] == ALICE) {
        chain.pop();
    }
    chain
}

fn model(r: &Value, id: &str, new: &New) -> Value {
    let mut extra = r["extra"].as_object().cloned().unwrap_or_default();
    if !r["temperature"].is_null() {
        extra.insert("temperature".into(), r["temperature"].clone());
    }
    let api = r["api"].as_str().unwrap_or("chat");
    let named = new.config["providers"][id]["preset"].as_str().unwrap_or(id);
    let chats = preset(named).is_none_or(|p| p.proto == Proto::Http(Wire::Chat));
    let wire = if api == "chat" && chats { "" } else { api };
    let extra = if extra.is_empty() {
        Value::Null
    } else {
        extra.into()
    };
    set([
        ("provider", id.into()),
        ("model", r["model"].clone()),
        ("wire", wire.into()),
        ("extra", extra),
        ("timeout_ms", unless(&r["timeout_ms"], json!(6000))),
    ])
}

/// The voices, the one the policy named or began with first; and Alice's.
fn voices(old: &Value, names: &Names) -> (Vec<Value>, Value) {
    let policy = &old["voice_policy"];
    let pool = list(&policy["pool"]).chain(list(&policy["days"])).next();
    let first = policy["voice"].as_str().or(pool.and_then(Value::as_str));
    let is_first = |r: &Value| first.is_some() && r["name"].as_str() == first;
    let mut routes: Vec<Value> = list(&old["tts"]).cloned().collect();
    routes.sort_by_key(|r| !is_first(r));

    let is_alice = |r: &&Value| {
        let name = r["provider"].as_str().unwrap_or_default();
        names
            .get(name)
            .is_some_and(|id| id.as_deref() == Some(ALICE))
    };
    let alices = routes.iter().find(is_alice);
    let alices = alices.map_or(Value::Null, |r| r["voice"].clone());
    let chain = chain(&json!(routes), names, |r, id| {
        let whispers = |name: &str| name.starts_with("whisper") && !is_first(r);
        let whisper = r["name"].as_str().is_some_and(whispers);
        set([
            ("provider", id.into()),
            ("model", r["model"].clone()),
            ("voice", r["voice"].clone()),
            ("name", r["name"].clone()),
            ("language", r["language"].clone()),
            ("rate", unless(&r["pcm_rate"], json!(24000))),
            ("speed", r["speed"].clone()),
            ("instructions", r["instructions"].clone()),
            ("prefix", r["prefix"].clone()),
            ("whisper", whisper.then_some(true).into()),
            ("timeout_ms", unless(&r["timeout_ms"], json!(4000))),
        ])
    });
    (chain, alices)
}

/// She was off on purpose, and others answer.
fn alice_enabled(old: &Value, models: &[Value]) -> Value {
    let off =
        entries(&old["providers"]).any(|(_, p)| p["kind"] == ALICE && p["enabled"] == json!(false));
    if off && !models.is_empty() && old["yandex"]["enabled"] != true {
        json!(false)
    } else {
        Value::Null
    }
}

fn router(old: &Value, names: &Names, new: &mut New) {
    if !old.is_object() {
        return;
    }
    let mut lost = Vec::new();
    let mut alice_first = Vec::new();
    for (name, route) in entries(&old["routes"]) {
        let now = routes_now(name);
        if now.is_empty() {
            lost.push(format!("маршрут «{name}»"));
        } else if route["alice_first"] == true {
            alice_first.extend(now);
        }
    }
    let rules: Vec<Value> = list(&old["rules"])
        .filter(|r| !is_builtin(r))
        .filter_map(|r| {
            let route = routes_now(r["route"].as_str().unwrap_or_default());
            let route = <[String; 1]>::try_from(route).ok().map(|[route]| route);
            if route.is_none() && r["tool"].is_null() {
                lost.push(format!("правило «{}»", r["pattern"].as_str().unwrap_or("")));
                return None;
            }
            Some(set([
                ("match", r["pattern"].clone()),
                ("route", route.into()),
                ("tool", r["tool"].clone()),
                ("args", r["args"].clone()),
                ("say", r["say"].clone()),
            ]))
        })
        .collect();
    let router = json!({
        "models": deciding(old, names),
        "rules": rules,
        "alice_first": alice_first,
    });
    new.config.insert("router".into(), router);
    new.lost.append(&mut lost);
}

fn routes_now(name: &str) -> Vec<String> {
    match name {
        "device" => DEVICE.map(str::to_owned).into(),
        name if ROUTES.contains(&name) => vec![name.to_owned()],
        _ => Vec::new(),
    }
}

/// Whether today's folders have the rule already.
fn is_builtin(rule: &Value) -> bool {
    match rule["tool"].as_str() {
        Some(tool) => super::skills::STOCK_TOOLS.contains(&tool),
        None => OLD_RULES.iter().any(|old| rule["pattern"] == *old),
    }
}

/// Null for the built-in list.
fn deciding(router: &Value, names: &Names) -> Value {
    if router["enabled"] == false {
        return json!([]);
    }
    let backends = &router["backends"];
    let present = DECIDING.iter().filter(|(p, _)| names.contains_key(*p));
    let builtin = present.map(|(p, m)| json!({"provider": p, "model": m}));
    if json!(builtin.collect::<Vec<_>>()) == *backends {
        return Value::Null;
    }
    let route = |b: &Value, id: &str| set([("provider", id.into()), ("model", b["model"].clone())]);
    json!(chain(backends, names, route))
}
