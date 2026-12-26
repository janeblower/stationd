//! Web UI for editing the config, on its own port behind a password.
//!
//! Every POST must carry the `X-Stationd` header: a cross-site page cannot set
//! it without a CORS preflight, which is never granted. The session cookie is
//! also `SameSite=Strict`.

mod auth;
pub mod http;
mod speech;
pub mod tls;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use serde_json::json;
use std::net::IpAddr;

use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Notify;
use tokio_rustls::TlsAcceptor;

use crate::brain::Brain;
use crate::config::{BUILTIN, Config, Connection, Implementation, Provider, TtsRoute};
use crate::journal::{self, log};
use crate::skills::{mcp, rhai_tool, scripts, web};
use auth::{Auth, SESSION_TTL_S};
use http::{HttpError, Request, Response, read_request, write_response};

const INDEX: &str = include_str!("../../ui/dist/index.html");
const COOKIE: &str = "stationd_session";
const CSRF_HEADER: &str = "x-stationd";
const FAILED_LOGIN_DELAY: Duration = Duration::from_secs(1);
const IO_TIMEOUT: Duration = Duration::from_secs(15);
const PREVIEW_MAX_CHARS: usize = 300;
/// Listing an MCP server can take three round trips.
/// A browser that refuses the certificate retries every poll; the same error
/// from a peer is logged again only after this long without it.
const REPEAT_QUIET: Duration = Duration::from_secs(60);
const MCP_TIMEOUT: Duration = Duration::from_secs(10);

pub struct Server {
    config_path: PathBuf,
    auth: Auth,
    brain: Arc<Brain>,
    /// Serializes logins so that failed ones are rate limited by their delay.
    login_gate: tokio::sync::Mutex<()>,
    /// Makes the revision check and the write one step.
    save_gate: std::sync::Mutex<()>,
    /// Of the TLS certificate, shown so a person can check it.
    pub fingerprint: Option<String>,
    /// With `platform.own`: the Wi-Fi page.
    pub wifi: Option<Arc<crate::platform::setup::Wifi>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Login {
    password: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Save {
    config: Config,
    /// Of the file the edited copy was loaded from, as `GET /api/config` gave it.
    revision: String,
    /// New API keys by provider; providers left out keep their key file.
    #[serde(default)]
    keys: BTreeMap<String, String>,
    /// New secrets by `http` connection; the others keep theirs.
    #[serde(default)]
    connection_keys: BTreeMap<String, String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ToolTest {
    /// The config being edited, saved or not.
    config: Config,
    tool: String,
    #[serde(default)]
    arguments: serde_json::Value,
    /// A secret typed in but not saved yet.
    #[serde(default)]
    key: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct McpList {
    /// The config being edited, saved or not.
    config: Config,
    connection: String,
    #[serde(default)]
    key: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Import {
    /// The config being edited, saved or not.
    config: Config,
    plugin: serde_json::Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ScriptImport {
    /// The config being edited, saved or not.
    config: Config,
    /// Script ids to add or bring up to date.
    scripts: Vec<String>,
    /// Also list them in the plugin's own skill.
    #[serde(default)]
    skill: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Preview {
    route: TtsRoute,
    text: String,
}

impl Server {
    pub fn new(config_path: PathBuf, password: &str, brain: Arc<Brain>) -> Self {
        Self {
            config_path,
            auth: Auth::new(password),
            brain,
            login_gate: tokio::sync::Mutex::new(()),
            save_gate: std::sync::Mutex::new(()),
            fingerprint: None,
            wifi: None,
        }
    }

    pub async fn handle(&self, req: &Request) -> Response {
        let path = req.path.split('?').next().unwrap_or_default();
        let method = req.method.as_str();
        if method == "GET" && (path == "/" || path == "/index.html") {
            return Response::new(200, "text/html; charset=utf-8", INDEX);
        }
        if !path.starts_with("/api/") {
            return Response::error(404, "not found");
        }
        if method == "POST" && req.header(CSRF_HEADER) != Some("1") {
            return Response::error(403, "missing X-Stationd header");
        }
        match (method, path) {
            ("POST", "/api/login") => return self.login(req).await,
            ("POST", "/api/logout") => return logged_out(req),
            _ => {}
        }
        let session = req.cookie(COOKIE).unwrap_or_default();
        if !self.auth.session_valid(session, now_s()) {
            return Response::error(401, "login required");
        }
        match (method, path) {
            ("GET", "/api/config") => self.config_view(),
            ("POST", "/api/config") => self.save(req),
            ("POST", "/api/preview") => self.preview(req).await,
            ("GET", "/api/status") => self.status().await,
            // The log view polls this; /api/status would query every balance each time.
            ("GET", "/api/log") => log_view(&req.path),
            ("GET", "/api/talks") => talks_view(&req.path),
            ("GET", "/api/load") => Response::json(200, &crate::sysload::view()),
            ("GET", "/api/tools") => {
                Response::json(200, &json!({ "tools": self.brain.tools().await }))
            }
            ("GET", "/api/catalog") => Response::json(
                200,
                &json!({ "plugins": *BUILTIN, "router": crate::router::Router::default(),
                          "router_backends": crate::router::default_backends() }),
            ),
            ("GET", "/api/connections") => Response::json(
                200,
                &json!({ "connections": self.brain.connections(), "mcp": self.brain.mcp_tools(),
                          "unavailable": self.brain.unavailable() }),
            ),
            ("POST", "/api/mcp/tools") => self.mcp_tools(req).await,
            ("POST", "/api/plugins/check") => check_plugin(req),
            ("POST", "/api/tools/test") => self.test_tool(req).await,
            ("POST", "/api/rhai/check") => rhai_check(req),
            ("GET", "/api/ha/scripts") => match self.brain.ha_scripts().await {
                Ok(found) => Response::json(200, &json!({ "scripts": found })),
                Err(err) => Response::error(502, &format!("{err:#}")),
            },
            ("POST", "/api/ha/scripts/import") => self.import_scripts(req).await,
            ("GET", "/api/fillers") => Response::json(200, &self.brain.filler_status()),
            ("GET", "/api/voice") => Response::json(200, &self.brain.voice_status()),
            ("POST", "/api/fillers/regenerate") => match self.brain.regenerate_fillers().await {
                Ok(()) => Response::json(202, &self.brain.filler_status()),
                Err(err) => Response::error(500, &err),
            },
            ("POST", "/api/speech/check") => self.check_speech(req).await,
            ("POST", "/api/speech/health") => self.speech_health(req).await,
            ("POST", "/api/speech/ha") => self.ha_speech_entities(req).await,
            ("GET", "/api/wifi") => match &self.wifi {
                Some(wifi) => Response::json(200, &wifi.view().await),
                None => no_wifi(),
            },
            ("POST", "/api/wifi/scan") => self.wifi_scan().await,
            ("POST", "/api/wifi/change") => self.wifi_change(req),
            ("POST", "/api/wifi/setup") => match &self.wifi {
                Some(wifi) => match wifi.ask(crate::platform::setup::Ask::Toggle) {
                    Ok(()) => Response::json(202, &json!({})),
                    Err(err) => Response::error(503, &err),
                },
                None => no_wifi(),
            },
            _ => Response::error(404, "not found"),
        }
    }

    async fn wifi_scan(&self) -> Response {
        let Some(wifi) = &self.wifi else {
            return no_wifi();
        };
        if wifi.mode() != crate::platform::setup::Mode::Client {
            return Response::error(409, "Wi-Fi is busy switching");
        }
        match wifi.wpa.scan().await {
            Ok(seen) => Response::json(200, &json!({ "seen": seen })),
            Err(err) => Response::error(502, &format!("{err:#}")),
        }
    }

    /// Hands a change to the Wi-Fi task; the page follows it on `/api/wifi`.
    fn wifi_change(&self, req: &Request) -> Response {
        let Some(wifi) = &self.wifi else {
            return no_wifi();
        };
        let change: crate::platform::wpa::Change = match serde_json::from_slice(&req.body) {
            Ok(change) => change,
            Err(err) => return Response::error(400, &err.to_string()),
        };
        if let Err(err) = change.check() {
            return Response::error(400, &err);
        }
        let password = matches!(&change,
            crate::platform::wpa::Change::Save { password: Some(p), .. } if !p.is_empty());
        if password && !req.private() {
            return Response::error(403, "a Wi-Fi password is sent over HTTPS only");
        }
        if wifi.mode() != crate::platform::setup::Mode::Client {
            return Response::error(409, "Wi-Fi is busy switching");
        }
        match wifi.ask(crate::platform::setup::Ask::Change(change)) {
            Ok(()) => Response::json(202, &json!({})),
            Err(err) => Response::error(503, &err),
        }
    }

    async fn login(&self, req: &Request) -> Response {
        let login: Login = match serde_json::from_slice(&req.body) {
            Ok(login) => login,
            Err(err) => return Response::error(400, &err.to_string()),
        };
        let _gate = self.login_gate.lock().await;
        if !self.auth.password_matches(&login.password) {
            tokio::time::sleep(FAILED_LOGIN_DELAY).await;
            return Response::error(401, "wrong password");
        }
        let token = self.auth.issue(now_s());
        Response::json(200, &json!({})).with_header(
            "Set-Cookie",
            cookie(req, &format!("{token}; Max-Age={SESSION_TTL_S}")),
        )
    }

    fn config_view(&self) -> Response {
        // Read before loading: if the file changes in between, the older
        // revision only makes the next save ask to reload.
        let revision = self.revision();
        match Config::load(&self.config_path) {
            Ok(mut config) => {
                if let Some(yandex) = &mut config.yandex {
                    yandex.api_key.clear();
                }
                let keys: BTreeMap<&str, bool> = config
                    .providers
                    .iter()
                    .filter_map(|(name, p)| {
                        Some((name.as_str(), key_present(&p.openai()?.key_file)))
                    })
                    .collect();
                let connection_keys: BTreeMap<&str, bool> = http_connections(&config)
                    .filter(|(_, h)| h.auth.is_some())
                    .map(|(id, _)| (id, key_present_at(&config.connection_key_file(id))))
                    .collect();
                Response::json(
                    200,
                    &json!({ "config": config, "keys": keys, "connection_keys": connection_keys,
                              "revision": revision }),
                )
            }
            Err(err) => Response::error(500, &err.to_string()),
        }
    }

    fn save(&self, req: &Request) -> Response {
        let save: Save = match serde_json::from_slice(&req.body) {
            Ok(save) => save,
            Err(err) => return Response::error(400, &err.to_string()),
        };
        if !req.private() {
            let old = Config::load(&self.config_path).ok();
            if let Some(name) = changed_rhai_tool(old.as_ref(), &save.config) {
                return rhai_refused(name);
            }
        }
        let _gate = self
            .save_gate
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if save.revision != self.revision() {
            return Response::error(
                409,
                "the config was changed after this copy was loaded; reload it",
            );
        }
        match self.store(save) {
            Ok(()) => {
                log(format_args!("ui: config saved, restarting"));
                let mut resp = Response::json(200, &json!({ "restarting": true }));
                resp.restart = true;
                resp
            }
            Err(err) => err,
        }
    }

    /// Writes the keys and then the config, keeping the previous config as
    /// `.bak`, and refuses anything the restarted daemon could not start with.
    fn store(&self, save: Save) -> Result<(), Response> {
        let Save {
            mut config,
            keys,
            connection_keys,
            ..
        } = save;
        config.dir = self.config_dir();
        // The view leaves the key out, so an empty one means it was not changed.
        if let Some(yandex) = config.yandex.as_mut().filter(|y| y.api_key.is_empty()) {
            yandex.api_key = Config::load(&self.config_path)
                .ok()
                .and_then(|old| old.yandex)
                .unwrap_or_default()
                .api_key;
        }
        config
            .validate()
            .map_err(|e| Response::error(400, &e.to_string()))?;
        let keys: BTreeMap<String, String> = keys
            .into_iter()
            .map(|(name, key)| (name, key.trim().to_owned()))
            .filter(|(_, key)| !key.is_empty())
            .collect();
        for (name, key) in &keys {
            if config
                .providers
                .get(name)
                .and_then(Provider::openai)
                .is_none()
            {
                return Err(Response::error(
                    400,
                    &format!("provider {name} takes no key"),
                ));
            }
            if key.chars().any(|c| c.is_whitespace() || c.is_control()) {
                return Err(Response::error(
                    400,
                    &format!("{name}: key must be one word"),
                ));
            }
        }
        if let Some((name, _)) = config
            .providers
            .iter()
            .filter_map(|(name, p)| Some((name, p.openai()?)))
            .find(|(name, p)| !keys.contains_key(*name) && !key_present(&p.key_file))
        {
            return Err(Response::error(400, &format!("{name}: API key is not set")));
        }
        let connection_keys: BTreeMap<String, String> = connection_keys
            .into_iter()
            .map(|(id, key)| (id, key.trim().to_owned()))
            .filter(|(_, key)| !key.is_empty())
            .collect();
        for (id, key) in &connection_keys {
            let takes_secret = http_connections(&config).any(|(c, h)| c == id && h.auth.is_some());
            if !takes_secret {
                return Err(Response::error(
                    400,
                    &format!("connection {id} takes no secret"),
                ));
            }
            if key.chars().any(char::is_control) {
                return Err(Response::error(
                    400,
                    &format!("{id}: the secret must be one line"),
                ));
            }
        }
        let failed =
            |what: &str, err: std::io::Error| Response::error(500, &format!("{what}: {err}"));
        for (id, key) in &connection_keys {
            let path = config.connection_key_file(id);
            write_atomic(&path, format!("{key}\n").as_bytes(), true)
                .map_err(|e| failed(&format!("connection {id} secret"), e))?;
        }
        for (name, key) in &keys {
            let Some(p) = config.providers.get(name).and_then(Provider::openai) else {
                continue;
            };
            let path = &p.key_file;
            write_atomic(Path::new(path), format!("{key}\n").as_bytes(), true)
                .map_err(|e| failed(path, e))?;
        }
        let mut text =
            serde_json::to_vec_pretty(&config).map_err(|e| failed("encode", e.into()))?;
        text.push(b'\n');
        let mut bak = self.config_path.clone().into_os_string();
        bak.push(".bak");
        let bak = PathBuf::from(bak);
        match std::fs::read(&self.config_path) {
            Ok(old) => write_atomic(&bak, &old, false)
                .map_err(|e| failed(&bak.display().to_string(), e))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(failed(&self.config_path.display().to_string(), e)),
        }
        write_atomic(&self.config_path, &text, false)
            .map_err(|e| failed(&self.config_path.display().to_string(), e))
    }

    fn revision(&self) -> String {
        revision(&std::fs::read(&self.config_path).unwrap_or_default())
    }

    fn config_dir(&self) -> PathBuf {
        self.config_path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default()
    }

    /// Runs an `http` tool of the edited config once, so a person can see
    /// the request, with its secret hidden, and what the model would get.
    async fn test_tool(&self, req: &Request) -> Response {
        let test: ToolTest = match serde_json::from_slice(&req.body) {
            Ok(test) => test,
            Err(err) => return Response::error(400, &err.to_string()),
        };
        let mut config = test.config;
        config.dir = self.config_dir();
        if let Err(err) = config.validate() {
            return Response::error(400, &err.to_string());
        }
        if let Some((id, _)) = crate::config::split_mcp(&test.tool) {
            let client = match self.mcp_client(&config, id, test.key) {
                Ok(client) => client,
                Err(resp) => return resp,
            };
            return mcp_test(&client, &test.tool, &test.arguments).await;
        }
        if let Some((package, t)) = config
            .plugins
            .iter()
            .find_map(|(id, p)| Some((id, p.tools.get(&test.tool)?)))
            && let Implementation::Rhai(spec) = &t.implementation
        {
            if !req.private() {
                return rhai_refused(&test.tool);
            }
            return self
                .test_rhai(&config, package, t, spec, test.arguments)
                .await;
        }
        let found = config
            .plugins
            .values()
            .find_map(|p| match p.tools.get(&test.tool) {
                Some(t) => match &t.implementation {
                    Implementation::Http(spec) => Some((t, spec)),
                    _ => None,
                },
                None => None,
            });
        let Some((tool, spec)) = found else {
            return Response::error(400, "only http tools can be tried here");
        };
        let Some((id, conn)) = tool
            .uses
            .first()
            .and_then(|c| http_connections(&config).find(|(id, _)| id == c))
        else {
            return Response::error(400, "the tool has no http connection");
        };
        let mut api = web::Api::new(conn.clone(), config.connection_key_file(id));
        api.key = test.key.filter(|k| !k.trim().is_empty());
        let limit = Duration::from_millis(spec.timeout_ms.unwrap_or(config.tool_timeout_ms));
        let exchange =
            match tokio::time::timeout(limit, web::call(&api, spec, &test.arguments)).await {
                Ok(exchange) => exchange,
                Err(_) => {
                    return Response::json(200, &json!({ "error": "timed out" }));
                }
            };
        let mut out = json!({ "request": exchange.request, "status": exchange.status });
        match exchange.result {
            Ok(result) => out["result"] = result,
            Err(err) => out["error"] = json!(format!("{err:#}")),
        }
        Response::json(200, &out)
    }

    /// Runs a `rhai` tool of the edited config once, with its logs and time;
    /// volume and timers are only logged.
    async fn test_rhai(
        &self,
        config: &Config,
        package: &str,
        tool: &crate::config::Tool,
        spec: &crate::config::RhaiTool,
        args: serde_json::Value,
    ) -> Response {
        let apis: BTreeMap<String, web::Api> = http_connections(config)
            .map(|(id, h)| {
                (
                    id.to_owned(),
                    web::Api::new(h.clone(), config.connection_key_file(id)),
                )
            })
            .collect();
        let host = self.brain.rhai_test_host(package, &tool.uses, &apis);
        let limit = Duration::from_millis(spec.timeout_ms.unwrap_or(config.tool_timeout_ms));
        let out = rhai_tool::run(host, spec.script.clone(), args, limit).await;
        let mut body = json!({ "logs": out.logs, "elapsed_ms": out.elapsed.as_millis() });
        match out.result {
            Ok(result) => body["result"] = result,
            Err(err) => body["error"] = json!(format!("{err:#}")),
        }
        Response::json(200, &body)
    }

    /// Lists an MCP server's tools now, with the edited connection.
    async fn mcp_tools(&self, req: &Request) -> Response {
        let list: McpList = match serde_json::from_slice(&req.body) {
            Ok(list) => list,
            Err(err) => return Response::error(400, &err.to_string()),
        };
        let mut config = list.config;
        config.dir = self.config_dir();
        if let Err(err) = config.validate() {
            return Response::error(400, &err.to_string());
        }
        let client = match self.mcp_client(&config, &list.connection, list.key) {
            Ok(client) => client,
            Err(resp) => return resp,
        };
        match tokio::time::timeout(MCP_TIMEOUT, client.refresh()).await {
            Ok(Ok(tools)) => Response::json(200, &json!({ "tools": tools })),
            Ok(Err(err)) => Response::error(502, &format!("{err:#}")),
            Err(_) => Response::error(502, "timed out"),
        }
    }

    /// The running daemon's client while the connection is as saved, so a
    /// refresh also renews what it offers; otherwise a one-off client.
    fn mcp_client(
        &self,
        config: &Config,
        id: &str,
        key: Option<String>,
    ) -> Result<Arc<mcp::Client>, Response> {
        let conn = config
            .plugins
            .values()
            .find_map(|p| match p.connections.get(id) {
                Some(Connection::Mcp(h)) => Some(h),
                _ => None,
            })
            .ok_or_else(|| Response::error(400, &format!("{id} is not an mcp connection")))?;
        let key = key.filter(|k| !k.trim().is_empty());
        if let Some(running) = self.brain.mcp(id)
            && running.api.conn == *conn
            && key.is_none()
        {
            return Ok(running);
        }
        let mut api = web::Api::new(conn.clone(), config.connection_key_file(id));
        api.key = key;
        Ok(Arc::new(mcp::Client::once(id, api)))
    }

    /// Merges the picked Home Assistant scripts into the edited config's
    /// script plugin and returns that plugin; nothing is written.
    async fn import_scripts(&self, req: &Request) -> Response {
        let import: ScriptImport = match serde_json::from_slice(&req.body) {
            Ok(import) => import,
            Err(err) => return Response::error(400, &err.to_string()),
        };
        let found = match self.brain.ha_scripts().await {
            Ok(found) => found,
            Err(err) => return Response::error(502, &format!("{err:#}")),
        };
        if let Some(id) = import
            .scripts
            .iter()
            .find(|id| !found.iter().any(|f| &f.id == *id))
        {
            return Response::error(400, &format!("Home Assistant has no script {id}"));
        }
        let mut config = import.config;
        config.dir = self.config_dir();
        let taken: BTreeSet<String> = BUILTIN
            .iter()
            .flat_map(|b| b.plugin.tools.keys().cloned())
            .chain(
                config
                    .plugins
                    .iter()
                    .filter(|(id, _)| *id != scripts::PLUGIN)
                    .flat_map(|(_, p)| p.tools.keys().cloned()),
            )
            .collect();
        let plugin = scripts::merge(
            config.plugins.get(scripts::PLUGIN),
            &found,
            &import.scripts,
            import.skill,
            &taken,
        );
        config.plugins.insert(scripts::PLUGIN.into(), plugin);
        if let Err(err) = config.validate() {
            return Response::error(400, &err.to_string());
        }
        Response::json(
            200,
            &json!({ "id": scripts::PLUGIN, "plugin": config.plugins.get(scripts::PLUGIN) }),
        )
    }

    async fn preview(&self, req: &Request) -> Response {
        let preview: Preview = match serde_json::from_slice(&req.body) {
            Ok(preview) => preview,
            Err(err) => return Response::error(400, &err.to_string()),
        };
        let text = preview.text.trim();
        if text.is_empty() || text.chars().count() > PREVIEW_MAX_CHARS {
            return Response::error(400, &format!("text must be 1..{PREVIEW_MAX_CHARS} chars"));
        }
        match self.brain.preview(&preview.route, text).await {
            Ok(speech) => Response::new(
                200,
                "audio/wav",
                crate::speech::convert::wav(&speech.pcm, speech.rate),
            ),
            Err(err) => Response::error(502, &err.to_string()),
        }
    }

    async fn status(&self) -> Response {
        let balances: Vec<_> = self
            .brain
            .refresh_balances()
            .await
            .into_iter()
            .map(|(provider, result)| {
                let mut entry = match result {
                    Ok(left) => json!({ "provider": provider, "balance": left }),
                    Err(err) => json!({ "provider": provider, "error": err.to_string() }),
                };
                if let Some(limits) = self.brain.limits().remove(&provider) {
                    entry["limits"] = limits;
                }
                entry
            })
            .collect();
        let cooldowns: Vec<_> = self
            .brain
            .cooldowns()
            .snapshot(tokio::time::Instant::now())
            .into_iter()
            .map(|(route, left)| json!({ "route": route, "remaining_ms": left.as_millis() }))
            .collect();
        Response::json(
            200,
            &json!({
                "version": env!("CARGO_PKG_VERSION"),
                "balances": balances,
                "cooldowns": cooldowns,
                "tls": self.fingerprint.as_ref().map(|f| json!({ "fingerprint": f })),
                "log": journal::recent(),
            }),
        )
    }
}

fn no_wifi() -> Response {
    Response::error(404, "Wi-Fi is managed by stationd only with platform.own")
}

/// Serves the UI until the listener fails; `restart` is notified after a
/// saved config has been reported to the browser. With `tls`, a plain HTTP
/// request on the same port is redirected to HTTPS.
pub async fn serve(
    listener: TcpListener,
    server: Arc<Server>,
    restart: Arc<Notify>,
    tls: Option<TlsAcceptor>,
) {
    let repeats = Arc::new(Repeats::default());
    loop {
        let (stream, peer) = match listener.accept().await {
            Ok(accepted) => accepted,
            Err(err) => {
                log(format_args!("ui: accept: {err}"));
                tokio::time::sleep(Duration::from_secs(1)).await;
                continue;
            }
        };
        let server = server.clone();
        let restart = restart.clone();
        let tls = tls.clone();
        let repeats = repeats.clone();
        tokio::spawn(async move {
            match accept(stream, peer.ip(), &server, tls).await {
                Ok(true) => restart.notify_one(),
                Ok(false) | Err(HttpError::Closed) => {}
                Err(err) => {
                    let err = err.to_string();
                    if repeats.fresh(peer.ip(), &err, Instant::now()) {
                        log(format_args!("ui: {peer}: {err}"));
                    }
                }
            }
        });
    }
}

/// Connection errors seen lately, by peer and message.
#[derive(Default)]
struct Repeats(Mutex<HashMap<(IpAddr, String), Instant>>);

impl Repeats {
    /// Whether `err` from `peer` is worth logging: not seen in the last
    /// [`REPEAT_QUIET`].
    fn fresh(&self, peer: IpAddr, err: &str, now: Instant) -> bool {
        let mut seen = self.0.lock().unwrap_or_else(|e| e.into_inner());
        seen.retain(|_, at| now.duration_since(*at) < REPEAT_QUIET);
        seen.insert((peer, err.to_owned()), now).is_none()
    }
}

/// A TLS handshake starts with this record type; plain HTTP never does.
const TLS_HANDSHAKE: u8 = 0x16;

async fn accept(
    stream: TcpStream,
    peer: IpAddr,
    server: &Server,
    tls: Option<TlsAcceptor>,
) -> Result<bool, HttpError> {
    let Some(tls) = tls else {
        return connection(stream, peer, false, server).await;
    };
    let mut first = [0u8; 1];
    match tokio::time::timeout(IO_TIMEOUT, stream.peek(&mut first)).await {
        Ok(Ok(1)) => {}
        Ok(Ok(_)) => return Err(HttpError::Closed),
        Ok(Err(err)) => return Err(err.into()),
        Err(_) => return Err(HttpError::Io(std::io::ErrorKind::TimedOut.into())),
    }
    if first[0] != TLS_HANDSHAKE {
        return redirect(stream).await.map(|()| false);
    }
    let stream = tokio::time::timeout(IO_TIMEOUT, tls.accept(stream))
        .await
        .map_err(|_| HttpError::Io(std::io::ErrorKind::TimedOut.into()))??;
    connection(stream, peer, true, server).await
}

/// Sends a plain HTTP request on the TLS port to the same place over HTTPS.
async fn redirect(mut stream: TcpStream) -> Result<(), HttpError> {
    let req = tokio::time::timeout(IO_TIMEOUT, read_request(&mut stream))
        .await
        .map_err(|_| HttpError::Io(std::io::ErrorKind::TimedOut.into()))??;
    let host = req
        .header("host")
        .filter(|h| h.chars().all(|c| c.is_ascii_graphic()));
    let resp = match host {
        Some(host) => Response::new(301, "text/plain; charset=utf-8", "use https")
            .with_header("Location", format!("https://{host}{}", req.path)),
        None => Response::error(400, "use https"),
    };
    tokio::time::timeout(IO_TIMEOUT, write_response(&mut stream, &resp))
        .await
        .map_err(|_| HttpError::Io(std::io::ErrorKind::TimedOut.into()))??;
    Ok(())
}

async fn connection(
    mut stream: impl AsyncRead + AsyncWrite + Unpin,
    peer: IpAddr,
    tls: bool,
    server: &Server,
) -> Result<bool, HttpError> {
    let timed_out = || HttpError::Io(std::io::ErrorKind::TimedOut.into());
    let req = match tokio::time::timeout(IO_TIMEOUT, read_request(&mut stream)).await {
        Ok(req) => req,
        Err(_) => Err(timed_out()),
    };
    let resp = match req {
        Ok(mut req) => {
            req.tls = tls;
            req.peer = Some(peer);
            server.handle(&req).await
        }
        Err(HttpError::TooLarge) => Response::error(413, "request too large"),
        Err(HttpError::Malformed(msg)) => Response::error(400, &msg),
        Err(err) => return Err(err),
    };
    tokio::time::timeout(IO_TIMEOUT, async {
        write_response(&mut stream, &resp).await?;
        stream.shutdown().await
    })
    .await
    .map_err(|_| timed_out())??;
    Ok(resp.restart)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RhaiCheck {
    script: String,
}

/// Compiles a script being edited, so the editor can mark the bad line.
fn rhai_check(req: &Request) -> Response {
    let check: RhaiCheck = match serde_json::from_slice(&req.body) {
        Ok(check) => check,
        Err(err) => return Response::error(400, &err.to_string()),
    };
    match rhai_tool::compile_error(&check.script) {
        Some((error, line)) => Response::json(200, &json!({ "error": error, "line": line })),
        None => Response::json(200, &json!({})),
    }
}

/// Validates an imported plugin against the config being edited and returns
/// it as it will be stored; nothing is written.
fn check_plugin(req: &Request) -> Response {
    let import: Import = match serde_json::from_slice(&req.body) {
        Ok(import) => import,
        Err(err) => return Response::error(400, &err.to_string()),
    };
    let replaces = |id: &str| import.config.plugins.contains_key(id);
    match import.config.with_plugin(import.plugin.clone()) {
        Ok((id, config)) => Response::json(
            200,
            &json!({ "id": id, "replaces": replaces(&id), "plugin": config.plugins.get(&id) }),
        ),
        Err(err) => Response::error(400, &err.to_string()),
    }
}

fn logged_out(req: &Request) -> Response {
    Response::json(200, &json!({})).with_header("Set-Cookie", cookie(req, "; Max-Age=0"))
}

/// `value` already carries its `Max-Age`; over TLS the browser is told
/// never to send the cookie in the clear.
fn cookie(req: &Request, value: &str) -> String {
    let secure = if req.tls { "; Secure" } else { "" };
    format!("{COOKIE}={value}; Path=/; HttpOnly; SameSite=Strict{secure}")
}

/// The first `rhai` tool that `new` adds or changes, compared with `old`.
fn changed_rhai_tool<'a>(old: Option<&Config>, new: &'a Config) -> Option<&'a str> {
    let tools = |c: &'a Config| {
        c.plugins
            .values()
            .flat_map(|p| &p.tools)
            .filter(|(_, t)| matches!(t.implementation, Implementation::Rhai(_)))
    };
    let before: BTreeMap<&str, &crate::config::Tool> = old
        .map(|c| {
            c.plugins
                .values()
                .flat_map(|p| &p.tools)
                .map(|(n, t)| (n.as_str(), t))
                .collect()
        })
        .unwrap_or_default();
    tools(new)
        .find(|(name, t)| before.get(name.as_str()) != Some(t))
        .map(|(name, _)| name.as_str())
}

fn rhai_refused(name: &str) -> Response {
    Response::error(
        403,
        &format!(
            "rhai tool {name}: scripts can be added, changed or tried only over HTTPS \
             (ui.tls) or from the speaker itself, such as through ssh -L"
        ),
    )
}

fn key_present(path: &str) -> bool {
    key_present_at(Path::new(path))
}

fn key_present_at(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.len() > 0)
}

/// Runs an MCP tool once from the UI: the list first, so a tool from an
/// unsaved connection is known, then the call.
async fn mcp_test(client: &Arc<mcp::Client>, tool: &str, args: &serde_json::Value) -> Response {
    let run = async {
        if client.tool(tool).is_none() {
            client.refresh().await?;
        }
        let remote = client.tool(tool).map(|t| t.remote);
        let request = json!({ "method": "tools/call", "name": remote, "arguments": args });
        anyhow::Ok((request, client.call(tool, args).await))
    };
    let out = match tokio::time::timeout(MCP_TIMEOUT, run).await {
        Ok(Ok((request, Ok(result)))) => json!({ "request": request, "result": result }),
        Ok(Ok((request, Err(err)))) => json!({ "request": request, "error": format!("{err:#}") }),
        Ok(Err(err)) => json!({ "error": format!("{err:#}") }),
        Err(_) => json!({ "error": "timed out" }),
    };
    Response::json(200, &out)
}

/// Connections that take a secret from a key file: `http` and `mcp`.
fn http_connections(
    config: &Config,
) -> impl Iterator<Item = (&str, &crate::config::HttpConnection)> {
    config.plugins.values().flat_map(|p| {
        p.connections.iter().filter_map(|(id, c)| match c {
            Connection::Http(h) | Connection::Mcp(h) => Some((id.as_str(), h)),
            _ => None,
        })
    })
}

/// Replaces `path` so that a crash leaves either the old or the new file.
pub(crate) fn write_atomic(path: &Path, data: &[u8], private: bool) -> std::io::Result<()> {
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)?;
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    // A leftover temp file could carry wider permissions; mode applies only on creation.
    let _ = std::fs::remove_file(&tmp);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    if private {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    #[cfg(not(unix))]
    let _ = private;
    let mut file = options.open(&tmp)?;
    file.write_all(data)?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&tmp, path)
}

/// Names a version of the config file; a missing file is the empty one.
fn revision(text: &[u8]) -> String {
    ring::digest::digest(&ring::digest::SHA256, text).as_ref()[..12]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The log's tail for the history: `?kb=N` asks for more of it, up to
/// what is on disk.
fn log_view(path: &str) -> Response {
    const DEFAULT_KB: u64 = 256;
    let kb = path
        .split_once("?kb=")
        .and_then(|(_, kb)| kb.parse::<u64>().ok())
        .unwrap_or(DEFAULT_KB);
    let (log, more) = journal::tail(kb.saturating_mul(1024));
    Response::json(200, &json!({ "log": log, "more": more }))
}

/// A page of the history: `?n=15&before=<request id>` gives the lines of
/// up to `n` requests older than that one, and `older`, the id to ask
/// with for the page after it.
fn talks_view(path: &str) -> Response {
    const DEFAULT_TALKS: usize = 15;
    const MAX_TALKS: usize = 200;
    let query = path.split_once('?').map_or("", |(_, q)| q);
    let param = |key: &str| {
        query
            .split('&')
            .find_map(|kv| kv.strip_prefix(key)?.strip_prefix('='))
    };
    let n = param("n")
        .and_then(|n| n.parse::<usize>().ok())
        .unwrap_or(DEFAULT_TALKS)
        .clamp(1, MAX_TALKS);
    let before = param("before").filter(|b| !b.is_empty());
    let (log, older) = journal::talks(n, before);
    Response::json(200, &json!({ "log": log, "older": older }))
}

fn now_s() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests;
