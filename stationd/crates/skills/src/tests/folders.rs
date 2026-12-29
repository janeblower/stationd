//! Folders loaded, replaced, edited and shown.

use std::collections::BTreeMap;
use std::time::Duration;

use serde_json::{Value, json};
use stationd_core::{Category, Command};
use stationd_helpers::fs::write_atomic;
use wiremock::matchers::{body_partial_json, header, method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

use super::{Bench, Setup, copy, folder, folder_with};
use crate::folder::{Folder, MANIFEST, builtin, builtin_files};
use crate::values::secret_file;
use crate::{CheckAsk, Origin, TryAsk};

const BUILTIN: [&str; 12] = [
    "home_assistant",
    "weather",
    "news",
    "music",
    "radio",
    "volume",
    "player",
    "timers",
    "sounds",
    "whisper",
    "night",
    "search",
];

fn one(id: &'static str, texts: BTreeMap<String, String>) -> Setup {
    Setup {
        folders: vec![(id, texts)],
        ..Setup::default()
    }
}

fn files(changes: &[(&str, Option<&str>)]) -> Option<BTreeMap<String, Option<String>>> {
    let owned = |(name, text): &(&str, Option<&str>)| ((*name).to_owned(), text.map(str::to_owned));
    Some(changes.iter().map(owned).collect())
}

#[tokio::test(flavor = "multi_thread")]
async fn every_builtin_loads_by_the_users_path() {
    for id in BUILTIN {
        let folder = builtin()
            .get(id)
            .unwrap_or_else(|| panic!("{id} does not load"));
        assert_eq!(folder.warnings, [], "{id}");
    }
    let bench = Bench::new(Setup {
        folders: BUILTIN
            .iter()
            .map(|id| (*id, builtin_files(id).unwrap()))
            .collect(),
        ..Setup::default()
    })
    .await;
    let shipped = Bench::plain().await;
    let view = bench.skills.view();
    let ids: Vec<&str> = view["integrations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, BUILTIN);
    for id in BUILTIN {
        let copy = bench.view(id);
        assert_eq!(
            (&copy["source"], &copy["errors"]),
            (&json!("override"), &json!([])),
            "{id}"
        );
        assert_eq!(copy["newer_builtin"], false, "nobody knows of what");
    }
    assert_eq!(bench.names(), shipped.names());
    assert_eq!(
        bench.skills.set().rules().len(),
        shipped.skills.set().rules().len()
    );
}

/// What the model reads of every built-in tool. After a change made on purpose,
/// run with `STATIOND_SNAPSHOT=1`.
#[tokio::test(flavor = "multi_thread")]
async fn definitions_match_the_snapshot() {
    let server = MockServer::start().await;
    for (at, body) in [
        (
            "/api/states",
            json!([
                {"entity_id": "light.kitchen", "state": "on",
                 "attributes": {"friendly_name": "Свет на кухне"}},
                {"entity_id": "switch.kettle", "state": "off",
                 "attributes": {"friendly_name": "Чайник"}},
                {"entity_id": "script.movie", "state": "off",
                 "attributes": {"friendly_name": "Кино"}},
                {"entity_id": "todo.shopping_list", "state": "2",
                 "attributes": {"friendly_name": "Покупки"}},
                {"entity_id": "todo.dela", "state": "0", "attributes": {"friendly_name": "Дела"}}
            ]),
        ),
        (
            "/api/services",
            json!([{"domain": "notify", "services": {"mobile_app_pixel": {}}},
                {"domain": "script", "services": {"movie": {"fields": {}}}}]),
        ),
        ("/api/", json!({})),
    ] {
        Mock::given(path(at))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(&server)
            .await;
    }
    Mock::given(path("/api/template"))
        .respond_with(ResponseTemplate::new(200).set_body_string("light.kitchen\tКухня\n"))
        .mount(&server)
        .await;
    let place = json!({"name": "Москва", "latitude": 55.75, "longitude": 37.62});
    let bench = Bench::new(Setup {
        integrations: json!({
            "home_assistant": {"url": server.uri()},
            "weather": {"place": place},
            "music": {"url": "http://127.0.0.1:9"},
            "sounds": {"sounds": {"Лес": "https://x/forest.mp3"}}
        }),
        secrets: vec![
            ("home_assistant/token", "s3cret"),
            ("music/token", "s3cret"),
        ],
        ..Setup::default()
    })
    .await;
    bench.refresh().await;
    let all = bench.skills.set().definitions(None);
    let named = |d: Value| (d["function"]["name"].as_str().unwrap().to_owned(), d);
    let got: BTreeMap<String, Value> = all.into_iter().map(named).collect();
    let file = concat!(env!("CARGO_MANIFEST_DIR"), "/src/tests/definitions.json");
    if std::env::var_os("STATIOND_SNAPSHOT").is_some() {
        std::fs::write(file, serde_json::to_string_pretty(&got).unwrap() + "\n").unwrap();
    }
    let want: BTreeMap<String, Value> =
        serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
    assert_eq!(
        got.keys().collect::<Vec<_>>(),
        want.keys().collect::<Vec<_>>()
    );
    for (name, definition) in &want {
        assert_eq!(&got[name], definition, "{name}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bad_folder_does_not_stop_the_others() {
    let mut broken = builtin_files("weather").unwrap();
    broken.insert("get_weather.rhai".into(), "let x = ;\n".into());
    let bench = Bench::new(Setup {
        folders: vec![
            ("weather", broken),
            (
                "lost",
                [(MANIFEST.to_owned(), "{\n  \"title\": 5\n}".to_owned())].into(),
            ),
            ("fine", folder("fine", "42", &[])),
        ],
        ..Setup::default()
    })
    .await;
    assert_eq!(bench.run("fine", json!({})).await.unwrap(), 42);
    assert!(
        bench.names().contains(&"get_weather".into()),
        "the built-in is back"
    );
    let weather = bench.view("weather");
    assert_eq!(
        (&weather["state"], &weather["source"]),
        (&json!("error"), &json!("override"))
    );
    assert_eq!(weather["errors"][0]["file"], "get_weather.rhai");
    assert_eq!(weather["errors"][0]["line"], 1);
    assert_eq!(
        bench.skills.files("weather").unwrap().files["get_weather.rhai"],
        "let x = ;\n"
    );
    let lost = bench.view("lost");
    assert_eq!(
        (&lost["state"], &lost["errors"][0]["line"]),
        (&json!("error"), &json!(2))
    );
}

#[test]
fn a_manifest_is_checked_whole() {
    let good = || folder("probe", "1", &["device"]);
    let parse = |texts| Folder::parse("probe", Origin::User, texts);
    assert!(parse(good()).is_ok());
    let wrong = |root: Value, error: &str| {
        let texts = folder_with("probe", "1", json!({}), root.clone());
        let errors = parse(texts).err().unwrap_or_default();
        let told: Vec<&str> = errors.iter().map(|e| e.error.as_str()).collect();
        assert!(told.iter().any(|e| e.contains(error)), "{root}: {told:?}");
    };
    wrong(json!({"typo": 1}), "unknown field");
    wrong(
        json!({"fields": [{"key": "A", "type": "text", "title": "t"}]}),
        "fields \"A\"",
    );
    wrong(
        json!({"fields": [{"key": "a", "type": "choice", "title": "t"}]}),
        "options",
    );
    wrong(
        json!({"fields": [{"key": "a", "type": "list", "title": "t", "options_from": "find"}]}),
        "fn find(query)",
    );
    wrong(
        json!({"fields": [{"key": "a", "type": "time", "title": "t", "default": "7"}]}),
        "ЧЧ:ММ",
    );
    wrong(
        json!({"connections": {"c": {"base_url": "{url}"}}}),
        "нет поля {url}",
    );
    wrong(
        json!({"connections": {"device": {"base_url": "http://a"}}}),
        "имя занято",
    );
    wrong(
        json!({"connections": {"c": {"base_url": "http://a", "auth": {"secret": "k"}}}}),
        "нет секретного поля k",
    );
    wrong(
        json!({"skills": {"s": {"title": "s", "tools": [], "timer":
            {"every_s": 1, "script": "gone.rhai"}}}}),
        "нет скрипта gone.rhai",
    );
    wrong(
        json!({"routes": {"r": {"about": "a", "skills": ["gone"], "call": "gone",
            "rules": [{"match": "("}]}}}),
        "правило 1",
    );
    let gone = json!({"tools": {"other": {"description": "d",
        "parameters": {"type": "object", "properties": {}}}}});
    wrong(gone, "нет файла other.rhai");
    let mut texts = good();
    texts.insert("../x.rhai".into(), "1".into());
    assert!(parse(texts).is_err());
    let mut texts = good();
    texts.insert("probe.rhai".into(), "1;".repeat(20_000));
    assert_eq!(parse(texts).err().unwrap()[0].error, "больше 32 КиБ");
    for script in ["eval(\"1\")", "import \"x\" as y;"] {
        assert!(parse(folder("probe", script, &[])).is_err(), "{script}");
    }
    let mut texts = good();
    texts.insert("spare.rhai".into(), "1".into());
    assert_eq!(parse(texts).ok().unwrap().warnings[0].file, "spare.rhai");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_folder_that_takes_a_used_name_is_left_out() {
    let radio = json!({"skills": {"radio": {"title": "r", "tools": ["thief"]}}});
    let bench = Bench::new(Setup {
        folders: vec![
            ("thief", folder_with("thief", "1", json!({}), radio)),
            (
                "zeta",
                folder_with(
                    "zeta",
                    "1",
                    json!({}),
                    json!({"skills": {"alfa": {"title": "a", "tools": ["zeta", "gone", "x__*"]}}}),
                ),
            ),
            ("alfa", folder("alfa", "1", &[])),
        ],
        ..Setup::default()
    })
    .await;
    assert_eq!(
        bench.view("thief")["text"],
        "manifest.json: навык radio: имя занято папкой radio"
    );
    assert_eq!(bench.view("zeta")["state"], "error", "alfa goes first");
    assert_eq!(bench.view("alfa")["state"], "ok");
    assert!(bench.names().contains(&"play_radio".into()));
}

#[tokio::test(flavor = "multi_thread")]
async fn names_of_nothing_are_told_but_do_no_harm() {
    let root = json!({"skills": {"probe": {"title": "p", "tools": ["probe", "gone", "x__*"]}}});
    let texts = folder_with("probe", "1", json!({"may_use": ["nowhere"]}), root);
    let bench = Bench::new(one("probe", texts)).await;
    assert_eq!(bench.run("probe", json!({})).await.unwrap(), 1);
    let view = bench.view("probe");
    let told: Vec<&str> = view["errors"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["error"].as_str().unwrap())
        .collect();
    assert_eq!(
        told,
        [
            "нет подключения nowhere",
            "нет инструмента gone",
            "нет инструмента x__*"
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_first_write_copies_a_builtin_and_deleting_brings_it_back() {
    let bench = Bench::plain().await;
    let loud = "#{ level: 11 }";
    let write = |changes| bench.skills.write("volume", changes);
    write(files(&[("get_volume.rhai", Some(loud))])).unwrap();
    assert_eq!(
        bench.run("get_volume", json!({})).await.unwrap(),
        json!({"level": 11})
    );
    bench.run("set_volume", json!({"level": 3})).await.unwrap();
    let on_disk = bench.dir.join("skills/volume");
    assert_eq!(
        std::fs::read_dir(&on_disk).unwrap().count(),
        4,
        "copied whole"
    );
    let view = bench.view("volume");
    assert_eq!(
        (&view["source"], &view["newer_builtin"]),
        (&json!("override"), &json!(false))
    );

    let errors = write(files(&[("get_volume.rhai", Some("\nlet x = ;"))])).unwrap_err();
    assert_eq!(
        (errors[0].file.as_str(), errors[0].line),
        ("get_volume.rhai", Some(2))
    );
    assert!(
        write(files(&[("get_volume.rhai", None)])).is_err(),
        "a tool needs its script"
    );
    assert_eq!(
        std::fs::read_to_string(on_disk.join("get_volume.rhai")).unwrap(),
        loud
    );
    let manifest = bench.skills.files("volume").unwrap().files[MANIFEST].clone();
    let old = manifest.replace("\"copied_from\": \"", "\"copied_from\": \"0");
    write(files(&[(MANIFEST, Some(&old))])).unwrap();
    assert_eq!(bench.view("volume")["newer_builtin"], true);

    write(None).unwrap();
    assert!(!on_disk.exists());
    assert_eq!(bench.view("volume")["source"], "builtin");
    let out = bench.run("get_volume", json!({})).await.unwrap();
    assert_eq!(out, json!({"level": 3, "muted": false}));
    assert!(bench.skills.write("../x", None).is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_dropped_file_goes_and_a_new_folder_comes() {
    let bench = Bench::plain().await;
    let mut texts = folder("probe", "spare()", &[]);
    texts.insert("lib.rhai".into(), "fn spare() { 7 }".into());
    let new = texts
        .into_iter()
        .map(|(name, text)| (name, Some(text)))
        .collect();
    bench.skills.write("probe", Some(new)).unwrap();
    assert_eq!(bench.run("probe", json!({})).await.unwrap(), 7);
    let changes = files(&[("lib.rhai", None), ("probe.rhai", Some("8"))]);
    bench.skills.write("probe", changes).unwrap();
    assert!(!bench.dir.join("skills/probe/lib.rhai").exists());
    assert_eq!(bench.run("probe", json!({})).await.unwrap(), 8);
    assert_eq!(bench.skills.files("probe").unwrap().source, Origin::User);
    bench.skills.write("probe", None).unwrap();
    assert!(bench.skills.files("probe").is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_saved_secret_goes_only_where_it_was_meant_to() {
    let server = MockServer::start().await;
    Mock::given(path("/resolve"))
        .respond_with(ResponseTemplate::new(400))
        .mount(&server)
        .await;
    let bench = Bench::new(Setup {
        integrations: json!({"music": {"url": "http://127.0.0.1:9"}}),
        secrets: vec![("music/token", "s3cret")],
        ..Setup::default()
    })
    .await;
    let ask = |secrets: Value| -> CheckAsk {
        let ask = json!({"id": "music", "values": {"url": server.uri()}, "secrets": secrets});
        serde_json::from_value(ask).unwrap()
    };
    let told = bench.skills.check(ask(json!({}))).await.unwrap();
    assert_eq!(told["ok"], false);
    assert_eq!(
        told["text"],
        "адрес изменился, введите ещё раз: Токен сервиса"
    );
    assert!(server.received_requests().await.unwrap().is_empty());
    let empty = bench.skills.check(ask(json!({"token": " "})));
    assert_eq!(empty.await.unwrap()["ok"], false, "it is not a new secret");
    assert!(server.received_requests().await.unwrap().is_empty());
    let told = bench
        .skills
        .check(ask(json!({"token": "new"})))
        .await
        .unwrap();
    assert_eq!(told["ok"], true, "{told}");

    let file = secret_file(&bench.dir, "music", "token");
    bench
        .skills
        .write("music", files(&[("music.md", Some("Музыка."))]))
        .unwrap();
    assert!(file.exists(), "the address is the same");
    let manifest = bench.skills.files("music").unwrap().files[MANIFEST].clone();
    let elsewhere = manifest.replace("{url}", "https://elsewhere.example");
    let changes = files(&[(MANIFEST, Some(&elsewhere))]);
    bench.skills.write("music", changes).unwrap();
    assert!(!file.exists());
    assert_eq!(bench.view("music")["state"], "setup");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_secret_of_a_deleted_folder_goes_with_it() {
    let bench = Bench::new(Setup {
        secrets: vec![("pump/token", "s3cret")],
        ..one("pump", folder("pump", "1", &[]))
    })
    .await;
    let file = secret_file(&bench.dir, "pump", "token");
    assert!(file.exists());
    bench.skills.write("pump", None).unwrap();
    assert!(!file.exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_folder_of_the_documentation_loads() {
    let example = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../docs/examples/currency"
    );
    let files = std::fs::read_dir(example).unwrap().map(|entry| {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_str().unwrap().to_owned();
        (name, std::fs::read_to_string(&path).unwrap())
    });
    let bench = Bench::new(one("currency", files.collect())).await;
    let view = bench.view("currency");
    assert_eq!(view["errors"], json!([]), "{view}");
    assert!(bench.skills.set().offers("exchange_rate"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_try_does_nothing_on_the_speaker() {
    let bench = Bench::new(one("probe", folder("probe", "1", &["device"]))).await;
    let ask = |folder: &str, tool: &str, args: Value, script: Option<&str>| -> TryAsk {
        let files = script.map(|s| json!({format!("{tool}.rhai"): s}));
        let ask = json!({"id": folder, "tool": tool, "args": args,
            "files": files.unwrap_or_else(|| json!({}))});
        serde_json::from_value(ask).unwrap()
    };
    let script = "log(\"раз\"); volume_set(4); store_set(\"n\", 1); volume_get().level";
    let out = bench
        .skills
        .try_tool(ask("probe", "probe", json!({}), Some(script)));
    let out = out.await;
    assert_eq!(out["result"], 4);
    assert_eq!(out["logs"][0], "раз");
    assert_eq!(out["logs"][1], "на колонке не выполнено: Volume(4)");
    assert!(out["ms"].is_u64());
    let timed = json!({"sound": "море", "minutes": 5});
    let out = bench
        .skills
        .try_tool(ask("sounds", "play_sound", timed, None))
        .await;
    assert_eq!(out["result"], json!({"playing": "море", "minutes": 5}));
    assert_eq!(bench.sent(), []);
    assert_eq!(
        bench.run("probe", json!({})).await.unwrap(),
        1,
        "nothing is saved"
    );

    let failing = "fn f() {\n  throw \"no\"\n}\nf()";
    let out = bench
        .skills
        .try_tool(ask("probe", "probe", json!({}), Some(failing)));
    let out = out.await;
    assert_eq!(
        (&out["error"], &out["file"], &out["line"]),
        (&json!("no"), &json!("probe.rhai"), &json!(2))
    );
    let out = bench
        .skills
        .try_tool(ask("probe", "probe", json!({}), Some("let")))
        .await;
    assert_eq!(out["file"], "probe.rhai");
    let out = bench
        .skills
        .try_tool(ask("volume", "set_volume", json!({"level": "x"}), None));
    assert_eq!(out.await["error"], "level must be a whole number");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_error_of_the_library_is_placed_in_it() {
    let mut texts = folder("probe", "\n\nhelp()", &[]);
    texts.insert("lib.rhai".into(), "\nfn help() { [][5] }".into());
    let bench = Bench::new(one("probe", texts)).await;
    let ask = serde_json::from_value(json!({"id": "probe", "tool": "probe"}));
    let out = bench.skills.try_tool(ask.unwrap()).await;
    assert_eq!(
        (&out["file"], &out["line"]),
        (&json!("lib.rhai"), &json!(2)),
        "{out}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn switches_and_missing_settings_decide_what_is_offered() {
    let bench = Bench::new(Setup {
        skills: vec![
            ("radio", false),
            ("sleep", false),
            ("sounds", false),
            ("reminders", false),
        ],
        ..Setup::default()
    })
    .await;
    let names = bench.names();
    for gone in [
        "play_radio",
        "stop_playback",
        "sleep_timer",
        "set_reminder",
        "ha_call",
        "play_music",
    ] {
        assert!(!names.contains(&gone.to_owned()), "{gone}");
        let err = bench.run(gone, json!({})).await.unwrap_err();
        assert_eq!(err, format!("no tool {gone}"));
    }
    assert!(
        names.contains(&"cancel_timer".into()),
        "of the timers still"
    );
    let set = bench.skills.set();
    let of = |skills: &[&str]| {
        let skills: Vec<String> = skills.iter().map(|s| (*s).to_owned()).collect();
        set.definitions(Some(&skills)).len()
    };
    assert_eq!(
        (of(&["volume"]), of(&["volume", "weather"]), of(&["radio"])),
        (3, 4, 0)
    );
    assert_eq!(set.filler("web_search"), Category::Search);
    assert_eq!(set.filler("set_timer"), Category::None);
    let music = bench.view("music");
    assert_eq!(
        (&music["state"], &music["text"]),
        (&json!("setup"), &json!("Не заполнено: Адрес yt-resolver"))
    );
    assert_eq!(bench.view("radio")["skills"][0]["on"], false);
}

#[tokio::test(flavor = "multi_thread")]
async fn hints_come_from_skills_on_offer() {
    let bench = Bench::plain().await;
    let hints = |skills: Option<&[String]>| bench.skills.set().prompts(skills);
    assert_eq!(hints(None).len(), 1, "music is not set up");
    assert!(hints(None)[0].starts_with("Поиск:"));
    assert!(hints(Some(&["volume".into()])).is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_dead_connection_keeps_its_tools_and_fails_at_once() {
    let texts = |url: &str| {
        folder_with(
            "probe",
            "http(\"api\", \"GET\", \"/\", #{}, ())",
            json!({"uses": ["api"]}),
            json!({"connections": {"api": {"base_url": url, "allow_private": true}}}),
        )
    };
    let bench = Bench::new(one("probe", texts("http://127.0.0.1:9"))).await;
    assert_eq!(bench.skills.set().filler("probe"), Category::Action);
    bench.skills.set().refresh(Some("probe")).await;
    assert!(bench.names().contains(&"probe".into()));
    assert_eq!(bench.view("probe")["state"], "down");
    assert_eq!(
        bench.skills.set().filler("probe"),
        Category::None,
        "nothing to wait for"
    );
    let why = bench.view("probe")["text"].as_str().unwrap().to_owned();
    assert_eq!(bench.run("probe", json!({})).await.unwrap_err(), why);
    bench
        .skills
        .reload(bench.values.clone(), bench.deps.clone());
    assert_eq!(
        bench.view("probe")["state"],
        "down",
        "a reload does not forget it"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_definition_may_change_the_texts_or_hold_the_tool_back() {
    let script = |body: &str| format!("fn definition() {{ {body} }} 1");
    let bench = Bench::new(Setup {
        folders: vec![
            (
                "tells",
                folder("tells", &script("#{description: \"Новое.\"}"), &[]),
            ),
            ("waits", folder("waits", &script("throw \"рано\""), &[])),
            ("wrong", folder("wrong", &script("#{parameters: 5}"), &[])),
        ],
        ..Setup::default()
    })
    .await;
    assert!(bench.names().contains(&"waits".into()), "not asked yet");
    bench.refresh().await;
    assert_eq!(bench.definition("tells").unwrap()["description"], "Новое.");
    let names = bench.names();
    assert!(!names.contains(&"waits".into()) && !names.contains(&"wrong".into()));
    assert_eq!(bench.view("waits")["tools"][0]["held"], "рано");
    bench
        .skills
        .reload(bench.values.clone(), bench.deps.clone());
    assert!(
        !bench.names().contains(&"waits".into()),
        "still known after a reload"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn files_edited_on_the_disk_are_loaded() {
    let bench = Bench::new(one("probe", folder("probe", "1", &[]))).await;
    let watching = tokio::spawn(bench.skills.clone().maintain());
    std::fs::write(bench.dir.join("skills/probe/probe.rhai"), "1234").unwrap();
    for _ in 0..1500 {
        // What a reload or the minute's check would do.
        bench.skills.poke();
        tokio::time::sleep(Duration::from_millis(20)).await;
        if bench.run("probe", json!({})).await == Ok(json!(1234)) {
            watching.abort();
            return;
        }
    }
    panic!("the edit went unseen");
}

#[tokio::test(flavor = "multi_thread")]
async fn night_caps_the_volume_and_a_switch_undoes_it() {
    let always = json!({"night": {"start": "00:00", "end": "23:59", "max_level": 2,
        "tts_percent": 40, "whisper": true}});
    let mut bench = Bench::new(Setup {
        integrations: always,
        skills: vec![("night", true)],
        ..Setup::default()
    })
    .await;
    let quiet = [
        Command::VolumeCap(Some(2)),
        Command::SpeechMode {
            percent: 40,
            whisper: true,
        },
    ];
    let usual = [
        Command::VolumeCap(None),
        Command::SpeechMode {
            percent: 100,
            whisper: false,
        },
    ];
    let pause = Duration::from_millis(500);
    tokio::time::sleep(pause).await;
    let time = jiff::Timestamp::now().in_tz("Europe/Moscow").unwrap();
    if (time.hour(), time.minute()) == (23, 59) {
        return;
    }
    assert_eq!(bench.sent(), quiet);
    bench.values.skills.insert("night".into(), false);
    bench
        .skills
        .reload(bench.values.clone(), bench.deps.clone());
    tokio::time::sleep(pause).await;
    assert_eq!(bench.sent(), usual);
    bench.values.skills.insert("night".into(), true);
    let bad = json!({"start": "ночью", "max_level": 99, "end": "00:00"});
    let bad = bad.as_object().unwrap().clone();
    bench.values.integrations.insert("night".into(), bad);
    bench
        .skills
        .reload(bench.values.clone(), bench.deps.clone());
    tokio::time::sleep(pause).await;
    assert_eq!(bench.sent()[..2], usual, "always the reset first");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_folder_with_a_wrong_name_is_shown_and_can_be_deleted() {
    let bench = Bench::new(one("my-tool", folder("probe", "1", &[]))).await;
    let view = bench.view("my-tool");
    assert_eq!(view["state"], "error");
    assert!(view["text"].as_str().unwrap().contains("имя папки"));
    let new = files(&[("probe.rhai", Some("2"))]);
    assert!(bench.skills.write("my-tool", new).is_err());
    bench.skills.write("my-tool", None).unwrap();
    assert!(!bench.dir.join("skills/my-tool").exists());
}

/// Waits for what happens on another task, however slow the machine is.
async fn until(happened: impl AsyncFn() -> bool) {
    let wait = async {
        while !happened().await {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    let waited = tokio::time::timeout(Duration::from_secs(30), wait).await;
    waited.expect("it never happened");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_timer_of_the_users_runs_follows_an_edit_and_stops() {
    let hook = |n: u8| format!("add({n}); volume_cap({n})");
    let mut texts = folder_with(
        "probe",
        "store_get(\"n\")",
        json!({}),
        json!({"skills": {
            "probe": {"title": "p", "tools": ["probe"]},
            "ticks": {"title": "t", "tools": [], "timer": {"every_s": 5, "script": "tick.rhai"}}
        }}),
    );
    let lib = "fn add(n) { store_set(\"n\", (store_get(\"n\") ?? 0) + n) }";
    texts.insert("lib.rhai".into(), lib.into());
    texts.insert("tick.rhai".into(), hook(1));
    let mut bench = Bench::plain().await;
    // Not beside the config.
    bench.deps.skills_dir = bench.dir.join("elsewhere/mine");
    let folder = bench.deps.skills_dir.join("probe");
    for (name, text) in &texts {
        write_atomic(&folder.join(name), text.as_bytes(), false).unwrap();
    }
    let load = |bench: &Bench| {
        bench
            .skills
            .reload(bench.values.clone(), bench.deps.clone());
    };
    load(&bench);
    until(async || bench.run("probe", json!({})).await == Ok(json!(1))).await;

    write_atomic(&folder.join("tick.rhai"), hook(10).as_bytes(), false).unwrap();
    let watching = tokio::spawn(bench.skills.clone().maintain());
    bench.skills.poke();
    until(async || bench.run("probe", json!({})).await == Ok(json!(11))).await;
    watching.abort();
    bench.values.skills.insert("ticks".into(), false);
    load(&bench);
    until(async || {
        let mut caps = bench.sent().into_iter();
        let last = caps.rfind(|c| matches!(c, Command::VolumeCap(_)));
        last == Some(Command::VolumeCap(None))
    })
    .await;
}

/// Answers a JSON-RPC request with `result`, under the request's own id.
fn reply(result: Value) -> impl Fn(&Request) -> ResponseTemplate {
    move |request: &Request| {
        let id = serde_json::from_slice::<Value>(&request.body).unwrap()["id"].clone();
        ResponseTemplate::new(200)
            .set_body_json(json!({"jsonrpc": "2.0", "id": id, "result": result.clone()}))
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn tools_of_an_mcp_server_are_offered_as_it_lists_them() {
    let server = MockServer::start().await;
    let tool =
        |name: &str| json!({"name": name, "description": "d", "inputSchema": {"type": "object"}});
    let text = json!({"content": [{"type": "text", "text": "done"}]});
    for (call, result) in [
        (
            "server/discover",
            json!({"supportedVersions": ["2026-07-28"]}),
        ),
        (
            "tools/list",
            json!({"tools": [tool("turn-on"), tool("other")]}),
        ),
        ("tools/call", text),
    ] {
        Mock::given(method("POST"))
            .and(header("authorization", "Bearer k"))
            .and(body_partial_json(json!({ "method": call })))
            .respond_with(reply(result))
            .mount(&server)
            .await;
    }
    let texts = |tools: Value| {
        let manifest = json!({"title": "Дом по MCP",
            "fields": [{"key": "url", "type": "url", "title": "Адрес", "required": true},
                {"key": "token", "type": "secret", "title": "Токен"}],
            "connections": {"srv": {"type": "mcp", "base_url": "{url}", "allow_private": true,
                "auth": {"secret": "token", "scheme": "Bearer"}}},
            "skills": {"assist": {"title": "Дом", "tools": tools}}});
        BTreeMap::from([(MANIFEST.to_owned(), manifest.to_string())])
    };
    let bench = |tools: Value| {
        Bench::new(Setup {
            folders: vec![("mine", texts(tools))],
            integrations: json!({"mine": {"url": format!("{}/mcp", server.uri())}}),
            secrets: vec![("mine/token", "k")],
            ..Setup::default()
        })
    };
    let some = bench(json!(["srv__turn-on"])).await;
    assert!(some.definition("srv__turn-on").is_none(), "not listed yet");
    some.skills.set().refresh(Some("mine")).await;
    let turn_on = some.definition("srv__turn-on").unwrap();
    assert!(
        turn_on["description"]
            .as_str()
            .unwrap()
            .contains("внешнего MCP-сервера")
    );
    assert!(some.definition("srv__other").is_none());
    assert_eq!(some.skills.set().filler("srv__turn-on"), Category::Action);
    assert_eq!(some.run("srv__turn-on", json!({})).await.unwrap(), "done");
    assert!(some.run("srv__other", json!({})).await.is_err());
    some.skills.reload(some.values.clone(), some.deps.clone());
    assert!(
        some.definition("srv__turn-on").is_some(),
        "the session lives on"
    );

    let all = bench(json!(["srv__*"])).await;
    let told = all.skills.check(CheckAsk {
        id: "mine".into(),
        ..CheckAsk::default()
    });
    let told = told.await.unwrap();
    assert_eq!(
        (&told["ok"], &told["text"]),
        (&json!(true), &json!("Работает, инструментов: 2"))
    );
    assert_eq!(
        told["tools"][0],
        json!({"name": "srv__turn-on", "about": "d"})
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_view_has_what_the_panel_needs() {
    let bench = Bench::new(Setup {
        folders: vec![("weather", copy("weather", &[]))],
        integrations: json!({"night": {"start": "22:00"}, "home_assistant": {"url": "http://x"}}),
        secrets: vec![("home_assistant/token", "s3cret")],
        ..Setup::default()
    })
    .await;
    let view = bench.skills.view();
    assert!(!view.to_string().contains("s3cret"));
    let night = bench.view("night");
    assert_eq!(
        night["values"],
        json!({"start": "22:00"}),
        "only what the user set"
    );
    assert_eq!(night["fields"][0]["default"], "23:00");
    assert_eq!(night["uses"], json!(["device"]));
    assert_eq!(
        bench.view("home_assistant")["secrets"],
        json!({"token": true})
    );
    assert_eq!(bench.view("search")["uses"], json!(["alice", "model"]));
    let routes = view["routes"].as_array().unwrap();
    let news = routes.iter().find(|r| r["id"] == "news").unwrap();
    assert_eq!(
        (&news["folder"], &news["skills"]),
        (&json!("news"), &json!(["news"]))
    );
    assert!(news["rules"][0]["match"].is_string());
    assert_eq!(routes.iter().filter(|r| r["id"] == "device").count(), 5);
}
