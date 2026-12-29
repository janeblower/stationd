use super::*;
use stationd_assistant::legacy::config::Secret;
use stationd_core::legacy::ProviderError;
use stationd_helpers::legacy::convert::wav;
use stationd_helpers::legacy::http::http_client;

const PASSWORD: &str = "correct horse";
const OLD_KEY: &str = "sk-old-0123456789";

struct Fixture {
    dir: PathBuf,
    server: Server,
}

impl Fixture {
    fn new() -> Self {
        Self::with_plugins(json!({}))
    }

    fn with_plugins(plugins: serde_json::Value) -> Self {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let dir = std::env::temp_dir().join(format!("stationd-ui-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("or.key"), OLD_KEY).unwrap();
        let config_path = dir.join("config.json");
        let mut config: serde_json::Value = serde_json::from_str(&config_json(&dir)).unwrap();
        if plugins != json!({}) {
            config["plugins"] = plugins;
        }
        std::fs::write(&config_path, config.to_string()).unwrap();
        let config = Config::load(&config_path).unwrap();
        let keys = [("openrouter".to_owned(), Secret::new(OLD_KEY))].into();
        let speaker = stationd_core::legacy::testing::Recorder::new();
        let brain = Brain::new(config, keys, http_client().unwrap())
            .with_speaker(speaker.clone(), speaker.schedule.clone());
        let brain = Arc::new(brain);
        Self {
            server: Server::new(config_path, PASSWORD, brain),
            dir,
        }
    }

    fn config_text(&self) -> String {
        std::fs::read_to_string(self.dir.join("config.json")).unwrap()
    }

    async fn session(&self) -> String {
        let resp = self
            .server
            .handle(&post("/api/login", json!({ "password": PASSWORD }), None))
            .await;
        assert_eq!(resp.status, 200);
        let (_, cookie) = resp
            .headers
            .iter()
            .find(|(n, _)| *n == "Set-Cookie")
            .unwrap();
        assert!(cookie.contains("HttpOnly") && cookie.contains("SameSite=Strict"));
        cookie.split(';').next().unwrap().to_owned()
    }

    async fn saved(&self, body: serde_json::Value) -> Response {
        let cookie = self.session().await;
        self.server
            .handle(&post("/api/config", self.current(body), Some(&cookie)))
            .await
    }

    /// `body` with the revision of the config on disk, unless it has one.
    fn current(&self, mut body: serde_json::Value) -> serde_json::Value {
        if body.get("revision").is_none() {
            body["revision"] = revision(self.config_text().as_bytes()).into();
        }
        body
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn config_json(dir: &Path) -> String {
    let key_file = dir.join("or.key").display().to_string();
    json!({
        "timezone": "Asia/Bangkok",
        "providers": {
            "openrouter": {"base_url": "https://openrouter.ai/api/v1", "key_file": key_file}
        },
        "stt": [{"provider": "openrouter", "model": "s"}],
        "llm": [{"provider": "openrouter", "model": "m"}],
        "tts": [{"name": "a", "provider": "openrouter", "model": "t", "voice": "v", "pcm_rate": 24000}],
        "assistant": {"system_prompt": "p", "error_phrase": "e", "no_balance_phrase": "b"},
        "ui": {"listen": "0.0.0.0:8080", "password_file": "pw"}
    })
    .to_string()
}

fn request(method: &str, path: &str, cookie: Option<&str>) -> Request {
    let mut headers = vec![("X-Stationd".to_owned(), "1".to_owned())];
    if let Some(cookie) = cookie {
        headers.push(("Cookie".to_owned(), cookie.to_owned()));
    }
    Request {
        method: method.into(),
        path: path.into(),
        headers,
        ..Request::default()
    }
}

fn post(path: &str, body: serde_json::Value, cookie: Option<&str>) -> Request {
    Request {
        body: body.to_string().into_bytes(),
        ..request("POST", path, cookie)
    }
}

fn body_json(resp: &Response) -> serde_json::Value {
    serde_json::from_slice(&resp.body).unwrap()
}

fn current_config(f: &Fixture) -> serde_json::Value {
    serde_json::from_str(&f.config_text()).unwrap()
}

#[tokio::test]
async fn serves_the_page_without_login() {
    let f = Fixture::new();
    let resp = f.server.handle(&request("GET", "/", None)).await;
    assert_eq!(resp.status, 200);
    assert!(resp.content_type.starts_with("text/html"));
}

#[tokio::test]
async fn api_requires_a_session() {
    let f = Fixture::new();
    for req in [
        request("GET", "/api/config", None),
        request("GET", "/api/status", Some("stationd_session=1.abc")),
        request("GET", "/api/log", None),
        request("GET", "/api/tools", None),
        request("GET", "/api/catalog", None),
        request("GET", "/api/connections", None),
        post("/api/plugins/check", json!({}), None),
        post("/api/config", json!({}), None),
        post("/api/preview", json!({}), None),
    ] {
        assert_eq!(f.server.handle(&req).await.status, 401, "{}", req.path);
    }
}

#[tokio::test(start_paused = true)]
async fn wrong_password_is_refused_slowly() {
    let f = Fixture::new();
    let started = tokio::time::Instant::now();
    let resp = f
        .server
        .handle(&post("/api/login", json!({ "password": "nope" }), None))
        .await;
    assert_eq!(resp.status, 401);
    assert!(resp.headers.is_empty());
    assert!(started.elapsed() >= FAILED_LOGIN_DELAY);
}

#[tokio::test]
async fn posts_need_the_csrf_header() {
    let f = Fixture::new();
    let cookie = f.session().await;
    let mut req = post("/api/config", current_config(&f), Some(&cookie));
    req.headers.retain(|(n, _)| n != "X-Stationd");
    assert_eq!(f.server.handle(&req).await.status, 403);
    let mut login = post("/api/login", json!({ "password": PASSWORD }), None);
    login.headers.clear();
    assert_eq!(f.server.handle(&login).await.status, 403);
}

#[tokio::test]
async fn config_shows_key_status_but_never_keys() {
    let f = Fixture::new();
    let cookie = f.session().await;
    let resp = f
        .server
        .handle(&request("GET", "/api/config", Some(&cookie)))
        .await;
    assert_eq!(resp.status, 200);
    let text = String::from_utf8(resp.body.clone()).unwrap();
    assert!(!text.contains(OLD_KEY));
    let body = body_json(&resp);
    assert_eq!(body["keys"]["openrouter"], true);
    assert_eq!(body["config"]["ui"]["listen"], "0.0.0.0:8080");
}

#[tokio::test]
async fn a_save_from_a_stale_copy_is_refused() {
    let f = Fixture::new();
    let cookie = f.session().await;
    let view = f
        .server
        .handle(&request("GET", "/api/config", Some(&cookie)))
        .await;
    let loaded = body_json(&view)["revision"].as_str().unwrap().to_owned();
    assert_eq!(loaded, revision(f.config_text().as_bytes()));
    let mut first = current_config(&f);
    first["assistant"]["system_prompt"] = "из первой вкладки".into();
    let resp = f
        .saved(json!({ "config": first, "revision": loaded }))
        .await;
    assert_eq!(resp.status, 200);
    let after_first = f.config_text();
    let mut stale = current_config(&f);
    stale["assistant"]["system_prompt"] = "из старой вкладки".into();
    let resp = f
        .saved(json!({ "config": stale, "revision": loaded }))
        .await;
    assert_eq!(resp.status, 409);
    assert_eq!(f.config_text(), after_first);
    let resp = f
        .server
        .handle(&post(
            "/api/config",
            json!({ "config": stale }),
            Some(&cookie),
        ))
        .await;
    assert_eq!(resp.status, 400, "a save must say which config it edits");
    assert_eq!(f.config_text(), after_first);
}

#[tokio::test]
async fn invalid_config_is_rejected_and_not_written() {
    let f = Fixture::new();
    let before = f.config_text();
    let mut config = current_config(&f);
    config["llm"][0]["provider"] = "nope".into();
    let resp = f.saved(json!({ "config": config })).await;
    assert_eq!(resp.status, 400);
    assert!(
        body_json(&resp)["error"]
            .as_str()
            .unwrap()
            .contains("unknown provider nope")
    );
    assert!(!resp.restart);
    assert_eq!(f.config_text(), before);
}

#[tokio::test]
async fn provider_without_a_key_is_rejected() {
    let f = Fixture::new();
    let mut config = current_config(&f);
    let missing = f.dir.join("new.key").display().to_string();
    config["providers"]["other"] = json!({"base_url": "https://x.example/v1", "key_file": missing});
    let resp = f.saved(json!({ "config": config.clone() })).await;
    assert_eq!(resp.status, 400);
    assert!(
        body_json(&resp)["error"]
            .as_str()
            .unwrap()
            .contains("other: API key")
    );

    let resp = f
        .saved(json!({ "config": config, "keys": {"other": " sk-new-42 "} }))
        .await;
    assert_eq!(resp.status, 200);
    assert!(resp.restart);
    assert!(!String::from_utf8_lossy(&resp.body).contains("sk-new-42"));
    assert_eq!(std::fs::read_to_string(&missing).unwrap(), "sk-new-42\n");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&missing).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}

#[tokio::test]
async fn save_replaces_the_config_atomically() {
    let f = Fixture::new();
    let mut config = current_config(&f);
    config["assistant"]["system_prompt"] = "Отвечай коротко.".into();
    let resp = f.saved(json!({ "config": config })).await;
    assert_eq!(resp.status, 200);
    let saved = Config::load(&f.dir.join("config.json")).unwrap();
    assert_eq!(saved.assistant.system_prompt, "Отвечай коротко.");
    assert_eq!(
        std::fs::read_to_string(f.dir.join("or.key")).unwrap(),
        OLD_KEY
    );
    let leftovers: Vec<_> = std::fs::read_dir(&f.dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
        .collect();
    assert!(leftovers.is_empty());
}

#[tokio::test]
async fn save_keeps_the_previous_config_as_bak() {
    let f = Fixture::new();
    let original = f.config_text();
    let bak = || std::fs::read_to_string(f.dir.join("config.json.bak")).unwrap();
    let mut config = current_config(&f);
    config["assistant"]["system_prompt"] = "первый".into();
    assert_eq!(f.saved(json!({ "config": config })).await.status, 200);
    assert_eq!(bak(), original);
    let first = f.config_text();
    config["assistant"]["system_prompt"] = "второй".into();
    assert_eq!(f.saved(json!({ "config": config })).await.status, 200);
    assert_eq!(bak(), first);
}

#[tokio::test]
async fn old_skills_section_is_served_and_saved_as_plugins() {
    let f = Fixture::new();
    let mut old = current_config(&f);
    old["skills"] = json!({
        "disabled": ["volume"],
        "news": {"feeds": ["https://example.org/news.rss"]},
        "home_assistant": {"base_url": "https://ha", "token_file": "t", "domains": ["light"]}
    });
    let old_text = old.to_string();
    std::fs::write(f.dir.join("config.json"), &old_text).unwrap();
    let cookie = f.session().await;
    let resp = f
        .server
        .handle(&request("GET", "/api/config", Some(&cookie)))
        .await;
    let config = body_json(&resp)["config"].clone();
    assert!(config.get("skills").is_none());
    let plugins = &config["plugins"];
    assert_eq!(plugins["device"]["skills"]["volume"]["enabled"], false);
    assert_eq!(
        plugins["home_assistant"]["skills"]["switch"]["enabled"],
        false
    );
    assert_eq!(
        plugins["news"]["connections"]["rss"]["feeds"][0],
        "https://example.org/news.rss"
    );
    assert_eq!(f.saved(json!({ "config": config })).await.status, 200);
    assert!(!f.config_text().contains(
        "\"skills\": {
    \"disabled"
    ));
    assert_eq!(current_config(&f)["plugins"], *plugins);
    let bak = std::fs::read_to_string(f.dir.join("config.json.bak")).unwrap();
    assert_eq!(bak, old_text);
}

#[tokio::test]
async fn catalog_lists_built_in_plugins_and_router_defaults() {
    let f = Fixture::new();
    let cookie = f.session().await;
    let resp = f
        .server
        .handle(&request("GET", "/api/catalog", Some(&cookie)))
        .await;
    let body = body_json(&resp);
    let ids: Vec<&str> = body["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|p| p["id"].as_str())
        .collect();
    assert_eq!(
        ids,
        [
            "home_assistant",
            "weather",
            "news",
            "radio",
            "music",
            "search",
            "device"
        ]
    );
    assert_eq!(
        body["plugins"][0]["skills"]["light"]["ha_domains"][0],
        "light"
    );
    let radio = &body["plugins"][3]["tools"]["play_radio"];
    assert_eq!(radio["uses"], json!(["radio", "device"]));
    let script = radio["implementation"]["script"].as_str().unwrap();
    assert!(script.contains("fn definition()"), "{script}");
    assert_eq!(body["router"]["routes"]["search"]["call"], "web_search");
    assert_eq!(body["router_backends"][1]["model"], "typesafe/jev");
}

#[tokio::test]
async fn connections_report_their_health() {
    let f = Fixture::new();
    let cookie = f.session().await;
    let resp = f
        .server
        .handle(&request("GET", "/api/connections", Some(&cookie)))
        .await;
    assert_eq!(
        body_json(&resp)["connections"],
        json!({"device": {"state": "up"}})
    );
}

#[tokio::test]
async fn fillers_show_their_phrases_and_can_be_made_again() {
    let f = Fixture::new();
    let cookie = f.session().await;
    let resp = f
        .server
        .handle(&request("GET", "/api/fillers", Some(&cookie)))
        .await;
    let body = body_json(&resp);
    assert_eq!(
        body["categories"]["search"][0],
        json!({"text": "Ищу.", "ready": false})
    );
    assert_eq!(body["standard"]["music"][1], "Сейчас включу.");
    let resp = f
        .server
        .handle(&post("/api/fillers/regenerate", json!({}), Some(&cookie)))
        .await;
    assert_eq!(resp.status, 202);
}

#[tokio::test]
async fn imported_plugins_are_checked_without_saving() {
    let f = Fixture::new();
    let cookie = f.session().await;
    let before = f.config_text();
    let check = |plugin: serde_json::Value| {
        post(
            "/api/plugins/check",
            json!({ "config": current_config(&f), "plugin": plugin }),
            Some(&cookie),
        )
    };
    let good = json!({"id": "tunes", "title": "Музыка", "skills": {"tunes": {
        "title": "Музыка", "tools": ["play_radio"], "examples": ["Включи музыку"]}}});
    let resp = f.server.handle(&check(good)).await;
    assert_eq!(resp.status, 200);
    let body = body_json(&resp);
    assert_eq!(
        (body["id"].as_str(), body["replaces"].as_bool()),
        (Some("tunes"), Some(false))
    );
    assert_eq!(body["plugin"]["skills"]["tunes"]["enabled"], true);
    let bad = json!({"id": "x", "title": "x", "tools": {"t": {"description": "d",
        "implementation": {"kind": "rhai"}}}});
    let resp = f.server.handle(&check(bad)).await;
    assert_eq!(resp.status, 400);
    assert!(
        body_json(&resp)["error"]
            .as_str()
            .unwrap()
            .contains("missing field `script`")
    );
    assert_eq!(f.config_text(), before);
}

#[tokio::test]
async fn keys_for_unknown_providers_are_refused() {
    let f = Fixture::new();
    let resp = f
        .saved(json!({ "config": current_config(&f), "keys": {"ghost": "sk-1"} }))
        .await;
    assert_eq!(resp.status, 400);
}

#[tokio::test]
async fn preview_validates_text() {
    let f = Fixture::new();
    let cookie = f.session().await;
    let route = current_config(&f)["tts"][0].clone();
    let resp = f
        .server
        .handle(&post(
            "/api/preview",
            json!({ "route": route, "text": "  " }),
            Some(&cookie),
        ))
        .await;
    assert_eq!(resp.status, 400);
}

#[tokio::test]
async fn status_reports_version_and_log() {
    let f = Fixture::new();
    let cookie = f.session().await;
    log(format_args!("ui status test line"));
    let resp = f
        .server
        .handle(&request("GET", "/api/status", Some(&cookie)))
        .await;
    assert_eq!(resp.status, 200);
    let body = body_json(&resp);
    assert_eq!(body["version"], env!("CARGO_PKG_VERSION"));
    let log = body["log"].as_array().unwrap();
    assert!(
        log.iter()
            .any(|l| l.as_str().unwrap().ends_with("ui status test line"))
    );
}

#[tokio::test]
async fn status_reports_cooling_routes() {
    let f = Fixture::new();
    let cookie = f.session().await;
    let now = tokio::time::Instant::now();
    let cooldowns = f.server.brain.cooldowns();
    cooldowns.record("llm openrouter/a", Err(&ProviderError::Timeout), now);
    cooldowns.record("llm openrouter/b", Ok(()), now);
    let resp = f
        .server
        .handle(&request("GET", "/api/status", Some(&cookie)))
        .await;
    let body = body_json(&resp);
    let cooling = body["cooldowns"].as_array().unwrap();
    assert_eq!(cooling.len(), 1);
    assert_eq!(cooling[0]["route"], "llm openrouter/a");
    let left = cooling[0]["remaining_ms"].as_u64().unwrap();
    assert!(left > 0 && left <= 20_000, "{left}");
}

#[tokio::test]
async fn log_is_served_without_touching_providers() {
    let f = Fixture::new();
    let cookie = f.session().await;
    log(format_args!("ui log test line"));
    let resp = f
        .server
        .handle(&request("GET", "/api/log", Some(&cookie)))
        .await;
    assert_eq!(resp.status, 200);
    let body = body_json(&resp);
    assert!(body.get("balances").is_none());
    let log = body["log"].as_array().unwrap();
    assert!(
        log.iter()
            .any(|l| l.as_str().unwrap().ends_with("ui log test line"))
    );
}

#[tokio::test]
async fn tools_are_what_the_model_is_offered() {
    let f = Fixture::new();
    let cookie = f.session().await;
    let resp = f
        .server
        .handle(&request("GET", "/api/tools", Some(&cookie)))
        .await;
    assert_eq!(resp.status, 200);
    let body = body_json(&resp);
    let tools = body["tools"].as_array().unwrap();
    let names: Vec<&str> = tools
        .iter()
        .filter_map(|t| t["function"]["name"].as_str())
        .collect();
    assert!(
        names.contains(&"set_timer") && names.contains(&"get_volume"),
        "{names:?}"
    );
    assert!(
        tools
            .iter()
            .all(|t| t["function"]["description"].is_string())
    );
}

#[test]
fn wav_header_describes_the_pcm() {
    let out = wav(&[1, -1, 2], 24_000);
    assert_eq!(out.len(), 44 + 6);
    assert_eq!(&out[..4], b"RIFF");
    assert_eq!(u32::from_le_bytes(out[24..28].try_into().unwrap()), 24_000);
    assert_eq!(u32::from_le_bytes(out[40..44].try_into().unwrap()), 6);
}

const CURRENCY: &str = include_str!("../../../../../docs/examples/plugins/currency.json");

fn with_api(f: &Fixture, base: &str) -> serde_json::Value {
    let mut config = current_config(f);
    config["plugins"] = json!({"api": {"title": "API",
        "connections": {"echo": {"type": "http", "base_url": base, "allow_private": true,
                                 "auth": {"scheme": "Bearer"}}},
        "tools": {"echo": {"description": "d", "uses": ["echo"],
            "parameters": {"type": "object", "properties": {"q": {"type": "string"}}},
            "implementation": {"kind": "http", "url": "/echo/{q}"}}}}});
    config
}

#[tokio::test]
async fn the_example_plugin_imports_and_exports_unchanged() {
    let f = Fixture::new();
    let cookie = f.session().await;
    let manifest: serde_json::Value = serde_json::from_str(CURRENCY).unwrap();
    let resp = f
        .server
        .handle(&post(
            "/api/plugins/check",
            json!({ "config": current_config(&f), "plugin": manifest }),
            Some(&cookie),
        ))
        .await;
    assert_eq!(resp.status, 200, "{}", String::from_utf8_lossy(&resp.body));
    let body = body_json(&resp);
    let mut exported = body["plugin"].clone();
    exported["id"] = body["id"].clone();
    let mut expected = manifest.clone();
    expected["skills"]["currency"]["enabled"] = json!(true);
    expected["skills"]["dollar"]["enabled"] = json!(true);
    assert_eq!(exported, expected);
}

#[tokio::test]
async fn the_yandex_api_key_is_write_only() {
    let f = Fixture::new();
    let mut config = current_config(&f);
    config["yandex"] = json!({ "api_key": "ya-secret" });
    std::fs::write(f.dir.join("config.json"), config.to_string()).unwrap();

    let cookie = f.session().await;
    let view = f
        .server
        .handle(&request("GET", "/api/config", Some(&cookie)))
        .await;
    assert!(!String::from_utf8_lossy(&view.body).contains("ya-secret"));

    let mut config = body_json(&view)["config"].clone();
    assert_eq!(f.saved(json!({ "config": config })).await.status, 200);
    assert_eq!(current_config(&f)["yandex"]["api_key"], "ya-secret");

    config["yandex"]["api_key"] = "ya-new".into();
    assert_eq!(f.saved(json!({ "config": config })).await.status, 200);
    assert_eq!(current_config(&f)["yandex"]["api_key"], "ya-new");
}

#[tokio::test]
async fn connection_secrets_are_write_only() {
    let f = Fixture::new();
    let mut config = with_api(&f, "https://api.example");
    let resp = f.saved(json!({ "config": config.clone() })).await;
    assert_eq!(resp.status, 200);
    let cookie = f.session().await;
    let view = || request("GET", "/api/config", Some(&cookie));
    let shown = body_json(&f.server.handle(&view()).await);
    assert_eq!(shown["connection_keys"]["echo"], false);
    let resp = f
        .saved(json!({ "config": config.clone(), "connection_keys": {"echo": "s3cret"} }))
        .await;
    assert_eq!(resp.status, 200);
    let stored = std::fs::read_to_string(f.dir.join("keys").join("connection-echo")).unwrap();
    assert_eq!(stored, "s3cret\n");
    let shown = body_json(&f.server.handle(&view()).await);
    assert_eq!(shown["connection_keys"]["echo"], true);
    assert!(!shown.to_string().contains("s3cret"));
    config["plugins"]["api"]["connections"]["echo"]
        .as_object_mut()
        .unwrap()
        .remove("auth");
    let resp = f
        .saved(json!({ "config": config, "connection_keys": {"echo": "x"} }))
        .await;
    assert_eq!(resp.status, 400);
}

#[tokio::test]
async fn http_tools_can_be_tried_with_the_secret_hidden() {
    use wiremock::matchers::{header, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};
    let api = MockServer::start().await;
    Mock::given(path("/echo/a%20b"))
        .and(header("authorization", "Bearer typed"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"ok": true})))
        .mount(&api)
        .await;
    let f = Fixture::new();
    let cookie = f.session().await;
    let config = with_api(&f, &api.uri());
    let try_it = |tool: &str, key: serde_json::Value| {
        post(
            "/api/tools/test",
            json!({"config": config, "tool": tool, "arguments": {"q": "a b"}, "key": key}),
            Some(&cookie),
        )
    };
    let resp = f.server.handle(&try_it("echo", json!("typed"))).await;
    assert_eq!(resp.status, 200);
    let body = body_json(&resp);
    assert_eq!(body["result"], json!({"ok": true}));
    assert_eq!(body["status"], 200);
    assert_eq!(body["request"]["headers"]["Authorization"], "Bearer •••");
    assert!(!body.to_string().contains("typed"));
    let body = body_json(&f.server.handle(&try_it("echo", json!(null))).await);
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("secret is not set"),
        "{body}"
    );
    let resp = f.server.handle(&try_it("set_timer", json!(null))).await;
    assert_eq!(resp.status, 400);
}

async fn ha_with_scripts() -> (wiremock::MockServer, PathBuf) {
    use wiremock::matchers::path;
    use wiremock::{Mock, MockServer, ResponseTemplate};
    let ha = MockServer::start().await;
    Mock::given(path("/api/services"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {"domain": "script", "services": {
                "turn_on": {"name": "Turn on"},
                "morning": {"name": "Утро", "description": "Утренний свет",
                    "fields": {"level": {"required": true,
                        "selector": {"number": {"min": 1, "max": 10}}}}}}}
        ])))
        .mount(&ha)
        .await;
    Mock::given(path("/api/states"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {"entity_id": "script.morning", "attributes": {"friendly_name": "Утро"}}
        ])))
        .mount(&ha)
        .await;
    let token = std::env::temp_dir().join(format!("stationd-ha-{}", uuid::Uuid::new_v4()));
    std::fs::write(&token, "t").unwrap();
    (ha, token)
}

#[tokio::test]
async fn ha_scripts_are_listed_and_imported_as_tools() {
    let (ha, token) = ha_with_scripts().await;
    let f = Fixture::with_plugins(
        json!({"home_assistant": {"connections": {"home_assistant": {
        "type": "home_assistant", "base_url": ha.uri(),
        "token_file": token.display().to_string()}}}}),
    );
    let cookie = f.session().await;
    let resp = f
        .server
        .handle(&request("GET", "/api/ha/scripts", Some(&cookie)))
        .await;
    assert_eq!(resp.status, 200, "{}", String::from_utf8_lossy(&resp.body));
    let listed = body_json(&resp);
    assert_eq!(listed["scripts"].as_array().unwrap().len(), 1);
    assert_eq!(listed["scripts"][0]["id"], "morning");
    assert_eq!(
        listed["scripts"][0]["parameters"]["required"],
        json!(["level"])
    );

    let import = |config: serde_json::Value, scripts: serde_json::Value| {
        post(
            "/api/ha/scripts/import",
            json!({"config": config, "scripts": scripts, "skill": true}),
            Some(&cookie),
        )
    };
    let resp = f
        .server
        .handle(&import(current_config(&f), json!(["morning"])))
        .await;
    assert_eq!(resp.status, 200, "{}", String::from_utf8_lossy(&resp.body));
    let body = body_json(&resp);
    assert_eq!(body["id"], "ha_scripts");
    let plugin = &body["plugin"];
    assert_eq!(
        plugin["tools"]["morning"]["implementation"]["kind"],
        "ha_script"
    );
    assert_eq!(plugin["skills"]["ha_scripts"]["tools"], json!(["morning"]));

    let mut config = current_config(&f);
    config["plugins"]["ha_scripts"] = plugin.clone();
    let resp = f.saved(json!({ "config": config })).await;
    assert_eq!(resp.status, 200, "{}", String::from_utf8_lossy(&resp.body));

    let resp = f
        .server
        .handle(&import(current_config(&f), json!(["nope"])))
        .await;
    assert_eq!(resp.status, 400);
    std::fs::remove_file(token).unwrap();
}

#[tokio::test]
async fn ha_scripts_need_home_assistant() {
    let f = Fixture::new();
    let cookie = f.session().await;
    let resp = f
        .server
        .handle(&request("GET", "/api/ha/scripts", Some(&cookie)))
        .await;
    assert_eq!(resp.status, 502);
    assert!(
        body_json(&resp)["error"]
            .as_str()
            .unwrap()
            .contains("not set up")
    );
}

#[tokio::test]
async fn mcp_tools_are_listed_and_tried_from_the_edited_config() {
    use wiremock::matchers::{body_partial_json, header};
    use wiremock::{Mock, MockServer, Request as Seen, ResponseTemplate};
    let server = MockServer::start().await;
    let reply = |result: serde_json::Value| {
        move |req: &Seen| {
            let id = serde_json::from_slice::<serde_json::Value>(&req.body).unwrap()["id"].clone();
            ResponseTemplate::new(200)
                .set_body_json(json!({"jsonrpc": "2.0", "id": id, "result": result.clone()}))
        }
    };
    let rpc = |method: &str| {
        Mock::given(header("authorization", "Bearer typed"))
            .and(body_partial_json(json!({ "method": method })))
    };
    rpc("server/discover")
        .respond_with(reply(json!({"capabilities": {"tools": {}}})))
        .mount(&server)
        .await;
    rpc("tools/list")
        .respond_with(reply(
            json!({"tools": [{"name": "lamp.on", "description": "Свет",
            "inputSchema": {"type": "object", "properties": {"room": {"type": "string"}}}}]}),
        ))
        .mount(&server)
        .await;
    rpc("tools/call")
        .respond_with(reply(
            json!({"content": [{"type": "text", "text": "включено"}]}),
        ))
        .mount(&server)
        .await;
    let f = Fixture::new();
    let cookie = f.session().await;
    let mut config = current_config(&f);
    config["plugins"] = json!({"home": {"title": "Дом",
        "connections": {"ha": {"type": "mcp", "base_url": format!("{}/mcp", server.uri()),
            "allow_private": true, "auth": {"scheme": "Bearer"}}},
        "skills": {"home": {"title": "Дом", "tools": ["ha__lamp_on"]}}}});
    let list = |key: serde_json::Value| {
        post(
            "/api/mcp/tools",
            json!({"config": config, "connection": "ha", "key": key}),
            Some(&cookie),
        )
    };
    let resp = f.server.handle(&list(json!("typed"))).await;
    assert_eq!(resp.status, 200, "{}", String::from_utf8_lossy(&resp.body));
    let tools = body_json(&resp)["tools"].clone();
    assert_eq!(tools[0]["name"], "ha__lamp_on");
    assert_eq!(tools[0]["remote"], "lamp.on");
    assert_eq!(
        tools[0]["parameters"]["properties"]["room"]["type"],
        "string"
    );
    let resp = f.server.handle(&list(json!(null))).await;
    assert_eq!(resp.status, 502);
    assert!(String::from_utf8_lossy(&resp.body).contains("secret is not set"));

    let resp = f
        .server
        .handle(&post(
            "/api/tools/test",
            json!({"config": config, "tool": "ha__lamp_on", "arguments": {"room": "кухня"},
                "key": "typed"}),
            Some(&cookie),
        ))
        .await;
    let body = body_json(&resp);
    assert_eq!(body["result"], "включено", "{body}");
    assert_eq!(body["request"]["name"], "lamp.on");
    assert!(!body.to_string().contains("typed"));

    let resp = f
        .saved(json!({ "config": config, "connection_keys": {"ha": "typed"} }))
        .await;
    assert_eq!(resp.status, 200, "{}", String::from_utf8_lossy(&resp.body));
    let shown = body_json(
        &f.server
            .handle(&request("GET", "/api/config", Some(&cookie)))
            .await,
    );
    assert_eq!(shown["connection_keys"]["ha"], true);
    let health = body_json(
        &f.server
            .handle(&request("GET", "/api/connections", Some(&cookie)))
            .await,
    );
    assert!(health["mcp"].is_object(), "{health}");
}

#[tokio::test]
async fn the_mcp_example_plugin_imports() {
    let f = Fixture::new();
    let cookie = f.session().await;
    let manifest: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../../docs/examples/plugins/ha-mcp.json"
    ))
    .unwrap();
    let resp = f
        .server
        .handle(&post(
            "/api/plugins/check",
            json!({ "config": current_config(&f), "plugin": manifest }),
            Some(&cookie),
        ))
        .await;
    assert_eq!(resp.status, 200, "{}", String::from_utf8_lossy(&resp.body));
    assert_eq!(
        body_json(&resp)["plugin"]["connections"]["ha_mcp"]["type"],
        "mcp"
    );
}

fn rhai_plugin(script: &str) -> serde_json::Value {
    json!({"calc": {"title": "Счёт", "tools": {"add_one": {
        "description": "Прибавляет единицу",
        "parameters": {"type": "object", "properties": {"a": {"type": "integer"}}},
        "implementation": {"kind": "rhai", "script": script}}},
        "skills": {"calc": {"title": "Счёт", "tools": ["add_one"]}}}})
}

fn from(mut req: Request, tls: bool, peer: &str) -> Request {
    req.tls = tls;
    req.peer = Some(peer.parse().unwrap());
    req
}

fn set_cookie(resp: Response) -> String {
    resp.headers
        .into_iter()
        .find(|(n, _)| *n == "Set-Cookie")
        .unwrap()
        .1
}

#[tokio::test]
async fn the_cookie_is_secure_over_tls() {
    let f = Fixture::new();
    let login = post("/api/login", json!({ "password": PASSWORD }), None);
    let plain = set_cookie(
        f.server
            .handle(&from(login.clone(), false, "10.0.0.2"))
            .await,
    );
    assert!(!plain.contains("Secure"), "{plain}");
    let secure = set_cookie(f.server.handle(&from(login, true, "10.0.0.2")).await);
    assert!(secure.ends_with("; Secure"), "{secure}");
    let logout = from(post("/api/logout", json!({}), None), true, "10.0.0.2");
    let gone = set_cookie(f.server.handle(&logout).await);
    assert!(
        gone.contains("Max-Age=0") && gone.contains("Secure"),
        "{gone}"
    );
}

#[tokio::test]
async fn rhai_tools_are_edited_only_over_tls_or_from_the_speaker() {
    let f = Fixture::new();
    let cookie = f.session().await;
    let mut config = current_config(&f);
    config["plugins"] = rhai_plugin("args.a + 1");
    let save = |config: &serde_json::Value| {
        post(
            "/api/config",
            f.current(json!({ "config": config })),
            Some(&cookie),
        )
    };
    let resp = f
        .server
        .handle(&from(save(&config), false, "192.168.1.5"))
        .await;
    assert_eq!(resp.status, 403);
    assert!(
        body_json(&resp)["error"]
            .as_str()
            .unwrap()
            .contains("over HTTPS (ui.tls) or")
    );
    assert!(!f.config_text().contains("add_one"));
    for (tls, peer) in [
        (true, "192.168.1.5"),
        (false, "127.0.0.1"),
        (false, "::ffff:127.0.0.1"),
    ] {
        let resp = f.server.handle(&from(save(&config), tls, peer)).await;
        assert_eq!(resp.status, 200, "{tls} {peer}");
    }
    let mut other = current_config(&f);
    other["assistant"]["system_prompt"] = "Коротко.".into();
    let resp = f
        .server
        .handle(&from(save(&other), false, "192.168.1.5"))
        .await;
    assert_eq!(resp.status, 200, "an unchanged script may stay");
    other["plugins"]["calc"]["tools"]["add_one"]["uses"] = json!(["device"]);
    let resp = f
        .server
        .handle(&from(save(&other), false, "192.168.1.5"))
        .await;
    assert_eq!(
        resp.status, 403,
        "widening what a script reaches is an edit"
    );
    other["plugins"] = json!({});
    let resp = f
        .server
        .handle(&from(save(&other), false, "192.168.1.5"))
        .await;
    assert_eq!(resp.status, 200, "removing a script is allowed");
}

#[tokio::test(flavor = "multi_thread")]
async fn rhai_tools_are_tried_with_logs_and_time() {
    let f = Fixture::new();
    let cookie = f.session().await;
    let mut config = current_config(&f);
    config["plugins"] = rhai_plugin(r#"log("a=" + args.a); args.a + 1"#);
    let test = post(
        "/api/tools/test",
        json!({"config": config, "tool": "add_one", "arguments": {"a": 41}}),
        Some(&cookie),
    );
    let resp = f
        .server
        .handle(&from(test.clone(), false, "192.168.1.5"))
        .await;
    assert_eq!(resp.status, 403);
    let resp = f.server.handle(&from(test, true, "192.168.1.5")).await;
    let out = body_json(&resp);
    assert_eq!(out["result"], 42, "{out}");
    assert_eq!(out["logs"], json!(["a=41"]));
    assert!(out["elapsed_ms"].is_u64());
    config["plugins"] = rhai_plugin("loop {}");
    let test = post(
        "/api/tools/test",
        json!({"config": config, "tool": "add_one"}),
        Some(&cookie),
    );
    let out = body_json(&f.server.handle(&from(test, true, "127.0.0.1")).await);
    assert!(out["error"].is_string(), "{out}");
    let mut bad = rhai_plugin("let = 1");
    bad["calc"]["id"] = json!("calc");
    let check = post(
        "/api/plugins/check",
        json!({"config": current_config(&f), "plugin": bad["calc"]}),
        Some(&cookie),
    );
    let resp = f.server.handle(&check).await;
    assert_eq!(resp.status, 400);
    let err = body_json(&resp)["error"].as_str().unwrap().to_owned();
    assert!(err.contains("line 1"), "{err}");
}

#[tokio::test(flavor = "multi_thread")]
async fn panel_serves_https_with_a_kept_self_signed_certificate() {
    let f = Fixture::new();
    let auto = stationd_assistant::legacy::config::UiTls::default();
    let tls = tls::load(&auto, &f.dir, "127.0.0.1:0").unwrap().unwrap();
    let pem = std::fs::read(f.dir.join(tls::AUTO_CERT)).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for file in [tls::AUTO_CERT, tls::AUTO_KEY] {
            let mode = std::fs::metadata(f.dir.join(file))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }
    let again = tls::load(&auto, &f.dir, "127.0.0.1:0").unwrap().unwrap();
    assert_eq!(again.fingerprint, tls.fingerprint);
    assert_eq!(std::fs::read(f.dir.join(tls::AUTO_CERT)).unwrap(), pem);
    assert_eq!(tls.fingerprint.len(), 32 * 3 - 1);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let mut server = Server::new(f.dir.join("config.json"), PASSWORD, f.server.brain.clone());
    server.fingerprint = Some(tls.fingerprint.clone());
    let restart = Arc::new(Notify::new());
    tokio::spawn(serve(
        listener,
        Arc::new(server),
        restart,
        Some(tls.acceptor),
    ));

    let client = reqwest::Client::builder()
        .tls_certs_only([reqwest::Certificate::from_pem(&pem).unwrap()])
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let base = format!("https://127.0.0.1:{port}");
    let page = client.get(format!("{base}/")).send().await.unwrap();
    assert_eq!(page.status(), 200);
    let login = client
        .post(format!("{base}/api/login"))
        .header("X-Stationd", "1")
        .body(json!({ "password": PASSWORD }).to_string())
        .send()
        .await
        .unwrap();
    let cookie = login.headers()["set-cookie"].to_str().unwrap().to_owned();
    assert!(cookie.contains("; Secure"), "{cookie}");
    let session = cookie.split(';').next().unwrap();
    let status: serde_json::Value = client
        .get(format!("{base}/api/status"))
        .header("Cookie", session)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status["tls"]["fingerprint"], json!(again.fingerprint));

    let plain = client
        .get(format!("http://127.0.0.1:{port}/api/status"))
        .send()
        .await
        .unwrap();
    assert_eq!(plain.status(), 301);
    assert_eq!(
        plain.headers()["location"],
        format!("https://127.0.0.1:{port}/api/status").as_str()
    );
    let stranger = reqwest::Client::builder()
        .tls_certs_only([])
        .build()
        .unwrap()
        .get(format!("{base}/"))
        .send()
        .await;
    assert!(
        stranger.is_err(),
        "an unknown certificate must not be trusted"
    );
}

#[test]
fn tls_can_be_off_or_given_as_files() {
    let ui =
        |v: serde_json::Value| serde_json::from_value::<stationd_assistant::legacy::config::Ui>(v);
    let off = ui(json!({"listen": "0.0.0.0:8080", "password_file": "pw", "tls": "off"})).unwrap();
    assert!(
        tls::load(&off.tls, Path::new("."), &off.listen)
            .unwrap()
            .is_none()
    );
    let files = ui(json!({"listen": "0.0.0.0:8080", "password_file": "pw",
        "tls": {"cert_file": "/nope.crt", "key_file": "/nope.key"}}))
    .unwrap();
    let err = tls::load(&files.tls, Path::new("."), &files.listen)
        .err()
        .unwrap();
    assert!(format!("{err:#}").contains("nope.crt"));
    let absent = ui(json!({"listen": "0.0.0.0:8080", "password_file": "pw"})).unwrap();
    assert_eq!(
        absent.tls,
        stationd_assistant::legacy::config::UiTls::default()
    );
    assert!(ui(json!({"listen": "x", "password_file": "pw", "tls": "on"})).is_err());
}

#[tokio::test]
async fn rhai_scripts_are_compiled_with_the_bad_line() {
    let f = Fixture::new();
    let cookie = f.session().await;
    let check = |script: &str| {
        post(
            "/api/rhai/check",
            json!({ "script": script }),
            Some(&cookie),
        )
    };
    let out = body_json(
        &f.server
            .handle(&check(
                "let a = 1;
let b = ;",
            ))
            .await,
    );
    assert_eq!(out["line"], 2, "{out}");
    assert!(out["error"].is_string());
    let out = body_json(&f.server.handle(&check("let a = 1; a")).await);
    assert_eq!(out, json!({}));
}

const RAIN: &str = include_str!("../../../../../docs/examples/plugins/rain-watering.rhai.json");

#[tokio::test(flavor = "multi_thread")]
async fn the_rhai_example_imports_and_advises_from_the_forecast() {
    use wiremock::matchers::{path, query_param};
    let server = wiremock::MockServer::start().await;
    let hour = jiff::Timestamp::now().as_second() / 3600 * 3600;
    let times: Vec<String> = (-30..40)
        .map(|h| {
            jiff::Timestamp::from_second(hour + h * 3600)
                .unwrap()
                .strftime("%Y-%m-%dT%H:00")
                .to_string()
        })
        .collect();
    let rain: Vec<f64> = (-30..40).map(|h| if h < 0 { 0.5 } else { 0.0 }).collect();
    wiremock::Mock::given(path("/v1/forecast"))
        .and(query_param("latitude", "55.75"))
        .and(query_param("past_days", "1"))
        .respond_with(
            wiremock::ResponseTemplate::new(200)
                .set_body_json(json!({"hourly": {"time": times, "precipitation": rain}})),
        )
        .mount(&server)
        .await;
    let f = Fixture::new();
    let cookie = f.session().await;
    let manifest: serde_json::Value = serde_json::from_str(RAIN).unwrap();
    let resp = f
        .server
        .handle(&post(
            "/api/plugins/check",
            json!({ "config": current_config(&f), "plugin": manifest }),
            Some(&cookie),
        ))
        .await;
    assert_eq!(resp.status, 200, "{}", String::from_utf8_lossy(&resp.body));
    let mut config = current_config(&f);
    let mut plugin = body_json(&resp)["plugin"].clone();
    plugin["connections"]["rain_forecast"]["base_url"] = json!(server.uri());
    plugin["connections"]["rain_forecast"]["allow_private"] = json!(true);
    config["plugins"]["rain_watering"] = plugin;
    let test = post(
        "/api/tools/test",
        json!({"config": config, "tool": "watering_advice",
               "arguments": {"latitude": 55.75, "longitude": 37.62}}),
        Some(&cookie),
    );
    let out = body_json(&f.server.handle(&from(test, true, "10.0.0.2")).await);
    assert_eq!(out["result"]["rain_last_24h_mm"], 12.0, "{out}");
    assert_eq!(out["result"]["rain_next_mm"], 0.0, "{out}");
    assert_eq!(
        out["result"]["advice"],
        "земля ещё влажная, поливать не нужно"
    );
}

#[tokio::test]
async fn speech_check_tries_an_unsaved_engine() {
    let f = Fixture::new();
    let cookie = f.session().await;
    let (address, _seen) = stationd_providers::legacy::speech::wyoming::fake::serve().await;
    let mut config = current_config(&f);
    config["providers"]["piper"] = json!({"kind": "wyoming", "address": address});
    let check = |stage: &str| {
        post(
            "/api/speech/check",
            json!({"config": config.clone(), "provider": "piper", "stage": stage}),
            Some(&cookie),
        )
    };
    let resp = f.server.handle(&check("stt")).await;
    assert_eq!(resp.status, 200, "{}", String::from_utf8_lossy(&resp.body));
    let heard = body_json(&resp);
    assert!(heard["text"].as_str().unwrap().ends_with("samples"));
    assert_eq!(
        heard["expected"],
        stationd_assistant::legacy::speech::TEST_CLIP_TEXT
    );
    let said = body_json(&f.server.handle(&check("tts")).await);
    assert_eq!(said["format"], "PCM 16 бит, моно, 22050 Гц");
    assert_eq!(said["duration_ms"], 0, "4 samples are under a millisecond");
    let resp = f
        .server
        .handle(&post(
            "/api/speech/health",
            json!({ "config": config }),
            Some(&cookie),
        ))
        .await;
    let health = body_json(&resp);
    assert_eq!(health["providers"]["piper"]["ok"], true);
    assert!(health["providers"].get("openrouter").is_none());
}

#[tokio::test]
async fn engines_without_keys_save_and_keys_for_them_are_refused() {
    let f = Fixture::new();
    let mut config = current_config(&f);
    config["providers"]["piper"] = json!({"kind": "wyoming", "address": "127.0.0.1:10200"});
    let resp = f
        .saved(json!({ "config": config.clone(), "keys": {"piper": "x"} }))
        .await;
    assert_eq!(resp.status, 400);
    assert!(String::from_utf8_lossy(&resp.body).contains("takes no key"));
    let resp = f.saved(json!({ "config": config })).await;
    assert_eq!(resp.status, 200);
    let cookie = f.session().await;
    let view = body_json(
        &f.server
            .handle(&request("GET", "/api/config", Some(&cookie)))
            .await,
    );
    assert_eq!(view["config"]["providers"]["openrouter"]["kind"], "openai");
    assert_eq!(view["keys"], json!({"openrouter": true}));
}

#[test]
fn a_repeated_connection_error_is_logged_once_until_quiet() {
    let repeats = Repeats::default();
    let ip: IpAddr = "192.168.1.5".parse().unwrap();
    let t = Instant::now();
    let err = "io: received fatal alert: CertificateUnknown";
    assert!(repeats.fresh(ip, err, t));
    assert!(!repeats.fresh(ip, err, t + Duration::from_secs(3)));
    assert!(repeats.fresh(ip, "io: other", t + Duration::from_secs(4)));
    assert!(repeats.fresh(
        "192.168.1.6".parse().unwrap(),
        err,
        t + Duration::from_secs(5)
    ));
    assert!(!repeats.fresh(ip, err, t + Duration::from_secs(60)));
    assert!(repeats.fresh(ip, err, t + Duration::from_secs(121)));
}

#[tokio::test]
async fn talks_are_served_a_page_at_a_time() {
    let f = Fixture::new();
    let cookie = f.session().await;
    let ids = [
        "aaaaaaaa-0000-4000-8000-000000000001",
        "aaaaaaaa-0000-4000-8000-000000000002",
    ];
    for id in ids {
        log(format_args!("{id}: stt 1 ms via local asr: ui talks test"));
    }
    let page = |q: String| {
        let f = &f;
        let cookie = cookie.clone();
        async move {
            let resp = f
                .server
                .handle(&request("GET", &format!("/api/talks?{q}"), Some(&cookie)))
                .await;
            assert_eq!(resp.status, 200);
            body_json(&resp)
        }
    };
    let newest = page("n=1".into()).await;
    let log = newest["log"].as_array().unwrap();
    assert!(
        log.iter().all(|l| l.as_str().unwrap().contains(ids[1])),
        "{log:?}"
    );
    assert_eq!(newest["older"], ids[1]);
    let older = page(format!("n=1&before={}", ids[1])).await;
    assert!(
        older["log"][0].as_str().unwrap().contains(ids[0]),
        "{older}"
    );
}
