use super::*;
use crate::config::Secret;
use crate::providers::{ProviderError, http_client};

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
        let schedule = crate::schedule::Schedule::load(None, jiff::tz::TimeZone::UTC).unwrap();
        let brain =
            Brain::new(config, keys, http_client().unwrap()).with_schedule(Arc::new(schedule));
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
            .handle(&post("/api/config", body, Some(&cookie)))
            .await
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
        "listen": "127.0.0.1:8443",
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
        body: Vec::new(),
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
async fn catalog_lists_built_in_plugins() {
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
        ["home_assistant", "weather", "news", "radio", "device"]
    );
    assert_eq!(body["plugins"][0]["skills"][0]["ha_domains"][0], "light");
    assert_eq!(
        body["plugins"][3]["tools"][0]["uses"],
        json!(["radio", "device"])
    );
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
    let good = json!({"id": "music", "title": "Музыка", "skills": {"music": {
        "title": "Музыка", "tools": ["play_radio"], "examples": ["Включи музыку"]}}});
    let resp = f.server.handle(&check(good)).await;
    assert_eq!(resp.status, 200);
    let body = body_json(&resp);
    assert_eq!(
        (body["id"].as_str(), body["replaces"].as_bool()),
        (Some("music"), Some(false))
    );
    assert_eq!(body["plugin"]["skills"]["music"]["enabled"], true);
    let bad = json!({"id": "x", "title": "x", "tools": {"t": {"description": "d",
        "implementation": {"kind": "rhai"}}}});
    let resp = f.server.handle(&check(bad)).await;
    assert_eq!(resp.status, 400);
    assert!(
        body_json(&resp)["error"]
            .as_str()
            .unwrap()
            .contains("not supported yet")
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

const CURRENCY: &str = include_str!("../../../docs/examples/plugins/currency.json");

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
    let manifest: serde_json::Value =
        serde_json::from_str(include_str!("../../../docs/examples/plugins/ha-mcp.json")).unwrap();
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
