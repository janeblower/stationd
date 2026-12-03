use super::*;
use crate::config::HttpConnection;
use crate::skills::{Health, Local, lock, web};
use wiremock::matchers::{header, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn api(base_url: &str) -> web::Api {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let conn: HttpConnection = serde_json::from_value(json!({
        "base_url": base_url, "allow_private": true,
        "auth": {"scheme": "Bearer"}, "health_path": "/healthz"}))
    .unwrap();
    let mut api = web::Api::new(conn, "/nonexistent".into());
    api.key = Some("secret-token".into());
    api
}

fn host(schedule: &Arc<Schedule>, local: &Arc<Local>, base_url: &str) -> Host {
    Host {
        apis: [("yt_resolver".to_owned(), api(base_url))].into(),
        local: local.clone(),
        ..device(schedule)
    }
}

async fn resolver(q: &str, status: u16, body: Value) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(path("/resolve"))
        .and(query_param("q", q))
        .and(header("authorization", "Bearer secret-token"))
        .respond_with(ResponseTemplate::new(status).set_body_json(body))
        .mount(&server)
        .await;
    server
}

/// A resolver answer whose link expires `in_s` from now.
fn found(url: &str, in_s: i64) -> Value {
    json!({"url": url, "title": "Yesterday", "artist": "The Beatles",
           "duration_s": 126, "expires_at": jiff::Timestamp::now().as_second() + in_s})
}

#[tokio::test(flavor = "multi_thread")]
async fn plays_pauses_resumes_and_stops() {
    let server = resolver("битлз", 200, found("https://g/v?1", 10_000)).await;
    let (schedule, local) = (schedule(), Arc::default());
    let mut rx = schedule.subscribe();
    let run = |name: &'static str, args: Value| {
        let host = host(&schedule, &local, &server.uri());
        async move { call(name, host, args).await }
    };
    let out = run("play_music", json!({"query": " битлз "}))
        .await
        .unwrap();
    assert_eq!(
        out,
        json!({"playing": "Yesterday", "artist": "The Beatles", "duration_s": 126})
    );
    let started = rx.try_recv().unwrap();
    assert_eq!(started[0].name, "audio_play");
    let now = run("now_playing", json!({})).await.unwrap();
    assert_eq!(
        now,
        json!({"title": "Yesterday", "artist": "The Beatles", "paused": false})
    );

    let out = run("pause_music", json!({})).await.unwrap();
    assert_eq!(out, json!({"paused": "Yesterday"}));
    let names: Vec<String> = rx.try_recv().unwrap().into_iter().map(|d| d.name).collect();
    assert_eq!(names, ["player_pause", "clear_queue"]);
    assert_eq!(run("now_playing", json!({})).await.unwrap()["paused"], true);

    let out = run("resume_music", json!({})).await.unwrap();
    assert_eq!(out, json!({"playing": "Yesterday"}));
    assert_eq!(rx.try_recv().unwrap(), started, "same stream id resumes");

    let out = run("stop_music", json!({})).await.unwrap();
    assert_eq!(out, json!({"stopped": true}));
    assert_eq!(rx.try_recv().unwrap()[0].name, "audio_stop");
    assert_eq!(
        run("now_playing", json!({})).await.unwrap(),
        json!({"playing": null})
    );
    for name in ["resume_music", "pause_music"] {
        assert_eq!(
            run(name, json!({})).await.unwrap_err(),
            "nothing was played"
        );
    }
    let err = run("play_music", json!({"query": "  "})).await.unwrap_err();
    assert_eq!(err, "say what to play");
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stale_link_is_resolved_again_on_resume() {
    let server = resolver("битлз", 200, found("https://g/v?1", 100)).await;
    let (schedule, local) = (schedule(), Arc::default());
    let mut rx = schedule.subscribe();
    let host = || host(&schedule, &local, &server.uri());
    call("play_music", host(), json!({"query": "битлз"}))
        .await
        .unwrap();
    let first = rx.try_recv().unwrap();
    tokio::time::sleep(Duration::from_millis(2)).await;
    let out = call("resume_music", host(), json!({})).await.unwrap();
    assert_eq!(out, json!({"playing": "Yesterday"}));
    let again = rx.try_recv().unwrap();
    assert_eq!(again[0].name, "audio_play");
    assert_ne!(again, first, "a fresh stream id");
    assert_eq!(server.received_requests().await.unwrap().len(), 2);
}

/// The error of playing against a resolver that answers `status`, and the
/// health it leaves.
async fn failed(status: u16, body: Value) -> (String, Option<Health>) {
    let server = resolver("x", status, body).await;
    let (schedule, local) = (schedule(), Arc::<Local>::default());
    let _rx = schedule.subscribe();
    let host = host(&schedule, &local, &server.uri());
    let err = call("play_music", host, json!({"query": "x"})).await;
    let health = lock(&local.health).get("yt_resolver").cloned();
    (err.unwrap_err(), health)
}

fn down(error: &str) -> Option<Health> {
    Some(Health::Down {
        error: error.into(),
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn failures_say_what_happened() {
    let e = json!({"error": "e"});
    assert_eq!(failed(404, e.clone()).await, ("Не нашла".into(), None));
    assert_eq!(
        failed(401, e.clone()).await,
        (
            "Сервис музыки не принял ключ".into(),
            down("HTTP 401: the token was refused")
        )
    );
    assert_eq!(
        failed(503, e.clone()).await,
        ("Сервис музыки недоступен".into(), down("HTTP 503"))
    );
    assert_eq!(
        failed(502, e).await,
        ("Не получилось включить: HTTP 502 e".into(), None)
    );
    assert_eq!(
        failed(500, json!([1])).await,
        ("Не получилось включить: HTTP 500 ".into(), None)
    );
    let (err, health) = failed(200, found("file:///etc/passwd", 100)).await;
    assert_eq!(
        (err.as_str(), health),
        ("the resolver gave no web link", None)
    );
    let (err, _) = failed(200, json!({"url": "https://g", "title": 5})).await;
    assert_eq!(err, "the resolver's answer is unclear");
    let (err, _) = failed(
        200,
        json!({"url": "https://g", "title": "t", "duration_s": -1}),
    )
    .await;
    assert_eq!(err, "the resolver's answer is unclear");

    let (schedule, local) = (schedule(), Arc::<Local>::default());
    let gone = host(&schedule, &local, "http://127.0.0.1:9");
    let err = call("play_music", gone, json!({"query": "x"})).await;
    assert_eq!(err.unwrap_err(), "Сервис музыки недоступен");
    assert!(matches!(
        lock(&local.health).get("yt_resolver"),
        Some(Health::Down { .. })
    ));
    let again = host(&schedule, &local, "http://127.0.0.1:9");
    let err = call("resume_music", again, json!({})).await.unwrap_err();
    assert!(err.starts_with("Сервис музыки недоступен: "), "{err}");
}
