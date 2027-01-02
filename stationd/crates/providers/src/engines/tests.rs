use stationd_helpers::testing::temp_dir;
use tokio::sync::mpsc;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;
use crate::RouteState;
use crate::api::tests::answering;
use crate::fallback::Chain;

fn settings(value: Value) -> Settings {
    let list = |name: &str| value[name].as_array().cloned().unwrap_or_default();
    let read = "a route";
    Settings {
        providers: serde_json::from_value(value["providers"].clone()).expect("providers"),
        models: serde_json::from_value(list("models").into()).expect(read),
        hearing: serde_json::from_value(list("hearing").into()).expect(read),
        voices: serde_json::from_value(list("voices").into()).expect(read),
    }
}

/// Engines whose providers have the `keys`.
fn engines(value: Value, keys: &[(&str, &str)]) -> Engines {
    let dir = temp_dir("engines");
    let kept = dir.join("keys/providers");
    std::fs::create_dir_all(&kept).unwrap();
    for (id, key) in keys {
        std::fs::write(kept.join(id), format!("{key}\n")).unwrap();
    }
    Engines::new(settings(value), &dir, None)
}

fn own(server: &MockServer) -> Value {
    json!({"preset": "openai-compatible", "url": server.uri()})
}

fn models(list: &ModelList) -> Vec<&str> {
    list.models.iter().map(|m| m.id.as_str()).collect()
}

fn wrong_field(asked: Result<ModelList, AskError>) -> &'static str {
    match asked {
        Err(AskError::Field { field, .. }) => field,
        other => panic!("{other:?}"),
    }
}

fn page(id: &str) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({"data": [{ "id": id }]}))
}

async fn asked(server: &MockServer) -> usize {
    server.received_requests().await.unwrap().len()
}

#[tokio::test]
async fn a_saved_key_goes_only_to_its_own_address() {
    let (home, elsewhere) = (answering(page("x")).await, answering(page("y")).await);
    let e = engines(
        json!({"providers": {"home": own(&home)}}),
        &[("home", "k3y")],
    );
    let ask = |url: Option<String>, key: Option<&str>| ListAsk {
        provider: Some("home".into()),
        url,
        key: key.map(Secret::new),
        ..ListAsk::default()
    };
    assert_eq!(models(&e.models(&ask(None, None)).await.unwrap()), ["x"]);
    let sent = &home.received_requests().await.unwrap()[0];
    assert_eq!(sent.headers["authorization"], "Bearer k3y");

    let moved = ask(Some(elsewhere.uri()), None);
    assert_eq!(wrong_field(e.models(&moved).await), "key");
    let as_another = ListAsk {
        preset: Some("openrouter".into()),
        ..moved
    };
    assert_eq!(wrong_field(e.models(&as_another).await), "key");
    assert_eq!(asked(&elsewhere).await, 0);
    let list = e.models(&ask(Some(elsewhere.uri()), Some("new"))).await;
    assert_eq!(models(&list.unwrap()), ["y"]);
    let sent = &elsewhere.received_requests().await.unwrap()[0];
    assert_eq!(sent.headers["authorization"], "Bearer new");
}

#[tokio::test]
async fn what_is_typed_wrong_is_named() {
    let e = engines(json!({"providers": {}}), &[]);
    let ask = |preset: &str, url: Option<&str>, key: Option<&str>| ListAsk {
        preset: Some(preset.into()),
        url: url.map(Into::into),
        key: key.map(Secret::new),
        ..ListAsk::default()
    };
    let field = async |a: ListAsk| wrong_field(e.models(&a).await);
    assert_eq!(field(ask("openrouter", None, None)).await, "key");
    assert_eq!(field(ask("openrouter", None, Some(" "))).await, "key");
    assert_eq!(field(ask("openrouter", None, Some("ключ"))).await, "key");
    assert_eq!(field(ask("openai-compatible", None, None)).await, "url");
    assert_eq!(field(ask("wyoming", Some("nas"), None)).await, "url");
    let dead = Some("http://127.0.0.1:1");
    assert_eq!(field(ask("openai-compatible", dead, None)).await, "url");
    let refusing = answering(ResponseTemplate::new(401)).await.uri();
    let refused = ask("openai-compatible", Some(&refusing), Some("bad"));
    assert_eq!(field(refused).await, "key");
    let unknown = e.models(&ask("nobody", None, None)).await;
    assert!(matches!(unknown, Err(AskError::Remote(_))));
}

#[tokio::test]
async fn a_list_for_anybody_does_not_prove_a_new_key() {
    let server = MockServer::start().await;
    Mock::given(path("/v1/key"))
        .and(header("authorization", "Bearer good"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data": {}})))
        .mount(&server)
        .await;
    Mock::given(path("/v1/key"))
        .respond_with(ResponseTemplate::new(401))
        .with_priority(9)
        .mount(&server)
        .await;
    Mock::given(path("/v1/models"))
        .respond_with(page("x"))
        .mount(&server)
        .await;
    let e = engines(json!({"providers": {}}), &[]);
    let ask = |key: &str| ListAsk {
        preset: Some("openrouter".into()),
        url: Some(format!("{}/v1", server.uri())),
        key: Some(Secret::new(key)),
        ..ListAsk::default()
    };
    assert_eq!(wrong_field(e.models(&ask("bad")).await), "key");
    assert_eq!(models(&e.models(&ask("good")).await.unwrap()), ["x"]);
}

#[tokio::test]
async fn lists_are_kept_and_an_old_one_is_better_than_none() {
    let server = MockServer::start().await;
    Mock::given(path("/v1/models"))
        .respond_with(page("x"))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    let e = engines(json!({"providers": {"home": own(&server)}}), &[]);
    let mut ask = ListAsk {
        provider: Some("home".into()),
        ..ListAsk::default()
    };
    e.models(&ask).await.unwrap();
    assert!(!e.models(&ask).await.unwrap().stale);
    assert_eq!(asked(&server).await, 1);
    Mock::given(path("/v1/models"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&server)
        .await;
    ask.refresh = true;
    let list = e
        .renew(e.0.settings.clone(), None)
        .models(&ask)
        .await
        .unwrap();
    assert!(list.stale);
    assert_eq!(models(&list), ["x"]);
}

#[tokio::test]
async fn a_model_is_tried_with_a_tool_and_as_it_will_be_asked() {
    let body = "data: {\"type\": \"content_block_delta\", \"delta\": \
                {\"type\": \"text_delta\", \"text\": \"Привет!\"}}\n\n";
    let answer = ResponseTemplate::new(200).set_body_raw(body, "text/event-stream");
    let server = answering(answer).await;
    let e = engines(json!({"providers": {"home": own(&server)}}), &[]);
    let ask = ListAsk {
        provider: Some("home".into()),
        ..ListAsk::default()
    };
    let model = json!({"id": "m", "wire": "messages", "extra": {"thinking": {"type": "disabled"}}});
    let model: Model = serde_json::from_value(model).unwrap();
    assert_eq!(e.try_model(&ask, &model).await, Ok("Привет!".into()));
    let sent = &server.received_requests().await.unwrap()[0];
    assert_eq!(sent.url.path(), "/v1/messages");
    let sent: Value = sent.body_json().unwrap();
    assert_eq!(sent["thinking"]["type"], "disabled");
    assert_eq!(sent["tools"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn routes_that_cannot_answer_cost_no_request() {
    let server = answering(ResponseTemplate::new(200)).await;
    let config = json!({"providers": {
        "home": own(&server), "openrouter": {}, "vosk": {"url": "ws://127.0.0.1:1"},
        "typo": {}, "home_assistant": {}}});
    let e = engines(config, &[]);
    let chat = async |provider: &str| {
        let route = json!({"provider": provider, "model": "m"});
        let route = serde_json::from_value(route).unwrap();
        e.chat(&route, &[], &[], &mut |_| {}).await.unwrap_err()
    };
    let no_key = chat("openrouter").await;
    assert!(matches!(no_key, ProviderError::Status { status: 401, .. }));
    assert!(matches!(chat("vosk").await, ProviderError::BadResponse(_)));
    for id in ["typo", "nobody", "home_assistant"] {
        assert!(
            matches!(chat(id).await, ProviderError::Transport(_)),
            "{id}"
        );
    }
    assert_eq!(asked(&server).await, 0);
}

#[tokio::test]
async fn silence_is_no_answer_and_a_prefix_goes_before_the_text() {
    let server = MockServer::start().await;
    Mock::given(path("/v1/audio/transcriptions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"text": " "})))
        .mount(&server)
        .await;
    Mock::given(path("/v1/audio/speech"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes([0, 0]))
        .mount(&server)
        .await;
    let e = engines(json!({"providers": {"home": own(&server)}}), &[]);
    let route = serde_json::from_value(json!({"provider": "home"})).unwrap();
    assert_eq!(
        e.hear(&route, &[0; 160], None).await,
        Err(ProviderError::NoSpeech)
    );
    let route = json!({"provider": "home", "prefix": "[whispers]"});
    let route = serde_json::from_value(route).unwrap();
    let (out, _sound) = mpsc::unbounded_channel();
    e.speak(&route, "Привет", true, &out).await.unwrap();
    let sent: Value = server.received_requests().await.unwrap()[1]
        .body_json()
        .unwrap();
    assert_eq!(sent["input"], "[whispers] Привет");
}

/// OpenRouter at a server that says `credits` are bought and all spent.
async fn broke() -> (MockServer, Engines) {
    let server = MockServer::start().await;
    let credits = json!({"data": {"total_credits": 5, "total_usage": 5}});
    Mock::given(path("/v1/credits"))
        .respond_with(ResponseTemplate::new(200).set_body_json(credits))
        .mount(&server)
        .await;
    Mock::given(path("/v1/key"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data": {"limit": 1}})))
        .mount(&server)
        .await;
    let config = json!({
        "providers": {"openrouter": {"url": format!("{}/v1", server.uri())}},
        "models": [{"provider": "openrouter", "model": "paid"},
                   {"provider": "openrouter", "model": "x:free"}]});
    let e = engines(config, &[("openrouter", "k3y")]);
    e.0.check_accounts().await;
    (server, e)
}

#[tokio::test]
async fn without_money_only_free_models_are_asked() {
    let (server, e) = broke().await;
    let before = asked(&server).await;
    let [paid, free] = [0, 1].map(|i| e.0.settings.models[i].clone());
    let answer = e.chat(&paid, &[], &[], &mut |_| {}).await;
    assert_eq!(answer, Err(ProviderError::NoCredits));
    assert_eq!(asked(&server).await, before);
    let answer = e.chat(&free, &[], &[], &mut |_| {}).await;
    assert!(matches!(
        answer,
        Err(ProviderError::Status { status: 404, .. })
    ));
    assert_eq!(asked(&server).await, before + 1);

    let status = &e.status()[0];
    assert_eq!(
        (status.balance, status.state),
        (Some(0.0), RouteState::NoMoney)
    );
    assert_eq!(status.limits, Some(json!({"limit": 1})));
}

#[tokio::test]
async fn an_account_without_money_is_asked_about_again_soon() {
    let (server, e) = broke().await;
    let before = asked(&server).await;
    e.0.check_accounts().await;
    assert_eq!(asked(&server).await, before + 2, "the key and its credits");

    server.reset().await;
    let answer = |body| ResponseTemplate::new(200).set_body_json(json!({ "data": body }));
    let paid = answer(json!({"total_credits": 9, "total_usage": 5}));
    Mock::given(path("/v1/credits"))
        .respond_with(paid)
        .mount(&server)
        .await;
    Mock::given(path("/v1/key"))
        .respond_with(answer(json!({})))
        .mount(&server)
        .await;
    e.0.check_accounts().await;
    assert_eq!(e.status()[0].balance, Some(4.0));
    assert!(!e.0.due("openrouter"), "all is well for ten minutes");
}

#[tokio::test]
async fn the_view_tells_states_and_never_a_key() {
    let config = json!({
        "providers": {"openrouter": {}, "groq": {}, "home": {"preset": "openai-compatible",
                      "url": "nas:1"}, "vosk": {}},
        "models": [{"provider": "openrouter", "model": "a"}, {"provider": "groq", "model": "b"},
                   {"provider": "home", "model": "c"}, {"provider": "alice", "model": ""}],
        "hearing": [{"provider": "home"}, {"provider": "nobody"}],
        "voices": [{"provider": "groq"}]});
    let e = engines(config, &[("openrouter", "s3cret")]);
    let refused = ProviderError::Status {
        status: 401,
        body: "no".into(),
    };
    for (route, outcome) in [
        ("openrouter/a", Some(refused)),
        ("home/c", None),
        ("home", Some(ProviderError::Timeout)),
    ] {
        let mut chain = Chain::new(vec![(route.into(), ())], e.cooldowns());
        chain.next();
        match outcome {
            Some(err) => chain.failed(err),
            None => drop(chain.done(())),
        }
    }
    let view = e.view();
    let states: Vec<&Value> = view["models"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| &m["state"])
        .collect();
    assert_eq!(states, ["bad_key", "bad_key", "ok", "unknown"]);
    assert_eq!(view["models"][0]["rest_s"], 299);
    assert_eq!(view["models"][1]["text"], "Нет ключа");
    assert_eq!(view["models"][3]["provider_title"], "Алиса");
    let home = &view["providers"][1];
    assert_eq!(
        (&home["title"], &home["state"]),
        (&json!("Свой сервер (nas:1)"), &json!("ok"))
    );
    assert_eq!(
        view["presets"].as_array().unwrap().len(),
        crate::PRESETS.len()
    );
    assert_eq!(view["presets"][0]["needs"], json!(["key"]));
    assert!(!view.to_string().contains("s3cret"));

    let problems = e.problems();
    let told = |part: &str| problems.iter().any(|p| p.contains(part));
    assert!(
        told("Vosk: Нужен адрес") && told("«nobody» не настроен"),
        "{problems:?}"
    );
    assert!(told("Groq не умеет говорить"), "{problems:?}");
    assert_eq!(problems.len(), 3, "{problems:?}");
}

#[tokio::test]
async fn a_new_key_ends_the_rest_of_its_provider() {
    let config = json!({"providers": {"openrouter": {}, "groq": {}}});
    let e = engines(config, &[("openrouter", "old"), ("groq", "same")]);
    let now = Instant::now();
    for route in ["openrouter/a", "groq/b"] {
        e.cooldowns()
            .record(route, Err(&ProviderError::NoCredits), now);
    }
    std::fs::write(e.0.dir.join("keys/providers/openrouter"), "new").unwrap();
    let e = e.renew(e.0.settings.clone(), None);
    assert!(!e.cooldowns().is_cooling("openrouter/a", now));
    assert!(e.cooldowns().is_cooling("groq/b", now));
}

#[tokio::test]
async fn only_providers_in_use_are_kept_warm_and_get_no_key() {
    let (used, idle) = (MockServer::start().await, MockServer::start().await);
    Mock::given(method("HEAD"))
        .respond_with(ResponseTemplate::new(405))
        .mount(&used)
        .await;
    let config = json!({"providers": {"used": own(&used), "idle": own(&idle)},
                        "voices": [{"provider": "used"}, {"provider": "used", "voice": "x"}]});
    let e = engines(config, &[("used", "k3y")]);
    e.0.warm_up().await;
    let heads = used.received_requests().await.unwrap();
    assert_eq!(heads.len(), 1);
    assert!(!heads[0].headers.contains_key("authorization"));
    assert_eq!(asked(&idle).await, 0);
}

#[test]
fn a_key_of_another_service_does_not_go_to_google() {
    let providers = json!({"providers": {"gemini": {}, "openai": {}}});
    let engines = engines(providers, &[("gemini", "k3y"), ("openai", "k3y")]);
    assert!(!engines.live_endpoint("gemini", None).unwrap().bearer);
    assert!(engines.live_endpoint("openai", None).is_err());
    assert!(engines.live_endpoint("openai", Some(" ")).is_err());
    let own = engines.live_endpoint("openai", Some("wss://gate.example/live"));
    assert!(own.unwrap().bearer);
    assert!(engines.live_endpoint("none", None).is_err());
}
