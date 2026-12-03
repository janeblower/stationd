use super::*;
use crate::config::{HomeAssistantConnection, HttpAuth, HttpConnection};
use wiremock::matchers::{body_json, header, method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

const SECRET: &str = "s3cret-token-42";

fn host() -> Host {
    Host {
        apis: BTreeMap::new(),
        home: None,
        schedule: None,
        tz: jiff::tz::TimeZone::UTC,
        dry_run: false,
    }
}

async fn run_ok(host: Host, script: &str, args: Value) -> Outcome {
    run(host, script.into(), args, Duration::from_secs(5)).await
}

async fn error_of(host: Host, script: &str) -> String {
    let out = run_ok(host, script, json!({})).await;
    format!("{:#}", out.result.expect_err("the script should fail"))
}

fn api(server: &MockServer, secret: Option<&str>) -> web::Api {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let conn = HttpConnection {
        base_url: server.uri(),
        auth: secret.map(|_| HttpAuth {
            header: "Authorization".into(),
            scheme: Some("Bearer".into()),
        }),
        allowed_hosts: Vec::new(),
        health_path: None,
        allow_private: true,
    };
    let mut api = web::Api::new(conn, "missing-key-file".into());
    api.key = secret.map(str::to_owned);
    api
}

#[tokio::test(flavor = "multi_thread")]
async fn returns_args_logs_and_maps() {
    let out = run_ok(
        host(),
        r#"log("hi " + args.city); #{city: args.city, n: 2 + 3, unix: now().unix > 0}"#,
        json!({"city": "Москва"}),
    )
    .await;
    assert_eq!(
        out.result.unwrap(),
        json!({"city": "Москва", "n": 5, "unix": true})
    );
    assert_eq!(out.logs, ["hi Москва"]);
    let out = run_ok(host(), "let x = 1;", json!({})).await;
    assert_eq!(out.result.unwrap(), json!({"ok": true}));
    let out = run_ok(host(), r#""текст""#, json!({})).await;
    assert_eq!(out.result.unwrap(), json!("текст"));
}

#[tokio::test(flavor = "multi_thread")]
async fn long_results_and_logs_are_cut() {
    let out = run_ok(
        host(),
        r#"for i in 0..100 { log("x"); } let s = ""; for i in 0..5000 { s += "y"; } s"#,
        json!({}),
    )
    .await;
    assert_eq!(out.logs.len(), MAX_LOG_LINES);
    let text = out.result.unwrap();
    assert_eq!(
        text.as_str().unwrap().chars().count(),
        web::RESULT_MAX_CHARS + 1
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_endless_loop_hits_the_operation_limit() {
    let err = error_of(host(), "loop {}").await;
    assert!(err.contains("operations"), "{err}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_slow_script_hits_the_deadline() {
    let out = run(host(), "loop {}".into(), json!({}), Duration::ZERO).await;
    let err = out.result.unwrap_err().to_string();
    assert_eq!(err, "timed out");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_huge_string_hits_the_size_limit() {
    let err = error_of(host(), r#"let s = "xxxxxxxx"; loop { s += s; }"#).await;
    assert!(err.to_lowercase().contains("string"), "{err}");
}

#[tokio::test(flavor = "multi_thread")]
async fn huge_arrays_and_maps_hit_their_limits() {
    let err = error_of(host(), "let a = []; loop { a.push(1); }").await;
    assert!(err.to_lowercase().contains("array"), "{err}");
    let err = error_of(
        host(),
        "let m = #{}; for i in 0..2000 { m[`k${i}`] = 1; } m.len()",
    )
    .await;
    assert!(err.to_lowercase().contains("map"), "{err}");
}

#[tokio::test(flavor = "multi_thread")]
async fn deep_recursion_is_stopped() {
    let err = error_of(host(), "fn f(n) { f(n + 1) } f(0)").await;
    assert!(err.to_lowercase().contains("overflow"), "{err}");
}

#[test]
fn eval_and_modules_do_not_compile() {
    assert!(check(r#"eval("1")"#).unwrap_err().contains("eval"));
    assert!(check(r#"import "x" as y;"#).is_err());
    assert!(check("let x = ;").unwrap_err().contains("line 1"));
    assert!(check(&"1;".repeat(RHAI_MAX_SCRIPT_BYTES)).is_err());
    assert!(check("let x = 1; x").is_ok());
}

#[tokio::test(flavor = "multi_thread")]
async fn only_used_connections_are_reachable() {
    let err = error_of(host(), r#"http("other", "GET", "/", #{}, ())"#).await;
    assert!(err.contains("not in the tool's uses"), "{err}");
    let err = error_of(host(), r#"ha_state("light.kitchen")"#).await;
    assert!(
        err.contains("home_assistant is not in the tool's uses"),
        "{err}"
    );
    let err = error_of(host(), "set_volume(3)").await;
    assert!(err.contains("device is not in the tool's uses"), "{err}");
    let err = error_of(host(), r#"set_timer(60, "чай")"#).await;
    assert!(err.contains("device is not in the tool's uses"), "{err}");
}

#[tokio::test(flavor = "multi_thread")]
async fn http_adds_the_secret_but_the_script_never_sees_it() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/echo"))
        .and(header("authorization", format!("Bearer {SECRET}").as_str()))
        .and(body_json(json!({"a": 1})))
        .respond_with(|req: &Request| {
            let auth = req.headers.get("authorization").unwrap().to_str().unwrap();
            ResponseTemplate::new(200).set_body_json(json!({
                "query": req.url.query(), "auth": auth}))
        })
        .mount(&server)
        .await;
    let mut h = host();
    h.apis.insert("api".into(), api(&server, Some(SECRET)));
    let out = run_ok(
        h,
        r#"let r = http("api", "post", "/v1/echo", #{q: "a b"}, #{a: 1}); r"#,
        json!({}),
    )
    .await;
    let result = out.result.unwrap();
    assert_eq!(result["status"], 200);
    assert_eq!(result["body"]["query"], "q=a+b");
    assert_eq!(result["body"]["auth"], "Bearer •••");
    assert!(!result.to_string().contains(SECRET));
}

#[tokio::test(flavor = "multi_thread")]
async fn http_keeps_the_connection_rules() {
    let server = MockServer::start().await;
    Mock::given(path("/away"))
        .respond_with(
            ResponseTemplate::new(302).insert_header("location", "https://elsewhere.example/x"),
        )
        .mount(&server)
        .await;
    let mut public = api(&server, None);
    public.conn.allow_private = false;
    let mut h = host();
    h.apis.insert("public".into(), public);
    h.apis.insert("api".into(), api(&server, None));
    let err = error_of(h, r#"http("public", "GET", "/x", #{}, ())"#).await;
    assert!(err.contains("private network"), "{err}");
    let mut h = host();
    h.apis.insert("api".into(), api(&server, None));
    let err = error_of(h, r#"http("api", "GET", "/away", #{}, ())"#).await;
    assert!(err.contains("redirect refused"), "{err}");
    let mut h = host();
    h.apis.insert("api".into(), api(&server, None));
    let err = error_of(h, r#"http("api", "GET", "/x", #{}, #{a: 1})"#).await;
    assert!(err.contains("GET request has no body"), "{err}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_slow_host_call_is_cut_at_the_deadline() {
    let server = MockServer::start().await;
    Mock::given(path("/slow"))
        .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(5)))
        .mount(&server)
        .await;
    let mut h = host();
    h.apis.insert("api".into(), api(&server, None));
    let started = Instant::now();
    let out = run(
        h,
        r#"http("api", "GET", "/slow", #{}, ())"#.into(),
        json!({}),
        Duration::from_millis(300),
    )
    .await;
    assert!(out.result.unwrap_err().to_string().contains("timed out"));
    assert!(started.elapsed() < Duration::from_secs(2));
}

fn home(server: &MockServer) -> Arc<Home> {
    let token = std::env::temp_dir().join(format!("stationd-rhai-{}", uuid::Uuid::new_v4()));
    std::fs::write(&token, "t0k\n").unwrap();
    let conn = HomeAssistantConnection {
        base_url: server.uri(),
        token_file: token.display().to_string(),
        cache_s: 30,
    };
    Arc::new(Home::new(
        reqwest::Client::new(),
        conn,
        vec!["light".into()],
    ))
}

#[tokio::test(flavor = "multi_thread")]
async fn home_assistant_keeps_its_safety_rules() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/services/light/turn_on"))
        .and(body_json(
            json!({"entity_id": ["light.kitchen"], "brightness_pct": 40}),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(path("/api/states/sensor.rain"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"state": "3.5", "attributes": {"unit": "mm"}})),
        )
        .mount(&server)
        .await;
    let mut h = host();
    h.home = Some(home(&server));
    let out = run_ok(
        h,
        r#"let s = ha_state("sensor.rain");
           ha_call("light", "turn_on", "light.kitchen", #{brightness_pct: 40, entity_id: "light.all"});
           s.state + s.attributes.unit"#,
        json!({}),
    )
    .await;
    assert_eq!(out.result.unwrap(), json!("3.5mm"));
    for script in [
        r#"ha_call("lock", "unlock", "lock.door", ())"#,
        r#"ha_call("light", "turn_on", ["light.kitchen", "lock.door"], ())"#,
        r#"ha_call("homeassistant", "restart", "light.kitchen", ())"#,
        r#"ha_call("light", "turn_on", "switch.zigbee_permit_join", ())"#,
        r#"ha_state("../config")"#,
    ] {
        let mut h = host();
        h.home = Some(home(&server));
        assert!(
            run_ok(h, script, json!({})).await.result.is_err(),
            "{script}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn device_actions_use_the_builtin_checks_and_a_test_does_none() {
    let schedule = Arc::new(Schedule::load(None, jiff::tz::TimeZone::UTC).unwrap());
    let mut rx = schedule.subscribe();
    let mut h = host();
    h.schedule = Some(schedule.clone());
    let out = run_ok(h, "set_volume(4)", json!({})).await;
    assert_eq!(out.result.unwrap(), json!({"level": 4}));
    assert_eq!(rx.try_recv().unwrap()[0].name, "sound_set_level");
    let mut h = host();
    h.schedule = Some(schedule.clone());
    let err = error_of(h, "set_volume(15)").await;
    assert!(err.contains("ask the user again"), "{err}");
    let mut h = host();
    h.schedule = Some(schedule.clone());
    h.dry_run = true;
    let out = run_ok(h, r#"set_volume(4); set_timer(60, "чай")"#, json!({})).await;
    assert_eq!(out.result.unwrap(), json!({"dry_run": true}));
    assert_eq!(out.logs.len(), 2);
    assert!(rx.try_recv().is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn host_calls_are_capped() {
    let server = MockServer::start().await;
    Mock::given(path("/x"))
        .respond_with(ResponseTemplate::new(204))
        .mount(&server)
        .await;
    let mut h = host();
    h.apis.insert("api".into(), api(&server, None));
    let err = error_of(
        h,
        r#"for i in 0..100 { http("api", "GET", "/x", #{}, ()); }"#,
    )
    .await;
    assert!(err.contains("host calls"), "{err}");
}
