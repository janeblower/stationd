//! What a script may do and what stops it.

use std::time::{Duration, Instant};

use serde_json::{Value, json};
use wiremock::matchers::{body_json, header, method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

use super::{Bench, Setup, folder, folder_with};
use crate::script::MAX_RESULT_CHARS;

/// Runs `script` as a tool that uses the speaker.
async fn run(script: &str, args: Value) -> Result<Value, String> {
    bench(script).await.run("probe", args).await
}

async fn bench(script: &str) -> Bench {
    Bench::new(Setup {
        folders: vec![("probe", folder("probe", script, &["device"]))],
        ..Setup::default()
    })
    .await
}

/// A tool with the connection `api` to the server.
async fn with_api(server: &MockServer, script: &str, connection: Value, limit_s: u64) -> Bench {
    let mut api = json!({"base_url": server.uri(), "allow_private": true,
        "auth": {"secret": "key", "scheme": "Bearer"}});
    for (key, value) in connection.as_object().unwrap() {
        api[key] = value.clone();
    }
    let root = json!({"connections": {"api": api},
        "fields": [{"key": "key", "type": "secret", "title": "Ключ"}]});
    let tool = json!({"uses": ["api"], "timeout_s": limit_s});
    Bench::new(Setup {
        folders: vec![("probe", folder_with("probe", script, tool, root))],
        secrets: vec![("probe/key", "s3cret-token\n")],
        ..Setup::default()
    })
    .await
}

#[tokio::test(flavor = "multi_thread")]
async fn values_come_back_and_long_ones_are_cut() {
    let out = run(
        "log(\"hi\"); #{city: args.city, n: 2 + 3, unix: now().unix > 0}",
        json!({"city": "Москва"}),
    );
    assert_eq!(
        out.await.unwrap(),
        json!({"city": "Москва", "n": 5, "unix": true})
    );
    assert_eq!(
        run("let x = 1;", json!({})).await.unwrap(),
        json!({"ok": true})
    );
    assert_eq!(run("\"текст\"", json!({})).await.unwrap(), "текст");
    let long = "let s = \"\"; for i in 0..9000 { s += \"я\"; } ";
    let out = run(&format!("{long} s"), json!({})).await.unwrap();
    assert_eq!(out.as_str().unwrap().chars().count(), MAX_RESULT_CHARS);
    let err = run(&format!("{long} throw s"), json!({}))
        .await
        .unwrap_err();
    assert_eq!(err.chars().count(), MAX_RESULT_CHARS);
}

#[tokio::test(flavor = "multi_thread")]
async fn greedy_scripts_are_stopped() {
    for (script, limit) in [
        ("loop {}", "operations"),
        ("let s = \"xxxxxxxx\"; loop { s += s; }", "string"),
        ("let a = []; loop { a.push(1); }", "array"),
        (
            "let m = #{}; for i in 0..300 { m[`k${i}`] = 1; } \
             let n = #{}; loop { n[`k${n.len()}`] = m; }",
            "map",
        ),
        ("fn f(n) { f(n + 1) } f(0)", "overflow"),
    ] {
        // The most there is: a busy machine must not get to the time limit first.
        let texts = folder_with("probe", script, json!({"timeout_s": 30}), json!({}));
        let bench = Bench::new(Setup {
            folders: vec![("probe", texts)],
            ..Setup::default()
        })
        .await;
        let err = bench.run("probe", json!({})).await.unwrap_err();
        assert!(err.to_lowercase().contains(limit), "{script}: {err}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn only_what_the_tool_uses_is_reachable() {
    for (script, what) in [
        ("http(\"other\", \"GET\", \"/\", #{}, ())", "other"),
        ("ha_state(\"light.kitchen\")", "home_assistant"),
        ("ask_alice(\"привет\", 100)", "alice"),
        ("ask_model(#{text: \"привет\"})", "model"),
    ] {
        let err = run(script, json!({})).await.unwrap_err();
        assert_eq!(err, format!("{what} is not in the tool's uses"));
    }
    let unset = folder("probe", "ha_state(\"light.kitchen\")", &["home_assistant"]);
    let bench = Bench::new(Setup {
        folders: vec![("probe", unset)],
        ..Setup::default()
    })
    .await;
    let ask = json!({"id": "probe", "tool": "probe", "args": {}, "files": {}});
    let tried = bench.skills.try_tool(serde_json::from_value(ask).unwrap());
    assert_eq!(tried.await["error"], "не указан адрес");
    let bench = Bench::new(Setup {
        folders: vec![("probe", folder("probe", "volume_set(3)", &[]))],
        ..Setup::default()
    })
    .await;
    let err = bench.run("probe", json!({})).await.unwrap_err();
    assert_eq!(err, "device is not in the tool's uses");
    assert_eq!(bench.sent(), []);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_store_is_kept_between_runs_and_reloads_and_is_limited() {
    let script = "let n = (store_get(\"n\") ?? 0) + 1; store_set(\"n\", n); \
        if n == 3 { for i in 0..64 { store_set(`k${i}`, i); } } n";
    let bench = bench(script).await;
    assert_eq!(bench.run("probe", json!({})).await.unwrap(), 1);
    bench
        .skills
        .reload(bench.values.clone(), bench.deps.clone());
    assert_eq!(bench.run("probe", json!({})).await.unwrap(), 2);
    let err = bench.run("probe", json!({})).await.unwrap_err();
    assert_eq!(err, "a store holds at most 64 keys");
}

#[tokio::test(flavor = "multi_thread")]
async fn http_adds_the_secret_but_the_script_never_sees_it() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/echo"))
        .and(header("authorization", "Bearer s3cret-token"))
        .and(header("x-a", "1"))
        .and(header("x-b", "2"))
        .and(body_json(json!({"a": 1})))
        .respond_with(|req: &Request| {
            let auth = req.headers.get("authorization").unwrap().to_str().unwrap();
            ResponseTemplate::new(200)
                .set_body_json(json!({"query": req.url.query(), "auth": auth}))
        })
        .mount(&server)
        .await;
    let script = "http(\"api\", \"post\", \"/v1/echo\", #{q: \"a b\"}, #{\"x-b\": 2}, #{a: 1})";
    let connection = json!({"headers": {"x-a": "1"}});
    let bench = with_api(&server, script, connection, 5).await;
    assert_eq!(
        bench.run("probe", json!({})).await.unwrap(),
        json!({"status": 200, "body": {"query": "q=a+b", "auth": "Bearer •••"}})
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn http_keeps_the_rules_of_the_connection() {
    let server = MockServer::start().await;
    let away = ResponseTemplate::new(302).insert_header("location", "https://elsewhere.example/x");
    Mock::given(path("/away"))
        .respond_with(away)
        .mount(&server)
        .await;
    let get = |at: &str| format!("http(\"api\", \"GET\", \"{at}\", #{{}}, ())");
    for (script, connection, wanted) in [
        (get("/away"), json!({}), "redirect refused"),
        (
            get("https://elsewhere.example/x"),
            json!({}),
            "is not allowed",
        ),
        (
            get("/x"),
            json!({"allow_private": false}),
            "private network",
        ),
        (
            format!("for i in 0..100 {{ {}; }}", get("/x")),
            json!({}),
            "more than 32 host calls",
        ),
    ] {
        let bench = with_api(&server, &script, connection, 8).await;
        let err = bench.run("probe", json!({})).await.unwrap_err();
        assert!(err.contains(wanted), "{script}: {err}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_slow_call_is_cut_at_the_deadline_even_in_a_try() {
    let server = MockServer::start().await;
    let slow = ResponseTemplate::new(200).set_delay(Duration::from_secs(9));
    Mock::given(path("/slow"))
        .respond_with(slow)
        .mount(&server)
        .await;
    let script = "try { http(\"api\", \"GET\", \"/slow\", #{}, ()) } catch { \"caught\" }";
    let bench = with_api(&server, script, json!({}), 1).await;
    let started = Instant::now();
    assert_eq!(
        bench.run("probe", json!({})).await.unwrap_err(),
        "timed out"
    );
    assert!(started.elapsed() < Duration::from_secs(4));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_script_nobody_waits_for_does_nothing_more() {
    let server = MockServer::start().await;
    let slow = ResponseTemplate::new(200).set_delay(Duration::from_millis(400));
    Mock::given(path("/slow"))
        .respond_with(slow)
        .mount(&server)
        .await;
    let script = "http(\"api\", \"GET\", \"/slow\", #{}, ()); volume_set(9)";
    let mut texts = folder("probe", script, &[]);
    let manifest = json!({"title": "p",
        "connections": {"api": {"base_url": server.uri(), "allow_private": true}},
        "tools": {"probe": {"description": "d", "uses": ["api", "device"],
            "parameters": {"type": "object", "properties": {}}}},
        "skills": {"probe": {"title": "p", "tools": ["probe"]}}});
    texts.insert("manifest.json".into(), manifest.to_string());
    let bench = Bench::new(Setup {
        folders: vec![("probe", texts)],
        ..Setup::default()
    })
    .await;
    let run = bench.run("probe", json!({}));
    assert!(
        tokio::time::timeout(Duration::from_millis(100), run)
            .await
            .is_err()
    );
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert_eq!(bench.sent(), []);
}
