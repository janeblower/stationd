use super::*;
use crate::legacy::home::Home;
use crate::legacy::lock;
use stationd_providers::legacy::config::HomeAssistantConnection;
use wiremock::matchers::{body_json, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn host(server: &MockServer, settings: Option<Value>) -> Host {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let token = std::env::temp_dir().join(format!("stationd-ha-{}", uuid::Uuid::new_v4()));
    std::fs::write(&token, "t0k").unwrap();
    let conn = HomeAssistantConnection {
        base_url: server.uri(),
        token_file: token.display().to_string(),
        cache_s: 30,
    };
    let home = Home::new(reqwest::Client::new(), conn, Vec::new());
    Host {
        home: Some(Arc::new(home)),
        settings: settings
            .map(|s| [("lists".to_owned(), s)].into())
            .unwrap_or_default(),
        ..Host::default()
    }
}

async fn items(server: &MockServer, list: &str, items: Value) {
    Mock::given(method("POST"))
        .and(path("/api/services/todo/get_items"))
        .and(query_param("return_response", ""))
        .and(body_json(
            json!({"entity_id": list, "status": ["needs_action"]}),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(
            json!({"changed_states": [], "service_response": {list: {"items": items}}}),
        ))
        .mount(server)
        .await;
}

fn shop() -> Value {
    json!([{"summary": "Молоко 2 л", "uid": "u1"}, {"summary": "Хлеб", "uid": "u2"},
           {"summary": "Ёлка"}])
}

#[tokio::test(flavor = "multi_thread")]
async fn lists_are_read_from_the_chosen_list() {
    let server = MockServer::start().await;
    items(&server, "todo.shopping_list", shop()).await;
    items(&server, "todo.dela", json!([{"summary": "Позвонить"}])).await;
    let out = call("todo_list", host(&server, None), json!({})).await;
    assert_eq!(
        out.unwrap(),
        json!({"list": "todo.shopping_list", "items": ["Молоко 2 л", "Хлеб", "Ёлка"]})
    );
    let dela = Some(json!({"todo_entity": "todo.dela"}));
    let out = call("todo_list", host(&server, dela), json!({"entity": "  "})).await;
    assert_eq!(
        out.unwrap(),
        json!({"list": "todo.dela", "items": ["Позвонить"]})
    );
    let out = call(
        "todo_list",
        host(&server, None),
        json!({"entity": " todo.dela "}),
    )
    .await;
    assert_eq!(out.unwrap()["list"], "todo.dela");
    let err = call(
        "todo_list",
        host(&server, None),
        json!({"entity": "todo.x"}),
    )
    .await;
    assert!(
        err.unwrap_err().starts_with("Home Assistant answered 404"),
        "an unknown list"
    );
    let err = call(
        "todo_list",
        host(&server, None),
        json!({"entity": "light.x"}),
    )
    .await;
    assert_eq!(err.unwrap_err(), "\"light.x\" is not a todo.* list");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_list_the_answer_lacks_is_an_error() {
    let server = MockServer::start().await;
    Mock::given(path("/api/services/todo/get_items"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"service_response": {}})))
        .mount(&server)
        .await;
    let err = call("todo_list", host(&server, None), json!({})).await;
    assert_eq!(
        err.unwrap_err(),
        "Home Assistant has no list todo.shopping_list"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn items_are_added_one_by_one_and_checked() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/services/todo/add_item"))
        .and(body_json(
            json!({"entity_id": "todo.shopping_list", "item": "молоко"}),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .expect(1)
        .mount(&server)
        .await;
    let out = call("todo_add", host(&server, None), json!({"item": " молоко "})).await;
    assert_eq!(
        out.unwrap(),
        json!({"added": "молоко", "list": "todo.shopping_list"})
    );
    let long = "я".repeat(201);
    for (args, error) in [
        (json!({"item": " "}), "item is required".to_owned()),
        (json!({"item": 5}), "item is required".to_owned()),
        (
            json!({ "item": long }),
            "the item is longer than 200 characters".to_owned(),
        ),
        (
            json!({"item": "", "entity": "todo.Bad-1"}),
            "\"todo.Bad-1\" is not a todo.* list".to_owned(),
        ),
        (
            json!({"item": "x", "entity": "todo."}),
            "\"todo.\" is not a todo.* list".to_owned(),
        ),
    ] {
        let err = call("todo_add", host(&server, None), args.clone()).await;
        assert_eq!(err.unwrap_err(), error, "{args}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn items_are_removed_by_any_case_and_part() {
    let server = MockServer::start().await;
    items(&server, "todo.shopping_list", shop()).await;
    for (asked, uid, summary) in [
        ("хлеб", "u2", "Хлеб"),
        ("молоко", "u1", "Молоко 2 л"),
        ("елка", "Ёлка", "Ёлка"),
    ] {
        Mock::given(method("POST"))
            .and(path("/api/services/todo/remove_item"))
            .and(body_json(
                json!({"entity_id": "todo.shopping_list", "item": uid}),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
            .expect(1)
            .mount(&server)
            .await;
        let out = call("todo_remove", host(&server, None), json!({ "item": asked })).await;
        assert_eq!(
            out.unwrap(),
            json!({"removed": summary, "list": "todo.shopping_list"}),
            "{asked}"
        );
    }
    let err = call("todo_remove", host(&server, None), json!({"item": "Сыр"})).await;
    assert_eq!(
        err.unwrap_err(),
        "no item \"Сыр\" in todo.shopping_list; it has [\"Молоко 2 л\", \"Хлеб\", \"Ёлка\"]"
    );
    let err = call("todo_remove", host(&server, None), json!({})).await;
    assert_eq!(err.unwrap_err(), "item is required");
}

fn phones(server: &MockServer, phones: &[&str]) -> Host {
    let host = host(server, None);
    let found = phones.iter().map(|p| (*p).to_owned()).collect();
    *lock(&host.local.phones) = Some(found);
    host
}

#[tokio::test(flavor = "multi_thread")]
async fn the_phone_rings_past_silent_mode() {
    let server = MockServer::start().await;
    let notification = json!({
        "title": "Найди телефон",
        "message": "Колонка ищет этот телефон",
        "data": {
            "ttl": 0,
            "priority": "high",
            "channel": "alarm_stream",
            "push": {"sound": {"name": "default", "critical": 1, "volume": 1.0}}
        }
    });
    for phone in ["mobile_app_phone", "mobile_app_tablet"] {
        Mock::given(method("POST"))
            .and(path(format!("/api/services/notify/{phone}")))
            .and(body_json(&notification))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
            .expect(1)
            .mount(&server)
            .await;
    }
    let only = phones(&server, &["mobile_app_phone"]);
    let out = call("find_phone", only, json!({})).await;
    assert_eq!(out.unwrap(), json!({"ringing": "mobile_app_phone"}));
    let two = || phones(&server, &["mobile_app_phone", "mobile_app_tablet"]);
    let out = call("find_phone", two(), json!({"phone": "mobile_app_tablet"})).await;
    assert_eq!(out.unwrap(), json!({"ringing": "mobile_app_tablet"}));
    let err = call("find_phone", two(), json!({})).await.unwrap_err();
    assert_eq!(
        err,
        "several phones: [\"mobile_app_phone\", \"mobile_app_tablet\"]; ask the user which"
    );
    let err = call("find_phone", two(), json!({"phone": "watch"})).await;
    assert_eq!(
        err.unwrap_err(),
        "no phone \"watch\"; known: [\"mobile_app_phone\", \"mobile_app_tablet\"]"
    );
    let err = call("find_phone", phones(&server, &[]), json!({})).await;
    assert_eq!(err.unwrap_err(), "several phones: []; ask the user which");
}
