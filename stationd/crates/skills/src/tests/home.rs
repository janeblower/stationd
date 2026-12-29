//! Home Assistant: what voice sees and what it may do.

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::net::TcpStream;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use wiremock::matchers::{body_json, header, method, path, query_param};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

use super::{Bench, Setup, folder_with};

const TOKEN: &str = "t0k";

/// Home Assistant with its REST API and its websocket on one address, as the
/// real one has them: requests of the REST API go on to a mock.
struct Fake {
    rest: MockServer,
    url: String,
}

impl Fake {
    async fn start() -> Self {
        let rest = MockServer::start().await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let to = *rest.address();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(answer(stream, to));
            }
        });
        Self { rest, url }
    }

    async fn on(&self, at: &str, body: Value) {
        Mock::given(path(at))
            .and(header("authorization", format!("Bearer {TOKEN}").as_str()))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(&self.rest)
            .await;
    }

    /// Eight entities; the bedroom has an area.
    async fn states(&self) {
        let entity = |id: &str, name: &str, state: &str| json!({"entity_id": id, "state": state, "attributes": {"friendly_name": name}});
        let states = json!([
            entity("light.bedroom", "Люстра", "off"),
            entity("light.kitchen", "Свет на кухне", "on"),
            entity("sensor.bedroom_t", "Температура", "21.5"),
            entity("light.hall_bulb", "Лампа в зале", "on"),
            entity("switch.hall_relay", "Реле в зале", "on"),
            entity("script.movie", "Кино", "off"),
            entity(
                "switch.zigbee2mqtt_bridge_permit_join",
                "Bridge Permit join",
                "off"
            ),
            entity("sensor.bedroom_t_battery", "Температура батарея", "90"),
            entity("todo.shopping_list", "Покупки", "2")
        ]);
        self.on("/api/states", states).await;
        self.on("/api/", json!({})).await;
        Mock::given(path("/api/template"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_string("light.bedroom\tСпальня\nlight.kitchen\t\n"),
            )
            .mount(&self.rest)
            .await;
    }

    async fn posted(&self) -> usize {
        let all = self.rest.received_requests().await.unwrap();
        let services = |r: &&Request| r.url.path().starts_with("/api/services/");
        all.iter().filter(services).count()
    }

    /// With every skill of the folder on.
    async fn bench(&self) -> Bench {
        self.bench_with(TOKEN, json!({})).await
    }

    async fn bench_with(&self, token: &'static str, more: Value) -> Bench {
        let mut own = json!({"url": self.url});
        for (key, value) in more.as_object().unwrap() {
            own[key] = value.clone();
        }
        Bench::new(Setup {
            integrations: json!({ "home_assistant": own }),
            secrets: vec![("home_assistant/token", token)],
            ..Setup::default()
        })
        .await
    }
}

/// A websocket request is answered here, any other is passed on.
async fn answer(stream: TcpStream, rest: std::net::SocketAddr) {
    let mut head = [0; 1024];
    let read = stream.peek(&mut head).await.unwrap();
    if String::from_utf8_lossy(&head[..read]).contains("/api/websocket") {
        return answer_registry(stream).await;
    }
    let (mut from, mut to) = (stream, TcpStream::connect(rest).await.unwrap());
    let _ = tokio::io::copy_bidirectional(&mut from, &mut to).await;
}

async fn next(ws: &mut WebSocketStream<TcpStream>) -> Value {
    let message = ws.next().await.unwrap().unwrap();
    serde_json::from_str(message.to_text().unwrap()).unwrap()
}

/// Lists the permit-join switch as a config entity and a sensor as diagnostic;
/// of the hall, the relay is hidden and the bulb is not exposed to Assist.
async fn answer_registry(stream: TcpStream) {
    let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
    let text = |v: Value| Message::text(v.to_string());
    ws.send(text(json!({"type": "auth_required"})))
        .await
        .unwrap();
    if next(&mut ws).await != json!({"type": "auth", "access_token": TOKEN}) {
        ws.send(text(json!({"type": "auth_invalid"})))
            .await
            .unwrap();
        return;
    }
    ws.send(text(json!({"type": "auth_ok"}))).await.unwrap();
    for _ in 0..2 {
        let request = next(&mut ws).await;
        let result = match request["type"].as_str() {
            Some("config/entity_registry/list_for_display") => json!({
                "entity_categories": {"0": "config", "1": "diagnostic"},
                "entities": [
                    {"ei": "light.bedroom"},
                    {"ei": "light.kitchen"},
                    {"ei": "light.hall_bulb"},
                    {"ei": "switch.hall_relay", "hb": true},
                    {"ei": "switch.zigbee2mqtt_bridge_permit_join", "ec": 0},
                    {"ei": "sensor.bedroom_t_battery", "ec": 1},
                    {"ei": "todo.shopping_list"}
                ]
            }),
            Some("homeassistant/expose_entity/list") => json!({"exposed_entities": {
                "light.bedroom": {"conversation": true},
                "light.kitchen": {"conversation": true},
                "switch.hall_relay": {"conversation": true}
            }}),
            other => panic!("unexpected request {other:?}"),
        };
        let reply = json!({"id": request["id"], "type": "result", "success": true,
            "result": result});
        ws.send(text(reply)).await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn entities_are_found_by_words_and_the_hidden_ones_are_not() {
    let home = Fake::start().await;
    home.states().await;
    let bench = home.bench().await;
    let find = |args: Value| bench.run("ha_find", args);
    assert_eq!(
        find(json!({"query": "свет в спальне"})).await.unwrap(),
        json!({"found": 2, "entities": [
            "light.bedroom | Люстра | off | Спальня",
            "light.kitchen | Свет на кухне | on | "
        ]})
    );
    assert_eq!(find(json!({"domain": "light"})).await.unwrap()["found"], 2);
    for none in ["гараж", "permit батарея", "зале"] {
        let found = find(json!({ "query": none })).await.unwrap();
        assert_eq!(found["found"], 0, "{none}");
    }
    let asked = home.rest.received_requests().await.unwrap();
    let states = asked.iter().filter(|r| r.url.path() == "/api/states");
    assert_eq!(states.count(), 1, "the list is kept for a while");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_call_names_its_targets_and_takes_no_others_in_the_data() {
    let home = Fake::start().await;
    Mock::given(method("POST"))
        .and(path("/api/services/light/turn_on"))
        .and(header("authorization", "Bearer t0k"))
        .and(body_json(json!({
            "entity_id": ["light.bedroom", "light.kitchen"], "brightness_pct": 40
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {"entity_id": "light.kitchen", "state": "on", "attributes": {}}
        ])))
        .expect(1)
        .mount(&home.rest)
        .await;
    let bench = home.bench().await;
    let args = json!({"domain": "light", "service": "turn_on",
        "entity_id": ["light.bedroom", "light.kitchen"],
        "data": {"brightness_pct": 40, "area_id": "everything"}});
    assert_eq!(
        bench.run("ha_call", args).await.unwrap(),
        json!({"ok": true, "targets": 2, "changed": [
            {"entity_id": "light.kitchen", "state": "on"}
        ]})
    );
    assert!(bench.skills.set().settles("ha_call"));
}

#[tokio::test(flavor = "multi_thread")]
async fn what_voice_may_not_touch_is_refused() {
    let home = Fake::start().await;
    let bench = home.bench().await;
    for (domain, service, target) in [
        ("homeassistant", "restart", json!("light.a")),
        ("lock", "unlock", json!("lock.door")),
        ("light", "turn_on", json!("lock.door")),
        ("light", "../../config", json!("light.a")),
        ("light", "turn_on", json!("light/../x")),
        ("light", "turn_on", json!(["light.a", "lock.door"])),
        ("light", "turn_on", json!([])),
        (
            "switch",
            "turn_on",
            json!("switch.zigbee2mqtt_bridge_permit_join"),
        ),
        ("switch", "turn_on", json!("switch.lamp_do_not_disturb")),
        ("todo", "add_item", json!("todo.shopping_list")),
        ("notify", "mobile_app_phone", json!("light.a")),
    ] {
        let args = json!({"domain": domain, "service": service, "entity_id": target});
        assert!(bench.run("ha_call", args.clone()).await.is_err(), "{args}");
    }
    assert!(
        bench
            .run("ha_state", json!({"entity_id": "../config"}))
            .await
            .is_err()
    );
    assert_eq!(home.posted().await, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn domains_are_those_of_the_enabled_skills_that_list_the_tool() {
    let home = Fake::start().await;
    home.on("/api/services/light/turn_on", json!([])).await;
    home.on("/api/services/cover/open_cover", json!([])).await;
    let mut bench = home.bench_with(TOKEN, json!({"domains": ["cover"]})).await;
    let light = || json!({"domain": "light", "service": "turn_on", "entity_id": "light.a"});
    let cover = json!({"domain": "cover", "service": "open_cover", "entity_id": "cover.a"});
    bench.run("ha_call", light()).await.unwrap();
    bench.run("ha_call", cover).await.unwrap();
    let fan = json!({"domain": "fan", "service": "turn_on", "entity_id": "fan.a"});
    assert!(bench.run("ha_call", fan).await.is_err(), "not in the field");
    bench.values.skills.insert("light".into(), false);
    bench
        .skills
        .reload(bench.values.clone(), bench.deps.clone());
    let err = bench.run("ha_call", light()).await.unwrap_err();
    assert_eq!(err, "domain \"light\" may not be controlled by voice");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_foreign_folder_gets_only_the_domains_it_declares() {
    let home = Fake::start().await;
    home.on("/api/services/light/turn_on", json!([])).await;
    let script = "ha_call(args.domain, \"turn_on\", args.domain + \".a\", ())";
    let root = json!({"skills": {"probe": {"title": "p", "tools": ["probe"],
        "ha_domains": ["light", "shell_command"]}}});
    let mut setup = Setup {
        folders: vec![(
            "probe",
            folder_with("probe", script, json!({"uses": ["home_assistant"]}), root),
        )],
        ..Setup::default()
    };
    setup.integrations = json!({"home_assistant": {"url": home.url}});
    setup.secrets = vec![("home_assistant/token", TOKEN)];
    let bench = Bench::new(setup).await;
    bench
        .run("probe", json!({"domain": "light"}))
        .await
        .unwrap();
    for domain in ["switch", "shell_command"] {
        let err = bench.run("probe", json!({ "domain": domain })).await;
        assert!(
            err.unwrap_err().contains("may not be controlled"),
            "{domain}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_model_reads_what_it_may_control() {
    let home = Fake::start().await;
    home.states().await;
    let services = json!([{"domain": "script", "services": {
        "turn_on": {}, "reload": {},
        "movie": {"name": "Вечернее кино", "description": "Гасит свет", "fields": {
            "level": {"required": true, "description": "Яркость"}, "delay": {}}}
    }}]);
    home.on("/api/services", services).await;
    let bench = home.bench_with(TOKEN, json!({"domains": []})).await;
    bench.refresh().await;
    let about = |tool: &str| {
        let d = bench.definition(tool).unwrap();
        d["description"].as_str().unwrap().to_owned()
    };
    let call = about("ha_call");
    assert!(
        call.ends_with(
            "Allowed domains: light, scene, script, switch.\n\
             Controllable entities by area, entity_id (name):\n\
             Спальня: light.bedroom (Люстра)\nlight.kitchen (Свет на кухне), script.movie (Кино)"
        ),
        "{call}"
    );
    assert!(
        call.contains("light turn_on with data") && !call.contains("climate"),
        "{call}"
    );
    let script = about("run_script");
    assert!(
        script.ends_with("movie: Вечернее кино. Гасит свет; fields: delay, level* (Яркость)"),
        "{script}"
    );
    let known = &bench.definition("run_script").unwrap()["parameters"]["properties"]["script"];
    assert_eq!(known["enum"], json!(["movie"]));
    let list = &bench.definition("todo_add").unwrap()["parameters"]["properties"]["entity"];
    assert_eq!(
        list["description"],
        "A todo.* list; without it todo.shopping_list, the shopping list. \
         Lists: todo.shopping_list (Покупки)"
    );
    assert_eq!(
        bench.view("home_assistant")["tools"][7]["held"],
        "в Home Assistant нет телефона с приложением (notify.mobile_app_*)"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn scripts_are_started_or_waited_for() {
    let home = Fake::start().await;
    Mock::given(path("/api/services/script/turn_on"))
        .and(body_json(
            json!({"entity_id": ["script.movie"], "variables": {"level": 5}}),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .expect(1)
        .mount(&home.rest)
        .await;
    Mock::given(path("/api/services/script/ask"))
        .and(query_param("return_response", ""))
        .and(body_json(json!({"what": "x"})))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"service_response": {"t": 21}})),
        )
        .expect(1)
        .mount(&home.rest)
        .await;
    let scripts = json!({"movie": {}, "ask": {}, "x_permit_join": {}});
    home.on(
        "/api/services",
        json!([{"domain": "script", "services": scripts}]),
    )
    .await;
    let bench = home
        .bench_with(TOKEN, json!({"wait_for": ["script.ask"]}))
        .await;
    let run = |args: Value| bench.run("run_script", args);
    let out = run(json!({"script": "movie", "fields": {"level": 5}})).await;
    assert_eq!(out.unwrap(), json!({"ok": true, "started": "script.movie"}));
    let out = run(json!({"script": "ask", "fields": {"what": "x"}})).await;
    assert_eq!(out.unwrap(), json!({"ok": true, "response": {"t": 21}}));
    assert!(run(json!({"script": "x_permit_join"})).await.is_err());
    let made_up = run(json!({"script": "moive"})).await.unwrap_err();
    assert_eq!(made_up, "Home Assistant has no script moive");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_state_is_bounded() {
    let home = Fake::start().await;
    let long = json!({"state": "21.5", "attributes": {"long": "я".repeat(2_000)}});
    home.on("/api/states/sensor.t", long).await;
    let short = json!({"state": "on", "attributes": {"rgb": [1.5, 2]}});
    home.on("/api/states/light.a", short).await;
    let bench = home.bench().await;
    let state = |id: &str| bench.run("ha_state", json!({ "entity_id": id }));
    let text = state("sensor.t").await.unwrap();
    assert_eq!(text.as_str().unwrap().chars().count(), 1_500);
    assert_eq!(
        state("light.a").await.unwrap(),
        "state: \"on\"; attributes: {\"rgb\":[1.5,2]}"
    );
    let err = state("light.gone").await.unwrap_err();
    assert!(err.starts_with("Home Assistant answered 404"), "{err}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_missing_or_wrong_token_is_told() {
    let home = Fake::start().await;
    let refused = ResponseTemplate::new(401);
    Mock::given(method("GET"))
        .respond_with(refused)
        .mount(&home.rest)
        .await;
    let bench = home.bench_with("wrong", json!({})).await;
    bench.refresh().await;
    let view = bench.view("home_assistant");
    assert_eq!(
        (&view["state"], &view["text"]),
        (&json!("down"), &json!("Home Assistant не принял токен"))
    );
    assert!(
        bench.names().contains(&"ha_call".into()),
        "it stays on offer"
    );
    let asked = home.rest.received_requests().await.unwrap().len();
    let err = bench.run("ha_find", json!({})).await.unwrap_err();
    assert_eq!(
        err, "Home Assistant не принял токен",
        "at once, with no request"
    );
    assert_eq!(home.rest.received_requests().await.unwrap().len(), asked);

    let bench = home.bench_with("", json!({})).await;
    assert!(!bench.names().contains(&"ha_call".into()));
    assert_eq!(bench.view("home_assistant")["state"], "setup");
}

async fn items(home: &Fake, list: &str, items: Value) {
    Mock::given(path("/api/services/todo/get_items"))
        .and(query_param("return_response", ""))
        .and(body_json(
            json!({"entity_id": [list], "status": ["needs_action"]}),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(
            json!({"changed_states": [], "service_response": {list: {"items": items}}}),
        ))
        .mount(&home.rest)
        .await;
}

fn shop() -> Value {
    json!([{"summary": "Молоко 2 л", "uid": "u1"}, {"summary": "Хлеб", "uid": "u2"},
           {"summary": "Ёлка"}])
}

#[tokio::test(flavor = "multi_thread")]
async fn lists_are_read_and_changed() {
    let home = Fake::start().await;
    items(&home, "todo.shopping_list", shop()).await;
    items(&home, "todo.dela", json!([{"summary": "Позвонить"}])).await;
    let bench = home.bench().await;
    assert_eq!(
        bench.run("todo_list", json!({})).await.unwrap(),
        json!({"list": "todo.shopping_list", "items": ["Молоко 2 л", "Хлеб", "Ёлка"]})
    );
    let err = bench.run("todo_list", json!({"entity": "light.x"})).await;
    assert_eq!(
        err.unwrap_err(),
        "domain \"light\" may not be controlled by voice"
    );
    let dela = home
        .bench_with(TOKEN, json!({"todo_entity": "todo.dela"}))
        .await;
    let out = dela
        .run("todo_list", json!({"entity": "  "}))
        .await
        .unwrap();
    assert_eq!(out, json!({"list": "todo.dela", "items": ["Позвонить"]}));

    let post = |service: &str, item: &str| {
        Mock::given(path(format!("/api/services/todo/{service}")))
            .and(body_json(
                json!({"entity_id": ["todo.shopping_list"], "item": item}),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
            .expect(1)
    };
    post("add_item", "сыр").mount(&home.rest).await;
    let out = bench
        .run("todo_add", json!({"item": " сыр "}))
        .await
        .unwrap();
    assert_eq!(out, json!({"added": "сыр", "list": "todo.shopping_list"}));
    for (asked, uid, summary) in [
        ("хлеб", "u2", "Хлеб"),
        ("молоко", "u1", "Молоко 2 л"),
        ("елка", "Ёлка", "Ёлка"),
    ] {
        post("remove_item", uid).mount(&home.rest).await;
        let out = bench
            .run("todo_remove", json!({ "item": asked }))
            .await
            .unwrap();
        assert_eq!(out["removed"], summary, "{asked}");
    }
    for (tool, args, error) in [
        ("todo_add", json!({"item": " "}), "item is required"),
        (
            "todo_add",
            json!({"item": "я".repeat(201)}),
            "the item is longer than 200 characters",
        ),
        (
            "todo_remove",
            json!({"item": "Сыр"}),
            "no item \"Сыр\" in todo.shopping_list; it has [\"Молоко 2 л\", \"Хлеб\", \"Ёлка\"]",
        ),
    ] {
        let err = bench.run(tool, args.clone()).await.unwrap_err();
        assert_eq!(err, error, "{tool} {args}");
    }
}

async fn phones(names: &[&str]) -> (Fake, Bench) {
    let home = Fake::start().await;
    let mut services = json!({"persistent_notification": {}});
    for name in names {
        services[*name] = json!({});
    }
    let services = json!([{"domain": "notify", "services": services},
        {"domain": "light", "services": {"mobile_app_x": {}}}]);
    home.on("/api/services", services).await;
    let bench = home.bench().await;
    (home, bench)
}

#[tokio::test(flavor = "multi_thread")]
async fn the_phone_rings_past_silent_mode() {
    let (home, bench) = phones(&["mobile_app_phone"]).await;
    Mock::given(path("/api/services/notify/mobile_app_phone"))
        .and(body_json(json!({
            "title": "Найди телефон",
            "message": "Колонка ищет этот телефон",
            "data": {
                "ttl": 0,
                "priority": "high",
                "channel": "alarm_stream",
                "push": {"sound": {"name": "default", "critical": 1, "volume": 1.0}}
            }
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .expect(1)
        .mount(&home.rest)
        .await;
    let out = bench.run("find_phone", json!({})).await.unwrap();
    assert_eq!(out, json!({"ringing": "mobile_app_phone"}));

    let (_home, bench) = phones(&["mobile_app_phone", "mobile_app_tablet"]).await;
    let err = bench.run("find_phone", json!({})).await.unwrap_err();
    assert_eq!(
        err,
        "several phones: [\"mobile_app_phone\", \"mobile_app_tablet\"]; ask the user which"
    );
    let err = bench
        .run("find_phone", json!({"phone": "watch"}))
        .await
        .unwrap_err();
    assert!(err.starts_with("no phone \"watch\"; known: "), "{err}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_list_does_not_take_the_tools_away() {
    let home = Fake::start().await;
    home.on("/api/", json!({})).await;
    let bench = home.bench().await;
    bench.refresh().await;
    assert_eq!(bench.view("home_assistant")["state"], "ok");
    for tool in ["ha_call", "todo_add", "run_script", "find_phone"] {
        assert!(bench.names().contains(&tool.to_owned()), "{tool}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn lists_need_no_exposure_to_assist() {
    let home = Fake::start().await;
    home.states().await;
    let bench = home.bench().await;
    let found = bench.run("ha_find", json!({"domain": "todo"})).await;
    assert_eq!(found.unwrap()["found"], 1);
}
