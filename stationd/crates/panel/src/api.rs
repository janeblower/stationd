//! The HTTP API.
//!
//! Every request that can change something must carry the `X-Stationd` header:
//! a cross-site page cannot set it without a CORS preflight, which is never
//! granted. The session cookie is also `SameSite=Strict`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use stationd_assistant::{Assistant, CHECK_PHRASE, Config, Edit, EditError};
use stationd_helpers::audio::wav;
use stationd_helpers::http_server::{Request, Response};
use stationd_helpers::{journal, json::sparse, sysload};
use stationd_providers::{AskError, HearingRoute, VoiceRoute};
use stationd_wifi::{Ask, Change, Mode, Wifi};

use crate::auth::{Auth, SESSION_TTL_S};
use crate::models::Add;

/// The page, gzipped.
static PAGE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/index.html.gz"));
const COOKIE: &str = "stationd_session";
const CSRF_HEADER: &str = "x-stationd";
const FAILED_LOGIN_DELAY: Duration = Duration::from_secs(1);
const PREVIEW_MAX_CHARS: usize = 300;
/// The home page does not wait longer for a wpa_supplicant that hangs.
const WIFI_WAIT: Duration = Duration::from_secs(2);
const TALKS: usize = 15;
const TALKS_MAX: usize = 200;
const LOG_KB: u64 = 256;
/// The route of questions no skill is needed for.
const CHAT: (&str, &str) = (
    "chat",
    "разговор и знания без интернета, например «расскажи анекдот», «что такое фотосинтез»",
);

/// The error is an answer too.
type Answer<T = Value> = Result<T, Response>;

pub struct Api {
    dir: PathBuf,
    assistant: Arc<Assistant>,
    wifi: Arc<Wifi>,
    auth: Auth,
    fingerprint: String,
    /// Serializes logins so that failed ones are rate limited by their delay.
    login_gate: tokio::sync::Mutex<()>,
    /// Makes the revision check and the write one step.
    save_gate: tokio::sync::Mutex<()>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Login {
    password: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Write {
    id: String,
    /// `null` deletes the folder, so leaving it out must not mean that.
    #[serde(deserialize_with = "Option::deserialize")]
    files: Option<BTreeMap<String, Option<String>>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Hear {
    route: HearingRoute,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Preview {
    route: VoiceRoute,
    text: String,
}

impl Api {
    pub fn new(
        dir: &Path,
        assistant: Arc<Assistant>,
        wifi: Arc<Wifi>,
        auth: Auth,
        fingerprint: String,
    ) -> Self {
        Self {
            dir: dir.to_owned(),
            assistant,
            wifi,
            auth,
            fingerprint,
            login_gate: tokio::sync::Mutex::default(),
            save_gate: tokio::sync::Mutex::default(),
        }
    }

    pub async fn answer(&self, req: &Request) -> Response {
        self.route(req).await.unwrap_or_else(|refused| refused)
    }

    async fn route(&self, req: &Request) -> Answer<Response> {
        let (path, query) = req.path.split_once('?').unwrap_or((&req.path, ""));
        let endpoint = (req.method.as_str(), path);
        if endpoint == ("GET", "/") {
            return Ok(Response::new(200, "text/html; charset=utf-8", PAGE)
                .with_header("Content-Encoding", "gzip"));
        }
        if req.method != "GET" && req.header(CSRF_HEADER) != Some("1") {
            return Err(Response::error(403, "Нет заголовка X-Stationd"));
        }
        if endpoint == ("POST", "/api/login") {
            return self.login(body(req)?).await;
        }
        let session = req.cookie(COOKIE).unwrap_or_default();
        if !self.auth.session_valid(session, now_s()) {
            return Err(Response::error(401, "Нужно войти"));
        }
        match endpoint {
            ("POST", "/api/logout") => Ok(with_cookie("; Max-Age=0")),
            ("POST", "/api/speech/preview") => self.preview(body(req)?).await,
            _ => Ok(Response::json(200, &self.json(endpoint, query, req).await?)),
        }
    }

    async fn json(&self, endpoint: (&str, &str), query: &str, req: &Request) -> Answer {
        let answer = match endpoint {
            ("GET", "/api/home") => self.home().await,
            ("GET", "/api/config") => self.config_view(),
            ("POST", "/api/config") => self.save(body(req)?).await?,
            ("GET", "/api/models") => self.models_view(),
            ("POST", "/api/models/list") => {
                let listed = self.assistant.engines().models(&body(req)?).await;
                json!(listed.map_err(ask_error)?)
            }
            ("POST", "/api/models/add") => self.add_model(body(req)?).await?,
            ("GET", "/api/integrations") => self.integrations(),
            ("POST", "/api/integrations/check") => {
                let checked = self.assistant.skills().check(body(req)?).await;
                checked.map_err(|why| Response::error(422, &why))?
            }
            ("POST", "/api/integrations/options") => {
                let options = self.assistant.skills().options(body(req)?).await;
                json!({"options": options.map_err(|why| Response::error(502, &why))?})
            }
            ("GET", "/api/integrations/files") => self.files(query)?,
            ("POST", "/api/integrations/files") => self.write_files(body(req)?).await?,
            ("POST", "/api/integrations/try") => self.assistant.skills().try_tool(body(req)?).await,
            ("GET", "/api/talks") => self.talks(query),
            ("GET", "/api/log") => log_view(query).await,
            ("GET", "/api/load") => sysload::view(),
            ("POST", "/api/speech/check") => self.check_hearing(body(req)?).await?,
            ("GET", "/api/wifi") => self.wifi.view().await,
            ("POST", "/api/wifi/scan") => self.wifi_scan().await?,
            ("POST", "/api/wifi/change") => self.wifi_change(body(req)?)?,
            ("POST", "/api/wifi/setup") => self.wifi_ask(Ask::Toggle)?,
            _ => return Err(Response::error(404, "Нет такого адреса")),
        };
        Ok(answer)
    }

    async fn login(&self, login: Login) -> Answer<Response> {
        let _gate = self.login_gate.lock().await;
        if !self.auth.password_matches(&login.password) {
            tokio::time::sleep(FAILED_LOGIN_DELAY).await;
            return Err(Response::error(401, "Неверный пароль"));
        }
        let token = self.auth.issue(now_s());
        Ok(with_cookie(&format!("{token}; Max-Age={SESSION_TTL_S}")))
    }

    async fn home(&self) -> Value {
        let mut home = self.assistant.home();
        let wifi = tokio::time::timeout(WIFI_WAIT, self.wifi.view()).await;
        home["wifi"] = joined(&wifi.unwrap_or_default());
        home["fingerprint"] = json!(self.fingerprint);
        home
    }

    /// The config as the file has it now, which an edit is laid over, and its
    /// revision. A change in between only makes the next save ask to reload.
    fn config(&self) -> (Config, String) {
        let revision = self.assistant.revision();
        (Config::load(&self.dir).0, revision)
    }

    /// Without `panel`, which a save refuses: a wrong address cuts the panel
    /// off, and only SSH helps then.
    fn config_view(&self) -> Value {
        let (config, revision) = self.config();
        let mut defaults = json!(Config::default());
        let mut config = sparse(json!(config), &defaults);
        for shown in [&mut config, &mut defaults] {
            if let Some(shown) = shown.as_object_mut() {
                shown.remove("panel");
            }
        }
        json!({
            "revision": revision,
            "config": config,
            "defaults": defaults,
            "secrets": self.assistant.secrets(),
        })
    }

    async fn save(&self, mut edit: Edit) -> Answer {
        let Some(patch) = edit.patch.as_object_mut() else {
            return Err(refused_at("patch", "Нужен объект"));
        };
        if patch.contains_key("panel") {
            return Err(refused_at(
                "panel",
                "Адрес панели меняется только на колонке",
            ));
        }
        if edit.replace {
            patch.insert("panel".into(), json!(self.config().0.panel));
        }
        if edit.revision.is_none() && (edit.replace || holds_list(&edit.patch)) {
            return Err(refused_at("revision", "Нужна версия изменённых настроек"));
        }
        Ok(json!({"revision": self.apply(edit).await?}))
    }

    async fn apply(&self, edit: Edit) -> Answer<String> {
        let _gate = self.save_gate.lock().await;
        let assistant = self.assistant.clone();
        blocking(move || assistant.apply(edit))
            .await?
            .map_err(|err| match err {
                EditError::Stale => Response::error(409, &err.to_string()),
                EditError::Invalid { path, error } => refused_at(&path, &error),
                EditError::Io(_) => Response::error(500, &err.to_string()),
            })
    }

    fn models_view(&self) -> Value {
        let mut view = self.assistant.engines().view();
        let status = self.assistant.cloud().status();
        let status = status.borrow();
        view["alice"] = json!({"state": status.key(), "text": status.text()});
        view
    }

    async fn add_model(&self, add: Add) -> Answer {
        if add.model.id.trim().is_empty() {
            return Err(refused_field("model", "Не выбрана модель"));
        }
        let started = Instant::now();
        let said = if add.unchecked {
            String::new()
        } else {
            let engines = self.assistant.engines();
            let tried = engines.try_model(&add.ask(), &add.model).await;
            tried.map_err(ask_error)?
        };
        let ms = started.elapsed().as_millis();
        let (config, revision) = self.config();
        let edit = add
            .edit(&config, revision)
            .ok_or_else(|| refused_field("preset", "Неизвестный сервис"))?;
        Ok(json!({"revision": self.apply(edit).await?, "said": said, "ms": ms}))
    }

    fn integrations(&self) -> Value {
        let mut view = self.assistant.skills().view();
        let mut routes = match view["routes"].take() {
            Value::Array(routes) => routes,
            _ => Vec::new(),
        };
        let (id, about) = CHAT;
        routes.push(json!({"id": id, "about": about, "folder": null, "skills": [], "rules": []}));
        view["routes"] = Value::Array(routes);
        view
    }

    fn files(&self, query: &str) -> Answer {
        let id = param(query, "id").unwrap_or_default();
        let files = self.assistant.skills().files(id);
        let mut found = json!(files.ok_or_else(|| Response::error(404, "Нет такой папки"))?);
        found["id"] = json!(id);
        Ok(found)
    }

    async fn write_files(&self, write: Write) -> Answer {
        let skills = self.assistant.skills().clone();
        match blocking(move || skills.write(&write.id, write.files)).await? {
            Ok(()) => Ok(json!({})),
            Err(errors) => Err(Response::json(
                422,
                &json!({"error": "В файлах есть ошибки", "errors": errors}),
            )),
        }
    }

    fn talks(&self, query: &str) -> Value {
        let n = param(query, "n").and_then(|n| n.parse().ok());
        let n = n.unwrap_or(TALKS).clamp(1, TALKS_MAX);
        let (talks, older) = self.assistant.turns(n, param(query, "before"));
        json!({"talks": talks, "older": older})
    }

    async fn check_hearing(&self, check: Hear) -> Answer {
        let heard = self.assistant.check_hearing(&check.route).await;
        let (text, ms) = heard.map_err(|err| Response::error(502, &err.to_string()))?;
        Ok(json!({"text": text, "expected": CHECK_PHRASE, "ms": ms}))
    }

    async fn preview(&self, preview: Preview) -> Answer<Response> {
        let text = preview.text.trim();
        if text.is_empty() || text.chars().count() > PREVIEW_MAX_CHARS {
            let error = format!("От 1 до {PREVIEW_MAX_CHARS} знаков");
            return Err(refused_field("text", &error));
        }
        let spoken = self.assistant.preview(&preview.route, text).await;
        let pcm = spoken.map_err(|err| Response::error(502, &err.to_string()))?;
        let sound = wav::write(&pcm.samples, pcm.rate);
        Ok(Response::new(200, "audio/wav", sound))
    }

    fn wifi_free(&self) -> Answer<()> {
        match self.wifi.state().borrow().mode {
            Mode::Client => Ok(()),
            _ => Err(Response::error(503, "Wi-Fi сейчас занят")),
        }
    }

    async fn wifi_scan(&self) -> Answer {
        self.wifi_free()?;
        match self.wifi.scan().await {
            Ok(seen) => Ok(json!({"seen": seen})),
            Err(err) => Err(Response::error(502, &format!("{err:#}"))),
        }
    }

    /// The page follows the change on `/api/wifi`.
    fn wifi_change(&self, change: Change) -> Answer {
        change.check().map_err(|why| Response::error(422, &why))?;
        self.wifi_free()?;
        self.wifi_ask(Ask::Change(change))
    }

    fn wifi_ask(&self, ask: Ask) -> Answer {
        let asked = self.wifi.ask(ask);
        asked.map_err(|why| Response::error(503, &why))?;
        Ok(json!({}))
    }
}

fn body<T: DeserializeOwned>(req: &Request) -> Answer<T> {
    serde_json::from_slice(&req.body).map_err(|err| Response::error(422, &err.to_string()))
}

/// Runs what waits for the disk off the threads that carry the sound.
async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Answer<T> {
    let done = tokio::task::spawn_blocking(work).await;
    done.map_err(|err| Response::error(500, &err.to_string()))
}

/// Refuses a field of a form.
fn refused_field(field: &str, error: &str) -> Response {
    Response::json(422, &json!({"error": error, "field": field}))
}

/// Refuses a value of the config, as at `voices[0].model`.
fn refused_at(path: &str, error: &str) -> Response {
    Response::json(422, &json!({"error": error, "path": path}))
}

fn ask_error(err: AskError) -> Response {
    match err {
        AskError::Field { field, error } => refused_field(field, &error),
        AskError::Remote(why) => Response::error(502, &why),
    }
}

/// Whether `patch` replaces a list, which only makes sense for the one it was
/// made from.
fn holds_list(patch: &Value) -> bool {
    match patch {
        Value::Array(_) => true,
        Value::Object(patch) => patch.values().any(holds_list),
        _ => false,
    }
}

/// The network the speaker is in, of the whole view of the Wi-Fi.
fn joined(view: &Value) -> Value {
    let status = &view["status"];
    if status["ssid"].is_null() {
        return Value::Null;
    }
    json!({"ssid": status["ssid"], "quality": view["quality"], "ip": status["ip"]})
}

/// `value` already carries its `Max-Age`.
fn with_cookie(value: &str) -> Response {
    let cookie = format!("{COOKIE}={value}; Path=/; HttpOnly; SameSite=Strict; Secure");
    Response::json(200, &json!({})).with_header("Set-Cookie", cookie)
}

/// Not decoded: ids are plain letters and digits.
fn param<'a>(query: &'a str, key: &str) -> Option<&'a str> {
    let mut pairs = query.split('&').filter_map(|pair| pair.split_once('='));
    let (_, value) = pairs.find(|(k, v)| *k == key && !v.is_empty())?;
    Some(value)
}

async fn log_view(query: &str) -> Value {
    let kb = param(query, "kb").and_then(|kb| kb.parse().ok());
    let bytes = kb.unwrap_or(LOG_KB).saturating_mul(1024);
    let read = blocking(move || journal::tail(bytes)).await;
    let (log, more) = read.unwrap_or_default();
    json!({"log": log, "more": more})
}

fn now_s() -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.map_or(0, |d| d.as_secs())
}

#[cfg(test)]
mod tests;
