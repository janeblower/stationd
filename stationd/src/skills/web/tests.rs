use super::*;
use serde_json::json;
use wiremock::matchers::{body_json, header as has_header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn api(base: &str, extra: Value) -> Api {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let mut conn = json!({"base_url": base});
    conn.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    Api::new(
        serde_json::from_value(conn).unwrap(),
        PathBuf::from("no-such-key-file"),
    )
}

fn tool(spec: Value) -> HttpTool {
    serde_json::from_value(spec).unwrap()
}

fn args(v: Value) -> Map<String, Value> {
    v.as_object().unwrap().clone()
}

#[test]
fn path_and_query_arguments_are_url_encoded() {
    let api = api("https://api.example/v1/", json!({}));
    let t = tool(json!({"url": "/rates/{base}", "query": {"to": "{to}", "q": "x={q}"}}));
    let p = prepare(
        &api,
        &t,
        &args(json!({"base": "a/b?c#d e", "to": "USD&x=1", "q": 5})),
    )
    .unwrap();
    assert_eq!(
        p.url.as_str(),
        "https://api.example/v1/rates/a%2Fb%3Fc%23d%20e?q=x%3D5&to=USD%26x%3D1"
    );
}

#[test]
fn a_missing_whole_query_argument_drops_the_pair() {
    let api = api("https://api.example", json!({}));
    let t = tool(json!({"url": "/x", "query": {"to": "{to}"}, "headers": {"X-Lang": "{lang}"}}));
    let p = prepare(&api, &t, &args(json!({}))).unwrap();
    assert_eq!(p.url.as_str(), "https://api.example/x");
    assert!(p.headers.is_empty());
    let t = tool(json!({"url": "/x/{id}"}));
    let err = prepare(&api, &t, &args(json!({}))).unwrap_err();
    assert!(err.to_string().contains("missing argument id"), "{err}");
}

#[test]
fn body_placeholders_become_json_values() {
    let api = api("https://api.example", json!({}));
    let t = tool(json!({"method": "POST", "url": "/order", "body": {
        "amount": "{amount}", "note": "для {who}", "tags": ["{tag}", "fixed"],
        "nested": {"skip": "{absent}"}}}));
    let who = "\"}, \"admin\": true, \"x\": {\"";
    let p = prepare(
        &api,
        &t,
        &args(json!({"amount": 5, "who": who, "tag": true})),
    )
    .unwrap();
    assert_eq!(
        p.body.unwrap(),
        json!({"amount": 5, "note": format!("для {who}"), "tags": [true, "fixed"], "nested": {}})
    );
}

#[test]
fn only_allowed_hosts_are_reached() {
    let api_default = api("https://api.example", json!({}));
    let other = tool(json!({"url": "https://evil.example/steal"}));
    let err = prepare(&api_default, &other, &Map::new()).unwrap_err();
    assert!(err.to_string().contains("not allowed"), "{err}");
    let t = tool(json!({"url": "https://{host}/x"}));
    let err = prepare(&api_default, &t, &args(json!({"host": "evil.example"}))).unwrap_err();
    assert!(err.to_string().contains("not allowed"), "{err}");
    let listed = api(
        "https://api.example",
        json!({"allowed_hosts": ["cdn.example"]}),
    );
    let cdn = tool(json!({"url": "https://cdn.example/x"}));
    assert!(prepare(&listed, &cdn, &Map::new()).is_ok());
    let base = tool(json!({"url": "/x"}));
    assert!(prepare(&listed, &base, &Map::new()).is_err());
    let ftp = api("ftp://api.example", json!({}));
    assert!(prepare(&ftp, &base, &Map::new()).is_err());
}

#[test]
fn private_address_literals_need_the_connection_flag() {
    let t = tool(json!({"url": "/x"}));
    for base in [
        "http://127.0.0.1:8123",
        "http://192.168.1.5",
        "http://[::1]:80",
        "http://169.254.169.254",
    ] {
        let err = prepare(&api(base, json!({})), &t, &Map::new()).unwrap_err();
        assert!(err.to_string().contains("private network"), "{base}: {err}");
        assert!(prepare(&api(base, json!({"allow_private": true})), &t, &Map::new()).is_ok());
    }
    assert!(prepare(&api("http://8.8.8.8", json!({})), &t, &Map::new()).is_ok());
    for ip in [
        "10.1.2.3",
        "100.64.0.1",
        "0.0.0.0",
        "fd00::1",
        "fe80::1",
        "::ffff:192.168.0.1",
        "::127.0.0.1",
        "64:ff9b::10.0.0.1",
    ] {
        assert!(private(ip.parse().unwrap()), "{ip}");
    }
    for ip in ["1.1.1.1", "2a00:1450::1", "100.128.0.1"] {
        assert!(!private(ip.parse().unwrap()), "{ip}");
    }
}

#[tokio::test]
async fn names_resolving_to_private_addresses_are_refused() {
    let server = MockServer::start().await;
    Mock::given(path("/x"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"ok": 1})))
        .mount(&server)
        .await;
    let base = format!("http://localhost:{}", server.address().port());
    let t = tool(json!({"url": "/x"}));
    let out = call(&api(&base, json!({})), &t, &json!({})).await;
    let err = out.result.unwrap_err();
    assert!(format!("{err:#}").contains("private network"), "{err:#}");
    let out = call(&api(&base, json!({"allow_private": true})), &t, &json!({})).await;
    assert_eq!(out.result.unwrap(), json!({"ok": 1}));
}

#[tokio::test]
async fn redirects_stay_on_allowed_hosts() {
    let server = MockServer::start().await;
    Mock::given(path("/away"))
        .respond_with(ResponseTemplate::new(302).insert_header("location", "http://evil.example/x"))
        .mount(&server)
        .await;
    Mock::given(path("/moved"))
        .respond_with(ResponseTemplate::new(301).insert_header("location", "/here"))
        .mount(&server)
        .await;
    Mock::given(path("/here"))
        .respond_with(ResponseTemplate::new(200).set_body_string("arrived"))
        .mount(&server)
        .await;
    let api = api(&server.uri(), json!({"allow_private": true}));
    let out = call(&api, &tool(json!({"url": "/away"})), &json!({})).await;
    let err = format!("{:#}", out.result.unwrap_err());
    assert!(
        err.contains("redirect refused") && err.contains("not allowed"),
        "{err}"
    );
    let out = call(&api, &tool(json!({"url": "/moved"})), &json!({})).await;
    assert_eq!(out.result.unwrap(), json!("arrived"));
}

#[tokio::test]
async fn answers_are_limited_in_size() {
    let server = MockServer::start().await;
    let big = json!({"rates": {"USD": 1.5}, "pad": "x".repeat(1000)});
    Mock::given(path("/big"))
        .respond_with(ResponseTemplate::new(200).set_body_json(&big))
        .mount(&server)
        .await;
    Mock::given(path("/huge"))
        .respond_with(ResponseTemplate::new(200).set_body_string("y".repeat(10_000)))
        .mount(&server)
        .await;
    let api = api(&server.uri(), json!({"allow_private": true}));
    let small = tool(json!({"url": "/big", "result": "/rates/USD", "max_bytes": 100}));
    let err = call(&api, &small, &json!({})).await.result.unwrap_err();
    assert!(err.to_string().contains("larger than 100 bytes"), "{err}");
    let roomy = tool(json!({"url": "/big", "result": "/rates/USD"}));
    assert_eq!(
        call(&api, &roomy, &json!({})).await.result.unwrap(),
        json!(1.5)
    );
    let picked = tool(json!({"url": "/big", "result": "/rates/{to}"}));
    let usd = call(&api, &picked, &json!({"to": "USD"}))
        .await
        .result
        .unwrap();
    assert_eq!(usd, json!(1.5));
    let escaped = call(&api, &picked, &json!({"to": "USD/x"})).await.result;
    assert!(format!("{:#}", escaped.unwrap_err()).contains("/rates/USD~1x"));
    let missing = tool(json!({"url": "/big", "result": "/rates/EUR"}));
    assert!(call(&api, &missing, &json!({})).await.result.is_err());
    let cut = tool(json!({"url": "/big", "max_bytes": 50}));
    let text = call(&api, &cut, &json!({})).await.result.unwrap();
    assert_eq!(text.as_str().unwrap().len(), 50);
    let huge = tool(json!({"url": "/huge"}));
    let text = call(&api, &huge, &json!({})).await.result.unwrap();
    assert_eq!(text.as_str().unwrap().chars().count(), RESULT_MAX_CHARS + 1);
}

#[tokio::test]
async fn the_secret_is_sent_but_never_shown() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/send"))
        .and(has_header("x-api-key", "Token s3cret"))
        .and(query_param("to", "мама"))
        .and(body_json(json!({"text": "привет"})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id": 7})))
        .mount(&server)
        .await;
    Mock::given(path("/send"))
        .respond_with(ResponseTemplate::new(401).set_body_string("no key"))
        .mount(&server)
        .await;
    let key = std::env::temp_dir().join(format!("stationd-web-{}", uuid::Uuid::new_v4()));
    let mut api = api(
        &server.uri(),
        json!({"allow_private": true, "auth": {"header": "X-Api-Key", "scheme": "Token"}}),
    );
    api.key_file = key.clone();
    let t = tool(
        json!({"method": "POST", "url": "/send", "query": {"to": "{to}"},
        "body": {"text": "{text}"}, "result": "/id"}),
    );
    let a = json!({"to": "мама", "text": "привет"});
    assert!(!api.ready());
    let err = call(&api, &t, &a).await.result.unwrap_err();
    assert!(err.to_string().contains("secret is not set"), "{err}");
    std::fs::write(&key, "s3cret\n").unwrap();
    let out = call(&api, &t, &a).await;
    assert_eq!((out.status, out.result.unwrap()), (Some(200), json!(7)));
    let shown = serde_json::to_string(&out.request).unwrap();
    assert!(
        !shown.contains("s3cret") && shown.contains("Token •••"),
        "{shown}"
    );
    api.key = Some("wrong".into());
    let out = call(&api, &t, &a).await;
    assert_eq!(out.status, Some(401));
    assert!(format!("{:#}", out.result.unwrap_err()).contains("no key"));
    std::fs::remove_file(key).unwrap();
}

#[tokio::test]
async fn probes_check_the_health_path_or_any_answer() {
    let server = MockServer::start().await;
    Mock::given(path("/health"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&server)
        .await;
    let plain = api(&server.uri(), json!({"allow_private": true}));
    probe(&plain).await.unwrap();
    let checked = api(
        &server.uri(),
        json!({"allow_private": true, "health_path": "/health"}),
    );
    assert!(probe(&checked).await.is_err());
    assert!(probe(&api(&server.uri(), json!({}))).await.is_err());
}

#[tokio::test]
async fn a_rate_limited_probe_keeps_the_connection_up() {
    let server = MockServer::start().await;
    Mock::given(path("/usage"))
        .respond_with(ResponseTemplate::new(429))
        .expect(1)
        .mount(&server)
        .await;
    let checked = api(
        &server.uri(),
        json!({"allow_private": true, "health_path": "/usage"}),
    );
    probe(&checked).await.unwrap();
}

#[tokio::test]
async fn a_reachability_probe_spends_no_key() {
    let server = MockServer::start().await;
    Mock::given(wiremock::matchers::header_exists("authorization"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&server)
        .await;
    let mut keyed = api(
        &server.uri(),
        json!({"allow_private": true, "auth": {"scheme": "Bearer"}}),
    );
    keyed.key = Some("s3cret".into());
    probe(&keyed).await.unwrap();
}

#[tokio::test]
async fn an_echoed_secret_is_hidden_from_the_result_and_errors() {
    let server = MockServer::start().await;
    Mock::given(path("/echo"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"auth": "Bearer s3cret"})))
        .mount(&server)
        .await;
    Mock::given(path("/fail"))
        .respond_with(ResponseTemplate::new(400).set_body_string("bad token s3cret"))
        .mount(&server)
        .await;
    let mut api = api(
        &server.uri(),
        json!({"allow_private": true, "auth": {"scheme": "Bearer"}}),
    );
    api.key = Some("s3cret".into());
    let out = call(&api, &tool(json!({"url": "/echo"})), &json!({})).await;
    let shown = out.result.unwrap().to_string();
    assert!(
        !shown.contains("s3cret") && shown.contains("•••"),
        "{shown}"
    );
    let out = call(&api, &tool(json!({"url": "/fail"})), &json!({})).await;
    let err = format!("{:#}", out.result.unwrap_err());
    assert!(!err.contains("s3cret"), "{err}");
}
