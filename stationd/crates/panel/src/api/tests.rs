use stationd_assistant::{Answerer, Outcome, Turn};
use stationd_core::testing::Recorder;
use stationd_helpers::http::tls_provider;
use stationd_helpers::lock;
use stationd_helpers::testing::temp_dir;
use stationd_providers::testing::{Asked, Script, Sent};
use stationd_providers::{ModelList, ProviderStatus};

use super::*;

const PASSWORD: &str = "correct horse";
const KEY: &str = "sk-old-0123456789";

struct Fixture {
    dir: PathBuf,
    api: Api,
    asked: Sent,
}

impl Fixture {
    async fn new() -> Self {
        Self::with(json!({}), Script::default()).await
    }

    async fn with(config: Value, script: Script) -> Self {
        let dir = temp_dir("panel");
        let keys = dir.join("keys");
        std::fs::create_dir_all(keys.join("providers")).unwrap();
        std::fs::write(keys.join("ui-password"), PASSWORD).unwrap();
        std::fs::write(keys.join("providers/openrouter"), KEY).unwrap();
        std::fs::write(dir.join("config.json"), config.to_string()).unwrap();
        let (engines, asked) = stationd_providers::testing::engines(script);
        let (cloud, _) = stationd_cloud::testing::server(Default::default()).await;
        let skills = stationd_skills::testing::skills(Vec::new(), BTreeMap::new(), Vec::new());
        let speaker = Recorder::new();
        let assistant =
            stationd_assistant::testing::assistant(&dir, engines, skills, cloud, speaker);
        let wifi = Wifi::start(&dir, "RU");
        let auth = Auth::load(&dir).unwrap();
        let api = Api::new(&dir, assistant, wifi, auth, "AB:CD".into());
        Self { dir, api, asked }
    }

    async fn session(&self) -> String {
        let login = post("/api/login", &json!({"password": PASSWORD}));
        let resp = self.api.answer(&login).await;
        assert_eq!(resp.status, 200);
        cookie(&resp).split(';').next().unwrap().to_owned()
    }

    async fn ask(&self, mut req: Request) -> (u16, Value) {
        req.headers.push(("Cookie".into(), self.session().await));
        let resp = self.api.answer(&req).await;
        let body = serde_json::from_slice(&resp.body).unwrap();
        (resp.status, body)
    }

    async fn get(&self, path: &str) -> Value {
        let (status, body) = self.ask(request("GET", path)).await;
        assert_eq!(status, 200, "{path}: {body}");
        body
    }

    async fn post(&self, path: &str, body: Value) -> (u16, Value) {
        self.ask(post(path, &body)).await
    }

    fn config_text(&self) -> String {
        std::fs::read_to_string(self.dir.join("config.json")).unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn request(method: &str, path: &str) -> Request {
    Request {
        method: method.into(),
        path: path.into(),
        headers: vec![("X-Stationd".into(), "1".into())],
        ..Request::default()
    }
}

fn post(path: &str, body: &Value) -> Request {
    Request {
        body: body.to_string().into_bytes(),
        ..request("POST", path)
    }
}

fn cookie(resp: &Response) -> &str {
    let mut headers = resp.headers.iter();
    &headers.find(|(n, _)| *n == "Set-Cookie").unwrap().1
}

fn model(id: &str) -> Value {
    json!({"provider": "openrouter", "model": id})
}

#[tokio::test]
async fn everything_but_the_page_and_the_login_needs_a_session() {
    let f = Fixture::new().await;
    assert_eq!(f.api.answer(&request("GET", "/")).await.status, 200);
    let mut forged = request("GET", "/api/config");
    let made_up = "stationd_session=99999999999.abc";
    forged.headers.push(("Cookie".into(), made_up.into()));
    for req in [
        forged,
        request("GET", "/api/home"),
        request("GET", "/api/talks"),
        request("GET", "/api/log"),
        request("GET", "/api/wifi"),
        post("/api/config", &json!({"patch": {}})),
        post("/api/logout", &json!({})),
        post("/api/models/add", &json!({})),
    ] {
        assert_eq!(f.api.answer(&req).await.status, 401, "{}", req.path);
    }
    assert_eq!(f.ask(request("GET", "/api/status")).await.0, 404);
}

#[tokio::test(start_paused = true)]
async fn a_wrong_password_is_refused_slowly() {
    let f = Fixture::new().await;
    let started = tokio::time::Instant::now();
    let login = post("/api/login", &json!({"password": "nope"}));
    let resp = f.api.answer(&login).await;
    assert_eq!(resp.status, 401);
    assert!(resp.headers.is_empty());
    assert!(started.elapsed() >= FAILED_LOGIN_DELAY);
}

#[tokio::test]
async fn whatever_can_change_something_needs_the_csrf_header() {
    let f = Fixture::new().await;
    let session = f.session().await;
    for method in ["POST", "PUT", "DELETE"] {
        let mut req = post("/api/config", &json!({"patch": {}}));
        req.method = method.into();
        req.headers = vec![("Cookie".into(), session.clone())];
        assert_eq!(f.api.answer(&req).await.status, 403, "{method}");
    }
    let mut login = post("/api/login", &json!({"password": PASSWORD}));
    login.headers.clear();
    assert_eq!(f.api.answer(&login).await.status, 403);
}

#[tokio::test]
async fn the_cookie_is_only_for_https_and_logout_ends_it() {
    let f = Fixture::new().await;
    let login = post("/api/login", &json!({"password": PASSWORD}));
    let resp = f.api.answer(&login).await;
    for part in ["; HttpOnly", "; SameSite=Strict", "; Secure"] {
        assert!(cookie(&resp).contains(part), "{part}");
    }
    let mut logout = post("/api/logout", &json!({}));
    logout.headers.push(("Cookie".into(), f.session().await));
    let resp = f.api.answer(&logout).await;
    assert!(cookie(&resp).starts_with("stationd_session=; Max-Age=0;"));
}

#[tokio::test]
async fn no_answer_holds_a_secret() {
    let script = Script {
        tries: [Ok("Привет!".into())].into(),
        ..Script::default()
    };
    let f = Fixture::with(json!({"providers": {"openrouter": {}}}), script).await;
    let secrets = json!({"integrations/home_assistant/token": "ha-0123456789"});
    let saved = json!({"patch": {}, "secrets": secrets});
    let (status, answer) = f.post("/api/config", saved).await;
    assert_eq!(status, 200, "{answer}");
    let add = json!({"preset": "groq", "key": "gsk-0123456789", "model": {"id": "m"}});
    let (status, added) = f.post("/api/models/add", add).await;
    assert_eq!(status, 200, "{added}");
    let mut answers = vec![answer, added];
    let known = json!([
        "providers/groq",
        "providers/openrouter",
        "integrations/home_assistant/token"
    ]);
    assert_eq!(f.get("/api/config").await["secrets"], known);
    for path in [
        "/api/home",
        "/api/config",
        "/api/models",
        "/api/integrations",
        "/api/talks",
        "/api/log",
        "/api/load",
        "/api/wifi",
    ] {
        answers.push(f.get(path).await);
    }
    let answers = json!(answers).to_string();
    for secret in [KEY, "ha-0123456789", "gsk-0123456789", PASSWORD] {
        assert!(!answers.contains(secret), "{secret}");
    }
}

#[tokio::test]
async fn the_config_is_shown_as_its_file_is_now() {
    let f = Fixture::new().await;
    let by_hand = json!({"record_phrases": true, "panel": {"listen": "0.0.0.0:9000"}});
    std::fs::write(f.dir.join("config.json"), by_hand.to_string()).unwrap();
    let view = f.get("/api/config").await;
    assert_eq!(view["config"], json!({"record_phrases": true}));
    assert_eq!(view["defaults"]["record_phrases"], false);
    assert!(view["defaults"].get("panel").is_none());
    let (status, saved) = f
        .post(
            "/api/config",
            json!({"patch": {"providers": {"openrouter": {}}, "models": [model("m")]},
                   "revision": view["revision"]}),
        )
        .await;
    assert_eq!(status, 200, "{saved}");
    assert_eq!(f.get("/api/config").await["revision"], saved["revision"]);
}

#[tokio::test]
async fn a_change_of_a_list_needs_the_revision_it_was_made_on() {
    let f = Fixture::new().await;
    let revision = f.get("/api/config").await["revision"].take();
    let before = f.config_text();
    let list = json!({"router": {"alice_first": ["news"]}});
    for refused in [
        json!({"patch": list}),
        json!({"patch": {}, "replace": true}),
        json!({"secrets": {}}),
    ] {
        assert_eq!(f.post("/api/config", refused.clone()).await.0, 422);
        assert_eq!(f.config_text(), before, "{refused}");
    }
    let toggle = json!({"patch": {"record_phrases": true}});
    assert_eq!(f.post("/api/config", toggle).await.0, 200);
    let after = f.config_text();
    let stale = json!({"patch": list, "revision": revision});
    let (status, answer) = f.post("/api/config", stale).await;
    assert_eq!(status, 409, "{answer}");
    assert_eq!(f.config_text(), after);
}

#[tokio::test]
async fn a_bad_value_is_refused_with_its_place() {
    let f = Fixture::new().await;
    let revision = f.get("/api/config").await["revision"].take();
    let voices = json!([{"provider": "openrouter", "model": 5}]);
    let patch = json!({"patch": {"voices": voices}, "revision": revision});
    let (status, answer) = f.post("/api/config", patch).await;
    assert_eq!((status, &answer["path"]), (422, &json!("voices[0].model")));
    assert!(answer["error"].is_string());
    assert_eq!(f.config_text(), "{}");
}

#[tokio::test]
async fn the_address_of_the_panel_cannot_be_changed_or_lost() {
    let panel = json!({"listen": "0.0.0.0:9000"});
    let f = Fixture::with(json!({"panel": panel}), Script::default()).await;
    let mine = json!({"patch": {"panel": {"listen": "127.0.0.1:1"}}});
    let (status, answer) = f.post("/api/config", mine).await;
    assert_eq!((status, &answer["path"]), (422, &json!("panel")));
    let revision = f.get("/api/config").await["revision"].take();
    let raw = json!({"patch": {"record_phrases": true}, "replace": true, "revision": revision});
    assert_eq!(f.post("/api/config", raw).await.0, 200);
    let kept: Value = serde_json::from_str(&f.config_text()).unwrap();
    assert_eq!(kept, json!({"panel": panel, "record_phrases": true}));
}

#[tokio::test]
async fn home_and_models_are_completed_here() {
    let status = ProviderStatus {
        id: "openrouter".into(),
        balance: Some(4.2),
        ..ProviderStatus::default()
    };
    let script = Script {
        status: vec![status],
        ..Script::default()
    };
    let f = Fixture::with(json!({}), script).await;
    let home = f.get("/api/home").await;
    assert_eq!(home["fingerprint"], "AB:CD");
    assert!(home.get("wifi").is_some() && home["problems"].is_array());
    let models = f.get("/api/models").await;
    assert_eq!(models["alice"]["state"], "ok");
    assert_eq!(models["providers"][0]["balance"], 4.2);
    let routes = f.get("/api/integrations").await["routes"].take();
    assert_eq!(routes[0]["id"], "chat");
    assert_eq!(routes[0]["folder"], Value::Null);
}

#[test]
fn home_shows_the_network_the_speaker_is_in() {
    let view = json!({"status": {"ssid": "Дом", "ip": "10.0.0.2", "state": "x"}, "quality": 84});
    let brief = json!({"ssid": "Дом", "quality": 84, "ip": "10.0.0.2"});
    assert_eq!(joined(&view), brief);
    assert_eq!(joined(&json!({"status": null})), Value::Null);
}

#[tokio::test]
async fn lists_of_models_tell_a_wrong_key_from_a_dead_service() {
    let wrong = AskError::Field {
        field: "key",
        error: "Ключ не подходит".into(),
    };
    let script = Script {
        models: [
            Err(wrong),
            Err(AskError::Remote("не ответил".into())),
            Ok(ModelList::default()),
        ]
        .into(),
        ..Script::default()
    };
    let f = Fixture::with(json!({}), script).await;
    let ask = json!({"preset": "openrouter", "key": "k", "stage": "voices"});
    let (status, answer) = f.post("/api/models/list", ask.clone()).await;
    assert_eq!((status, &answer["field"]), (422, &json!("key")));
    assert_eq!(f.post("/api/models/list", ask.clone()).await.0, 502);
    let empty = json!({"models": [], "stale": false});
    assert_eq!(f.post("/api/models/list", ask).await, (200, empty));
}

#[tokio::test]
async fn a_failed_trial_of_speech_is_told_in_words() {
    let wrong = || stationd_core::ProviderError::Status {
        status: 401,
        body: "{\"error\": \"Incorrect API key\"}".into(),
    };
    let script = Script {
        hear: [Err(wrong())].into(),
        speak: [Err(wrong())].into(),
        ..Script::default()
    };
    let f = Fixture::with(json!({}), script).await;
    let route = json!({"provider": "openrouter"});
    for (path, ask) in [
        ("/api/speech/check", json!({"route": route})),
        (
            "/api/speech/preview",
            json!({"route": route, "text": "раз"}),
        ),
    ] {
        let told = json!({"error": "Ключ не подходит"});
        assert_eq!(f.post(path, ask).await, (502, told), "{path}");
    }
}

#[tokio::test]
async fn a_model_is_tried_before_it_is_saved() {
    let refused = AskError::Field {
        field: "key",
        error: "Ключ не подходит".into(),
    };
    let script = Script {
        tries: [Err(refused), Ok("Привет!".into())].into(),
        ..Script::default()
    };
    let f = Fixture::with(json!({}), script).await;
    let add = json!({"preset": "groq", "key": "gsk", "model": {"id": "m"}});
    let (status, answer) = f.post("/api/models/add", add.clone()).await;
    assert_eq!((status, &answer["field"]), (422, &json!("key")));
    assert_eq!(f.config_text(), "{}");

    let engines = f.api.assistant.engines();
    let rests = engines.cooldowns();
    let failed = stationd_core::ProviderError::Timeout;
    rests.record("groq/m", Err(&failed), Instant::now());
    let (status, answer) = f.post("/api/models/add", add).await;
    assert_eq!((status, &answer["said"]), (200, &json!("Привет!")));
    assert!(answer["ms"].is_u64());
    assert_eq!(answer["revision"], f.get("/api/config").await["revision"]);
    assert!(!rests.is_cooling("groq/m", Instant::now()), "it answers");

    // The script has no answer left: this one is not tried.
    let more = json!({"provider": "groq", "model": {"id": "n"}, "first": false, "unchecked": true});
    assert_eq!(f.post("/api/models/add", more).await.0, 200);
    let config = f.get("/api/config").await["config"].take();
    let groq = |id: &str| json!({"provider": "groq", "model": id});
    assert_eq!(config["models"], json!([groq("m"), groq("n")]));
    let asked = lock(&f.asked);
    assert!(
        matches!(&asked[..], [Asked::TryModel(..), Asked::TryModel(a, _)]
        if a.key.as_ref().is_some_and(|k| k.expose() == "gsk"))
    );
}

#[test]
fn a_folder_is_deleted_only_by_an_explicit_null() {
    let write = |body: Value| serde_json::from_value::<Write>(body);
    assert!(write(json!({"id": "a"})).is_err());
    assert!(write(json!({"id": "a", "files": null})).is_ok_and(|w| w.files.is_none()));
    let files = write(json!({"id": "a", "files": {"b.rhai": null}})).unwrap();
    assert_eq!(files.files, Some([("b.rhai".into(), None)].into()));
}

#[tokio::test]
async fn talks_are_served_a_page_at_a_time() {
    let f = Fixture::new().await;
    for id in ["a", "b", "c"] {
        let turn = Turn {
            id: id.into(),
            at: 0,
            text: "привет".into(),
            answer: "Привет!".into(),
            ms: 5,
            outcome: Outcome::Ok,
            by: Answerer::Alice,
            error: String::new(),
            steps: Vec::new(),
        };
        stationd_assistant::testing::said(&f.api.assistant, turn);
    }
    let page = f.get("/api/talks?n=2").await;
    assert_eq!(page["talks"][0]["id"], "c");
    assert_eq!(page["older"], "b");
    let page = f.get("/api/talks?n=2&before=b").await;
    assert_eq!(page["talks"].as_array().unwrap().len(), 1);
    assert_eq!(page["older"], Value::Null);
}

#[tokio::test]
async fn the_log_is_served() {
    let f = Fixture::new().await;
    journal::log(format_args!("panel log test"));
    let page = f.get("/api/log?kb=1").await;
    let lines = page["log"].as_array().unwrap().iter();
    let mut lines = lines.map(|l| l.as_str().unwrap());
    assert!(lines.any(|l| l.ends_with("panel log test")));
    assert_eq!(page["more"], false);
}

#[tokio::test]
async fn bad_requests_go_no_further() {
    let f = Fixture::new().await;
    let route = json!({"provider": "openrouter"});
    for text in [String::new(), " ".into(), "я".repeat(PREVIEW_MAX_CHARS + 1)] {
        let ask = json!({"route": route, "text": text});
        let (status, answer) = f.post("/api/speech/preview", ask).await;
        assert_eq!((status, &answer["field"]), (422, &json!("text")));
    }
    let short = json!({"action": "save", "ssid": "Дом", "password": "1234"});
    for (path, body) in [
        ("/api/wifi/change", short),
        ("/api/wifi/change", json!({"action": "format"})),
        ("/api/speech/check", json!({"route": {}})),
        ("/api/integrations/files", json!({"id": "weather"})),
    ] {
        let (status, answer) = f.post(path, body).await;
        assert_eq!(status, 422, "{path}: {answer}");
        assert!(answer["error"].is_string());
    }
}

/// Over a real socket, as a browser does it.
#[tokio::test(flavor = "multi_thread")]
async fn the_panel_is_served_over_https_only() {
    let f = Fixture::with(
        json!({"panel": {"listen": "127.0.0.1:0"}}),
        Script::default(),
    )
    .await;
    let (assistant, wifi) = (f.api.assistant.clone(), f.api.wifi.clone());
    let at = crate::start(&f.dir, assistant, wifi).await.unwrap();
    let pem = std::fs::read(f.dir.join("ui-tls.crt")).unwrap();
    let _ = tls_provider().install_default();
    let trusting = |certs: Vec<reqwest::Certificate>| {
        reqwest::Client::builder()
            .tls_certs_only(certs)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap()
    };
    let client = trusting(vec![reqwest::Certificate::from_pem(&pem).unwrap()]);
    let page = client.get(format!("https://{at}/")).send().await.unwrap();
    assert_eq!(page.status(), 200);
    assert_eq!(page.headers()["content-encoding"], "gzip");
    let packed = page.bytes().await.unwrap();
    assert!(packed.starts_with(&[0x1f, 0x8b]));

    let login = client
        .post(format!("https://{at}/api/login"))
        .header("X-Stationd", "1")
        .body(json!({"password": PASSWORD}).to_string());
    let login = login.send().await.unwrap();
    let session = login.headers()["set-cookie"].to_str().unwrap();
    let session = session.split(';').next().unwrap();
    let home = client
        .get(format!("https://{at}/api/home"))
        .header("Cookie", session);
    let home: Value = home.send().await.unwrap().json().await.unwrap();
    assert_eq!(home["fingerprint"].as_str().unwrap().len(), 32 * 3 - 1);

    let plain = client.get(format!("http://{at}/api/home")).send();
    let plain = plain.await.unwrap();
    assert_eq!(plain.status(), 301);
    assert_eq!(
        plain.headers()["location"],
        format!("https://{at}/api/home").as_str()
    );
    let stranger = trusting(Vec::new()).get(format!("https://{at}/")).send();
    assert!(stranger.await.is_err(), "an unknown certificate is trusted");
}
