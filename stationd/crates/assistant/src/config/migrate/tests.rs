use std::path::PathBuf;

use serde_json::{Value, json};
use stationd_helpers::testing::temp_dir;

use super::super::Config;
use super::*;

struct Speaker(PathBuf);

impl Speaker {
    fn new(name: &str) -> Self {
        Self(temp_dir(name))
    }

    fn put(&self, name: &str, text: &str) {
        write_atomic(&self.0.join(name), text.as_bytes(), false).unwrap();
    }

    fn text(&self, name: &str) -> String {
        std::fs::read_to_string(self.0.join(name)).unwrap()
    }

    fn json(&self, name: &str) -> Value {
        serde_json::from_str(&self.text(name)).unwrap()
    }

    /// The file `old` becomes and what the panel says of it.
    fn migrated(&self, old: &Value) -> (Value, String) {
        self.put(FILE, &old.to_string());
        let (_, problems) = Config::load(&self.0);
        let said = problems.first().map(|p| p.text.clone());
        assert!(problems.iter().all(|p| p.id == "migration"), "{said:?}");
        assert_eq!(Config::load(&self.0).1, Vec::new(), "twice");
        (self.json(FILE), said.unwrap_or_default())
    }
}

impl Drop for Speaker {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The example of `docs/setup.md` of 0.4.
fn example() -> Value {
    json!({
        "listen": "127.0.0.1:8443",
        "timezone": "Europe/Moscow",
        "providers": {"openrouter": {
            "base_url": "https://openrouter.ai/api/v1",
            "key_file": "/data/opt/stationd/keys/openrouter",
            "balance_check": true
        }},
        "stt": [{"provider": "openrouter", "model": "openai/gpt-4o-mini-transcribe", "language": "ru"}],
        "llm": [{"provider": "openrouter", "model": "deepseek/deepseek-v4.1-flash", "max_tokens": 300}],
        "tts": [{"name": "main", "provider": "openrouter", "model": "fish-audio/s2.1-pro-free:free",
                 "voice": "v0", "pcm_rate": 44100, "timeout_ms": 6000}],
        "voice_policy": {"mode": "fixed", "voice": "main"},
        "local_asr": {},
        "assistant": {
            "system_prompt": super::super::PROMPT,
            "error_phrase": "Извините, сейчас не получается ответить.",
            "phrases_dir": "/data/opt/stationd/phrases"
        },
        "tool_timeout_ms": 3000,
        "plugins": {
            "weather": {"connections": {"open_meteo":
                {"type": "open_meteo", "name": "Дом", "latitude": 55.0, "longitude": 37.0}}},
            "home_assistant": {
                "connections": {"home_assistant": {
                    "type": "home_assistant",
                    "base_url": "https://homeassistant.local",
                    "token_file": "/data/opt/stationd/keys/homeassistant"
                }},
                "skills": {"devices": {"enabled": false}}
            },
            "news": {"connections": {"rss": {"type": "rss"}}},
            "radio": {"connections": {"radio": {"type": "radio"}}}
        },
        "ui": {"listen": "0.0.0.0:8080", "password_file": "/data/opt/stationd/keys/ui-password"}
    })
}

/// The example with `over` laid on it.
fn old(over: Value) -> Value {
    let mut old = example();
    stationd_helpers::json::merge(&mut old, &over);
    old
}

#[test]
fn the_documented_example_keeps_everything_that_was_set() {
    let s = Speaker::new("migrate-docs");
    for key in ["openrouter", "homeassistant", "ui-password"] {
        s.put(&format!("keys/{key}"), &format!("{key}-k3y\n"));
    }
    let (new, said) = s.migrated(&example());
    let expected = json!({
        "providers": {"openrouter": {}},
        "models": [{"provider": "openrouter", "model": "deepseek/deepseek-v4.1-flash"}],
        "hearing": [{"provider": "openrouter", "model": "openai/gpt-4o-mini-transcribe", "language": "ru"}],
        "voices": [{"provider": "openrouter", "model": "fish-audio/s2.1-pro-free:free",
                    "name": "main", "voice": "v0", "rate": 44100, "timeout_ms": 6000}],
        "timezone": "Europe/Moscow",
        "skills": {"devices": false},
        "integrations": {
            "home_assistant": {"url": "https://homeassistant.local"},
            "weather": {"place": {"name": "Дом", "latitude": 55.0, "longitude": 37.0}}
        }
    });
    assert_eq!(new, expected);
    assert_eq!(said, "", "nothing was lost");
    assert_eq!(s.text("keys/providers/openrouter"), "openrouter-k3y");
    let token = s.text("keys/integrations/home_assistant/token");
    assert_eq!(token, "homeassistant-k3y");
    assert!(s.0.join("keys/openrouter").exists(), "0.4 still finds it");
    assert_eq!(s.json("config.json.v1"), example());
}

#[test]
fn providers_become_presets_and_their_routes_follow() {
    let s = Speaker::new("migrate-providers");
    let (new, said) = s.migrated(&old(json!({
        "providers": {
            "openrouter": null,
            "Мой OpenAI": {"base_url": "https://api.openai.com/v1/", "key_file": "k"},
            "ollama": {"base_url": "http://192.168.1.10:11434/v1", "key_file": "k"},
            "golos": {"kind": "websocket", "url": "ws://127.0.0.1:2700"},
            "vosk": {"kind": "websocket", "url": "ws://192.168.1.10:2700"},
            "sherpa": {"kind": "websocket", "url": "ws://192.168.1.10:6006", "protocol": "sherpa"},
            "piper": {"kind": "wyoming", "address": "192.168.1.10:10200"},
            "ha": {"kind": "home_assistant"},
            "yandex": {"kind": "alice", "enabled": true}
        },
        "stt": [{"provider": "golos"}, {"provider": "sherpa"}, {"provider": "yandex"},
                {"provider": "vosk", "timeout_ms": 9000}, {"provider": "yandex"}],
        "llm": [{"provider": "Мой OpenAI", "model": "gpt", "temperature": 0.5, "extra": {"a": 1}},
                {"provider": "ollama", "model": "qwen", "api": "responses"},
                {"provider": "yandex", "model": "alice"}],
        "tts": [{"name": "whisper_a", "provider": "piper", "pcm_rate": 24000},
                {"name": "b", "provider": "ha", "model": "tts.x", "pcm_rate": 24000},
                {"name": "c", "provider": "yandex", "voice": "oksana", "pcm_rate": 48000}],
        "voice_policy": {"mode": "random", "voice": null, "pool": ["b", "c"]}
    })));
    let mine = new["providers"].as_object().unwrap();
    let mine = mine.iter().find(|(_, p)| p["preset"] == "openai").unwrap();
    assert_eq!(*mine.1, json!({"preset": "openai"}));
    assert_eq!(
        new["providers"]["ollama"],
        json!({"preset": "openai-compatible", "url": "http://192.168.1.10:11434/v1"})
    );
    let vosk = json!({"url": "ws://192.168.1.10:2700"});
    assert_eq!(new["providers"]["vosk"], vosk);
    assert_eq!(new["providers"]["ha"], json!({"preset": "home_assistant"}));
    assert!(new["providers"].get("golos").is_none());
    let hearing = json!([{"provider": "alice", "language": "ru"},
        {"provider": "vosk", "language": "ru", "timeout_ms": 9000}]);
    assert_eq!(new["hearing"], hearing);
    assert_eq!(
        new["models"],
        json!([
            {"provider": mine.0, "model": "gpt", "wire": "chat", "extra": {"a": 1, "temperature": 0.5}},
            {"provider": "ollama", "model": "qwen", "wire": "responses"}
        ])
    );
    assert_eq!(
        new["voices"],
        json!([{"provider": "ha", "model": "tts.x", "name": "b"},
               {"provider": "piper", "name": "whisper_a", "whisper": true}])
    );
    assert_eq!(new["alice"], json!({"voice": "oksana"}));
    assert!(said.contains("sherpa") && !said.contains("golos"), "{said}");
}

#[test]
fn only_the_users_own_rules_are_kept() {
    let s = Speaker::new("migrate-router");
    let (new, said) = s.migrated(&old(json!({
        "providers": {"commandcode": {"base_url": "https://api.commandcode.ai/provider/v1", "key_file": "k"}},
        "router": {
            "backends": [{"provider": "openrouter", "model": "perplexity/pplx-decider-flash-v1.3:free"},
                         {"provider": "commandcode", "model": "typesafe/jev"},
                         {"provider": "openrouter", "model": "typesafe/jev-1.14"}],
            "routes": {"news": {"description": "новости", "alice_first": true},
                       "device": {"description": "колонка", "alice_first": true},
                       "chat": {"description": "разговор"}, "kettle": {"description": "чайник"}},
            "rules": [
                {"pattern": "^(какая )?погода|^что с погодой", "route": "weather"},
                {"pattern": "^(выключи|останови) музыку$", "route": "music", "tool": "stop_music", "say": "Да."},
                {"pattern": "^курс", "route": "search"},
                {"pattern": "^чайник", "route": "kettle"},
                {"pattern": "^кофе$", "route": "kettle", "tool": "coffee", "args": {"on": true}, "say": "Варю."}
            ]
        }
    })));
    assert_eq!(
        new["router"],
        json!({
            "alice_first": ["device", "news"],
            "rules": [{"match": "^курс", "route": "search"},
                      {"match": "^кофе$", "tool": "coffee", "args": {"on": true}, "say": "Варю."}]
        })
    );
    assert!(
        said.contains("маршрут «kettle»") && said.contains("правило «^чайник»"),
        "{said}"
    );

    let off = json!({"router": {"enabled": false, "backends": [], "rules": []}});
    assert_eq!(s.migrated(&old(off)).0["router"], json!({"models": []}));
}

#[test]
fn settings_of_skills_and_of_the_speaker_are_kept() {
    let s = Speaker::new("migrate-settings");
    s.put("nomaind/keys/connection-tavily", "tavily-k3y");
    s.put("elsewhere/password", "s3cret");
    let source = old(json!({
        "providers": {"alice": {"kind": "alice", "enabled": false}},
        "assistant": {"system_prompt": "Короче."},
        "capture": {},
        "user_voice": {"whisper": "off", "noise": "on", "rate": "log", "whisper_at_night": true},
        "fillers": {"enabled": false, "phrases": {"search": ["Ищу."]}},
        "platform": {"model": "yandexmicro", "led_color": "red", "wake": ["/models/yandex"], "wifi_country": "KZ"},
        "ui": {"listen": "0.0.0.0:8081", "password_file": s.0.join("elsewhere/password")},
        "plugins": {
            "device": {"skills": {"timers": {"enabled": true}, "night": {"enabled": true, "settings": {"max_level": 3}},
                                  "sounds": {"settings": {"sounds": {"кот": "https://h/cat.mp3"}}}}},
            "home_assistant": {"skills": {"devices": {"enabled": true, "ha_domains": ["fan"]},
                                          "lists": {"settings": {"todo_entity": "todo.x"}}}},
            "search": {"connections": {"tavily": {"type": "http", "base_url": "https://api.tavily.com"}},
                       "skills": {"search": {"settings": {"backends": ["model"], "fallback_provider": "openrouter",
                                                         "fallback_model": "x:online"}}}},
            "radio": {"connections": {"radio": {"type": "radio", "stations": {"А": "https://h/a"}, "default": "А"}}}
        }
    }));
    s.put("nomaind/config.json", &source.to_string());
    let (new, _) = s.migrated(&example());
    assert_eq!(new["alice"], json!({"enabled": false}));
    assert_eq!(new["prompt"], "Короче.");
    assert_eq!(new["record_phrases"], true);
    assert_eq!(new["user_voice"], json!({"whisper": false}));
    assert_eq!(new["fillers"]["enabled"], false);
    assert_eq!(new["fillers"]["phrases"]["search"], json!(["Ищу."]));
    let speaker = json!({"wake": ["yandex"], "led_color": "red", "wifi_country": "KZ"});
    assert_eq!(new["speaker"], speaker);
    assert_eq!(new["panel"], json!({"listen": "0.0.0.0:8081"}));
    assert_eq!(new["skills"], json!({"night": true}));
    let set = &new["integrations"];
    assert_eq!(set["night"], json!({"max_level": 3, "whisper": true}));
    assert_eq!(set["sounds"]["sounds"]["кот"], "https://h/cat.mp3");
    assert_eq!(set["home_assistant"]["domains"], json!(["fan"]));
    assert_eq!(set["home_assistant"]["todo_entity"], "todo.x");
    assert_eq!(
        set["radio"],
        json!({"stations": {"А": "https://h/a"}, "default": "А"})
    );
    let model = json!({"provider": "openrouter", "model": "x:online"});
    assert_eq!(
        set["search"],
        json!({"sources": ["model", "alice"], "model": model})
    );
    assert_eq!(s.text("keys/integrations/search/key"), "tavily-k3y");
    assert_eq!(s.text("keys/ui-password"), "s3cret");
    assert_eq!(s.json("profile.json"), json!({"id": "yandexmicro"}));
    assert_eq!(s.json("config.json.v1"), source, "the one in use");
}

#[test]
fn the_section_older_than_packages_is_read_too() {
    let s = Speaker::new("migrate-skills");
    s.put("keys/ha", "ha-k3y");
    let (new, _) = s.migrated(&old(json!({
        "plugins": null,
        "skills": {
            "disabled": ["reminders", "news"],
            "weather": {"name": "Москва", "latitude": 55.7, "longitude": 37.6},
            "radio": {"default": "DFM"},
            "home_assistant": {"base_url": "https://ha", "token_file": "keys/ha",
                               "domains": ["light", "scene", "cover"]}
        }
    })));
    let off = json!({"reminders": false, "news": false, "switch": false, "scene": false});
    assert_eq!(new["skills"], off);
    let set = &new["integrations"];
    assert_eq!(set["weather"]["place"]["name"], "Москва");
    assert_eq!(set["radio"], json!({"default": "DFM"}));
    let home = json!({"url": "https://ha", "domains": ["scene", "cover"]});
    assert_eq!(set["home_assistant"], home);
    assert_eq!(s.text("keys/integrations/home_assistant/token"), "ha-k3y");
}

fn currency() -> Value {
    json!({
        "title": "Курсы",
        "connections": {"rates": {"type": "http", "base_url": "https://open.er-api.com",
                                  "auth": {"header": "X-Key"}, "health_path": "/up", "allowed_hosts": ["h"]}},
        "tools": {
            "exchange_rate": {
                "description": "Курс.", "uses": ["rates"], "filler": "generic",
                "parameters": {"type": "object", "required": ["base", "to"],
                               "properties": {"base": {"type": "string"}, "to": {"type": "string"}}},
                "implementation": {"kind": "http", "url": "/v6/latest/{base}", "result": "/rates/{to}",
                                   "query": {"lang": "{lang}", "v": "1"}, "timeout_ms": 5500}
            },
            "lamp": {"description": "Лампа.", "uses": ["home_assistant"],
                     "implementation": {"kind": "rhai", "script": "ha_call(\"light\"); rss_fetch()"}},
            "morning": {"description": "Утро.", "uses": ["home_assistant"],
                        "implementation": {"kind": "ha_script", "script": "morning", "response": true}}
        },
        "skills": {
            "currency": {"title": "Курсы", "tools": ["exchange_rate"], "prompt": "Две цифры."},
            "dollar": {"title": "Доллар", "tools": ["exchange_rate"], "enabled": false,
                       "pinned": {"exchange_rate": {"base": "USD"}}},
            "lamps": {"title": "Лампы", "tools": ["lamp", "stop_radio", "stop_music"]},
            "mornings": {"title": "Утро", "tools": ["morning"]}
        }
    })
}

#[test]
fn a_package_becomes_a_folder() {
    let s = Speaker::new("migrate-package");
    s.put("keys/connection-rates", "rates-k3y");
    s.put("keys/connection-ha_mcp", "mcp-k3y");
    let mcp = json!({
        "title": "Дом по MCP",
        "connections": {"ha_mcp": {"type": "mcp", "base_url": "http://ha/mcp", "allow_private": true,
                                   "auth": {"header": "Authorization", "scheme": "Bearer"}}},
        "skills": {"assist": {"title": "Assist", "tools": ["ha_mcp__HassTurnOn"]}}
    });
    let whisper_cpp = json!({"title": "Речь",
        "connections": {"whisper_cpp": {"type": "http", "base_url": "http://h:8080"}}});
    let (new, said) = s.migrated(&old(json!({
        "plugins": {"timers": currency(), "mcp": mcp, "speech": whisper_cpp}
    })));

    let folder = "skills/my_timers";
    let manifest = s.json(&format!("{folder}/manifest.json"));
    let expected = json!({"type": "http", "base_url": "{url}", "auth": {"secret": "token", "header": "X-Key"},
                          "hosts": ["h"], "health": {"path": "/up"}});
    assert_eq!(manifest["connections"]["rates"], expected);
    let tools = manifest["tools"].as_object().unwrap();
    let names: Vec<_> = tools.keys().collect();
    assert_eq!(names, ["dollar_exchange_rate", "exchange_rate", "lamp"]);
    assert_eq!(tools["exchange_rate"]["timeout_s"], 6);
    assert!(tools["exchange_rate"].get("filler").is_none());
    let pinned = &tools["dollar_exchange_rate"]["parameters"];
    assert_eq!(pinned["required"], json!(["to"]));
    assert!(pinned["properties"].get("base").is_none());
    let skills = &manifest["skills"];
    assert!(skills.get("mornings").is_none());
    assert_eq!(skills["lamps"]["tools"], json!(["lamp", "stop_playback"]));
    let reached = json!(["light", "scene", "script", "switch"]);
    assert_eq!(skills["lamps"]["ha_domains"], reached, "without devices");
    assert_eq!(s.text(&format!("{folder}/currency.md")), "Две цифры.");
    let script = s.text(&format!("{folder}/dollar_exchange_rate.rhai"));
    assert!(
        script.starts_with("let args = args + #{\"base\": \"USD\"};\n"),
        "{script}"
    );

    assert_eq!(
        new["integrations"]["my_timers"]["url"],
        "https://open.er-api.com"
    );
    assert_eq!(s.text("keys/integrations/my_timers/token"), "rates-k3y");
    assert_eq!(
        new["integrations"]["home_assistant"]["wait_for"],
        json!(["script.morning"])
    );
    assert_eq!(
        new["skills"],
        json!({"dollar": false, "devices": false, "scene": true})
    );

    let mcp = s.json("skills/mcp/manifest.json");
    assert_eq!(mcp["connections"]["ha_mcp"]["type"], "mcp");
    assert_eq!(
        mcp["skills"]["assist"]["tools"],
        json!(["ha_mcp__HassTurnOn"])
    );
    assert_eq!(s.text("keys/integrations/mcp/token"), "mcp-k3y");
    assert!(!s.0.join("skills/speech").exists(), "nothing to say");
    assert!(
        said.contains("rss_fetch") && said.contains("«morning»"),
        "{said}"
    );
}

#[test]
fn a_request_template_becomes_a_script() {
    let get = script::of_request(
        &"rates".into(),
        &currency()["tools"]["exchange_rate"]["implementation"],
    );
    let expected = r#"let query = given(#{"lang": if args["lang"] == () { () } else { text(args["lang"], "lang") }, "v": "1"});
let headers = #{};
let body = ();
let r = http("rates", "GET", "/v6/latest/" + url_encode(text(args["base"], "base")), query, headers, body);
if r.status < 200 || r.status > 299 { throw `HTTP ${r.status}`; }
at(r.body, ["rates", text(args["to"], "to")])
"#;
    assert!(get.ends_with(expected), "{get}");
    for function in ["fn text(", "fn given(", "fn at("] {
        assert!(get.contains(function));
    }

    let post = script::of_request(
        &"c".into(),
        &json!({"method": "POST", "url": "/x",
                "body": {"n": "{n}", "say": "\"{who}\"\n", "deep": [1, null, "{n}"]}}),
    );
    let expected = r##"let query = #{};
let headers = #{};
let body = given(#{"deep": [1, (), args["n"]], "n": args["n"], "say": "\"" + text(args["who"], "who") + "\"\n"});
let r = http("c", "POST", "/x", query, headers, body);
if r.status < 200 || r.status > 299 { throw `HTTP ${r.status}`; }
r.body
"##;
    assert!(post.ends_with(expected), "{post}");
    assert!(!post.contains("fn at("));
}

#[test]
fn a_value_that_does_not_fit_costs_only_itself() {
    let s = Speaker::new("migrate-odd");
    let (new, said) = s.migrated(&old(json!({
        "platform": {"led_color": "black", "wake": ["/data/My Model"], "wifi_country": "KZ"},
        "ui": {"listen": "localhost:8081"},
        "router": {"rules": [{"pattern": "(", "route": "news"}, {"pattern": "^а$", "route": "news"}]},
        "plugins": {"search": {"skills": {"search": {"settings": {"fallback_model": ""}}}}}
    })));
    assert_eq!(new["speaker"], json!({"wifi_country": "KZ"}));
    assert_eq!(new["models"].as_array().unwrap().len(), 1);
    assert_eq!(
        new["router"]["rules"],
        json!([{"match": "^а$", "route": "news"}])
    );
    assert_eq!(
        new["integrations"]["search"],
        json!({"sources": ["tavily", "alice"]})
    );
    assert!(new.get("panel").is_none());
    for lost in [
        "speaker.led_color",
        "speaker.wake[0]",
        "panel.listen",
        "router.rules[0].match",
    ] {
        assert!(said.contains(lost), "{lost}: {said}");
    }
}

#[test]
fn a_config_that_does_not_migrate_leaves_the_defaults_and_the_old_file() {
    let s = Speaker::new("migrate-fails");
    let old = example().to_string();
    s.put(FILE, &old);
    s.put("nomaind/config.json", "{oops");
    let (config, problems) = Config::load(&s.0);
    assert_eq!(config, Config::default());
    assert_eq!((problems.len(), problems[0].id.as_str()), (1, "config"));
    assert_eq!(s.text(FILE), old);
    assert_eq!(s.text("config.json.v1"), "{oops");
}
