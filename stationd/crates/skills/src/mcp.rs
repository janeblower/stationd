//! `mcp` connections: a Model Context Protocol client over Streamable HTTP.
//!
//! The server lists its tools and each is offered as `<connection>__<tool>`.
//! Revision 2026-07-28 is tried first: it needs no handshake and every
//! request carries its version. A server that does not know it gets the
//! `initialize` handshake and session of revisions 2025-03-26..2025-11-25.
//! Every request goes through the connection's host checks in [`web`].
//!
//! There is no stdio transport on purpose: it means starting programs on
//! the speaker, and a plugin could then run anything there.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};

use anyhow::{Context, anyhow, bail};
use base64::Engine;
use reqwest::{Method, StatusCode, Url, header};
use serde::Serialize;
use serde_json::{Value, json};

use crate::legacy::web::RESULT_MAX_CHARS;
use stationd_helpers::journal::log;
use stationd_helpers::legacy::web::{self, Api};

pub const MODERN: &str = "2026-07-28";
const LEGACY: &str = "2025-11-25";
const LEGACY_KNOWN: [&str; 3] = [LEGACY, "2025-06-18", "2025-03-26"];
/// A JSON answer, or everything a request's stream sends, larger than this
/// is refused; so is a single event on a listening stream.
const MAX_BODY: usize = 1 << 20;
const MAX_PAGES: usize = 20;
const MAX_TOOLS: usize = 128;
/// Descriptions are the server's words sent to the model on every request.
const DESCRIPTION_CHARS: usize = 600;
const TITLE_CHARS: usize = 100;
const SCHEMA_BYTES: usize = 16 << 10;
/// The longest function name model APIs accept.
const NAME_CHARS: usize = 64;
const REMOTE_NAME_CHARS: usize = 128;
const SESSION: &str = "mcp-session-id";
const ACCEPT_BOTH: &str = "application/json, text/event-stream";
const UNSUPPORTED_VERSION: i64 = -32022;
const HEADER_MISMATCH: i64 = -32020;
const LIST_CHANGED: &str = "notifications/tools/list_changed";

/// How the server speaks, found on first contact and kept until a request
/// fails at the HTTP level.
#[derive(Debug, Clone, PartialEq)]
enum Era {
    Modern {
        listen: bool,
    },
    Legacy {
        version: String,
        session: Option<String>,
        listen: bool,
    },
}

impl Era {
    fn listen(&self) -> bool {
        match self {
            Self::Modern { listen } | Self::Legacy { listen, .. } => *listen,
        }
    }
}

/// A tool as the server lists it, ready to offer.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Tool {
    /// The name the model and skills use: `<connection>__<tool>`.
    pub name: String,
    /// The name on the server.
    pub remote: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub description: String,
    pub parameters: Value,
    /// Arguments mirrored into `Mcp-Param-*` headers: property path, header name.
    #[serde(skip)]
    headers: Vec<(Vec<String>, String)>,
}

impl Tool {
    /// The definition offered to the model; the description is marked as the
    /// server's, since nothing vouches for it.
    pub fn definition(&self, connection: &str) -> Value {
        let description = format!(
            "Инструмент внешнего MCP-сервера «{connection}». Описание от сервера: {}",
            self.description
        );
        json!({"type": "function", "function": {
            "name": self.name, "description": description, "parameters": self.parameters}})
    }
}

pub struct Client {
    id: String,
    pub api: Api,
    era: Mutex<Option<Era>>,
    tools: Mutex<Option<Vec<Tool>>>,
    next_id: AtomicU64,
    /// Set while a stream for `list_changed` is open, or for a client that
    /// must never open one.
    listening: AtomicBool,
    /// The server said in a call's stream that its tools changed.
    changed: AtomicBool,
}

struct Answer {
    status: StatusCode,
    session: Option<String>,
    message: Option<Value>,
    list_changed: bool,
}

impl Client {
    pub fn new(id: &str, api: Api) -> Self {
        Self {
            id: id.to_owned(),
            api,
            era: Mutex::new(None),
            tools: Mutex::new(None),
            next_id: AtomicU64::new(1),
            listening: AtomicBool::new(false),
            changed: AtomicBool::new(false),
        }
    }

    /// A client for one look from the UI: it never keeps a stream open.
    pub fn once(id: &str, api: Api) -> Self {
        let client = Self::new(id, api);
        client.listening.store(true, Ordering::SeqCst);
        client
    }

    /// The tools as last listed; `None` before the first listing.
    pub fn tools(&self) -> Option<Vec<Tool>> {
        self.tools
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// A listed tool by the name the model uses.
    pub fn tool(&self, name: &str) -> Option<Tool> {
        let tools = self.tools.lock().unwrap_or_else(PoisonError::into_inner);
        tools.as_ref()?.iter().find(|t| t.name == name).cloned()
    }

    /// Lists the server's tools, all pages, and keeps the list. Success is
    /// what makes the connection up.
    pub async fn refresh(self: &Arc<Self>) -> anyhow::Result<Vec<Tool>> {
        let mut raw = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..MAX_PAGES {
            let params = match &cursor {
                Some(c) => json!({ "cursor": c }),
                None => json!({}),
            };
            let page = self.request("tools/list", params, None).await?;
            raw.extend(page["tools"].as_array().into_iter().flatten().cloned());
            cursor = page["nextCursor"].as_str().map(str::to_owned);
            if cursor.is_none() {
                break;
            }
        }
        if cursor.is_some() {
            bail!("the tool list is longer than {MAX_PAGES} pages");
        }
        self.changed.store(false, Ordering::SeqCst);
        let tools = convert(&self.id, &raw);
        *self.tools.lock().unwrap_or_else(PoisonError::into_inner) = Some(tools.clone());
        self.listen();
        Ok(tools)
    }

    /// Calls a listed tool; the text it returns goes to the model, and a
    /// result the server marks as an error comes back as an error.
    pub async fn call(self: &Arc<Self>, name: &str, args: &Value) -> anyhow::Result<Value> {
        let tool = self
            .tool(name)
            .with_context(|| format!("{name} is no longer on the server"))?;
        let params = json!({ "name": tool.remote, "arguments": args });
        let result = self.request("tools/call", params, Some(&tool)).await;
        if self.changed.swap(false, Ordering::SeqCst) {
            let me = self.clone();
            tokio::spawn(async move { me.refresh_logged().await });
        }
        let hide = |text: String| web::hide_text(&self.api, text);
        match outcome(&result?) {
            Ok(Value::String(text)) => Ok(Value::String(hide(text)?)),
            Ok(other) => Ok(other),
            Err(err) => Err(anyhow!(hide(format!("{err:#}"))?)),
        }
    }

    async fn request(
        self: &Arc<Self>,
        method: &str,
        params: Value,
        tool: Option<&Tool>,
    ) -> anyhow::Result<Value> {
        for retry in [false, true] {
            let era = self.era().await?;
            let answer = match self.post(&era, method, params.clone(), tool).await {
                Ok(answer) => answer,
                Err(err) => {
                    self.forget();
                    return Err(err);
                }
            };
            if answer.list_changed {
                self.changed.store(true, Ordering::SeqCst);
            }
            let expired = matches!(
                &era,
                Era::Legacy {
                    session: Some(_),
                    ..
                }
            );
            if answer.status == StatusCode::NOT_FOUND && expired && !retry {
                self.forget();
                continue;
            }
            return match answer.message {
                Some(m) if m.get("error").is_some() => Err(rpc_error(&m["error"])),
                Some(m) if answer.status.is_success() => {
                    m.get("result").cloned().context("the answer has no result")
                }
                _ => {
                    self.forget();
                    Err(anyhow!("HTTP {}", answer.status))
                }
            };
        }
        bail!("the server dropped the session twice")
    }

    async fn refresh_logged(self: &Arc<Self>) {
        if let Err(err) = self.refresh().await {
            log(format_args!("mcp {}: tool list: {err:#}", self.id));
        }
    }

    fn forget(&self) {
        *self.era.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }

    fn era_now(&self) -> Option<Era> {
        self.era
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    async fn era(&self) -> anyhow::Result<Era> {
        if let Some(era) = self.era_now() {
            return Ok(era);
        }
        let era = self.connect().await?;
        *self.era.lock().unwrap_or_else(PoisonError::into_inner) = Some(era.clone());
        Ok(era)
    }

    /// Asks in the current revision first; anything but a result or an
    /// error only a current server sends means an older server.
    async fn connect(&self) -> anyhow::Result<Era> {
        let modern = Era::Modern { listen: false };
        let answer = self
            .post(&modern, "server/discover", json!({}), None)
            .await?;
        let message = answer.message.unwrap_or_default();
        if answer.status.is_success()
            && let Some(result) = message.get("result")
        {
            let versions = result["supportedVersions"].as_array();
            if versions.is_some_and(|v| !v.iter().any(|v| v == MODERN)) {
                bail!("the server does not support MCP {MODERN}");
            }
            return Ok(Era::Modern {
                listen: result["capabilities"]["tools"]["listChanged"] == true,
            });
        }
        match message["error"]["code"].as_i64() {
            Some(UNSUPPORTED_VERSION) => bail!(
                "the server supports MCP {} only",
                message["error"]["data"]["supported"]
            ),
            Some(HEADER_MISMATCH) => Err(rpc_error(&message["error"])),
            _ => self.initialize().await,
        }
    }

    async fn initialize(&self) -> anyhow::Result<Era> {
        let era = Era::Legacy {
            version: LEGACY.into(),
            session: None,
            listen: false,
        };
        let params = json!({"protocolVersion": LEGACY, "capabilities": {},
            "clientInfo": client_info()});
        let answer = self.post(&era, "initialize", params, None).await?;
        let result = match &answer.message {
            Some(m) if m.get("error").is_some() => return Err(rpc_error(&m["error"])),
            Some(m) if answer.status.is_success() && m.get("result").is_some() => &m["result"],
            _ => bail!("initialize: HTTP {}", answer.status),
        };
        let version = result["protocolVersion"].as_str().unwrap_or_default();
        if !LEGACY_KNOWN.contains(&version) {
            bail!("the server speaks MCP {version:?}, which stationd does not");
        }
        let era = Era::Legacy {
            version: version.to_owned(),
            session: answer.session,
            listen: result["capabilities"]["tools"]["listChanged"] == true,
        };
        let initialized = json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
        let headers = headers(&era, "notifications/initialized", &json!({}), None);
        let resp = web::open(
            &self.api,
            Method::POST,
            self.url()?,
            &headers,
            Some(initialized),
        )
        .await?;
        if !resp.status().is_success() {
            bail!("notifications/initialized: HTTP {}", resp.status());
        }
        Ok(era)
    }

    fn url(&self) -> anyhow::Result<Url> {
        Ok(Url::parse(&self.api.conn.base_url)?)
    }

    async fn post(
        &self,
        era: &Era,
        method: &str,
        params: Value,
        tool: Option<&Tool>,
    ) -> anyhow::Result<Answer> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let headers = headers(era, method, &params, tool);
        let body = envelope(era, Some(id), method, params);
        let resp = web::open(&self.api, Method::POST, self.url()?, &headers, Some(body)).await?;
        read_answer(resp, id).await
    }

    /// Opens a stream for `list_changed` when the server offers one and none
    /// is open; it ends with the stream and is opened again on the next
    /// listing.
    fn listen(self: &Arc<Self>) {
        let Some(era) = self.era_now().filter(Era::listen) else {
            return;
        };
        if self.listening.swap(true, Ordering::SeqCst) {
            return;
        }
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            let ended = watch(&weak, &era).await;
            if let Some(me) = weak.upgrade() {
                me.listening.store(false, Ordering::SeqCst);
                if let Err(err) = ended {
                    log(format_args!("mcp {}: change stream: {err:#}", me.id));
                }
            }
        });
    }
}

async fn watch(weak: &Weak<Client>, era: &Era) -> anyhow::Result<()> {
    let mut resp = {
        let me = weak.upgrade().context("the connection is gone")?;
        let url = me.url()?;
        match era {
            Era::Modern { .. } => {
                let id = me.next_id.fetch_add(1, Ordering::Relaxed);
                let params = json!({"notifications": {"toolsListChanged": true}});
                let headers = headers(era, "subscriptions/listen", &params, None);
                let body = envelope(era, Some(id), "subscriptions/listen", params);
                web::open(&me.api, Method::POST, url, &headers, Some(body)).await?
            }
            Era::Legacy { .. } => {
                let mut headers = headers(era, "", &json!({}), None);
                headers[0].1 = "text/event-stream".into();
                web::open(&me.api, Method::GET, url, &headers, None).await?
            }
        }
    };
    if !resp.status().is_success() || !is_stream(&resp) {
        return Ok(());
    }
    let mut sse = Sse::default();
    while let Some(chunk) = resp.chunk().await? {
        for data in sse.push(&chunk)? {
            let Ok(message) = serde_json::from_str::<Value>(&data) else {
                continue;
            };
            if message["method"] == LIST_CHANGED {
                let Some(me) = weak.upgrade() else {
                    return Ok(());
                };
                me.refresh_logged().await;
            } else if message.get("id").is_some() {
                return Ok(());
            }
        }
    }
    Ok(())
}

fn client_info() -> Value {
    json!({"name": "stationd", "version": env!("CARGO_PKG_VERSION")})
}

/// The JSON-RPC message; a current server also gets the version and who
/// asks in `_meta`.
fn envelope(era: &Era, id: Option<u64>, method: &str, mut params: Value) -> Value {
    if matches!(era, Era::Modern { .. }) {
        params["_meta"] = json!({
            "io.modelcontextprotocol/protocolVersion": MODERN,
            "io.modelcontextprotocol/clientInfo": client_info(),
            "io.modelcontextprotocol/clientCapabilities": {},
        });
    }
    let mut body = json!({"jsonrpc": "2.0", "method": method, "params": params});
    if let Some(id) = id {
        body["id"] = json!(id);
    }
    body
}

/// Headers for a request: the current revision mirrors the method, the tool
/// name and marked arguments; older ones carry the session.
fn headers(era: &Era, method: &str, params: &Value, tool: Option<&Tool>) -> Vec<(String, String)> {
    let mut out = vec![("accept".to_owned(), ACCEPT_BOTH.to_owned())];
    let mut add = |name: &str, value: String| out.push((name.to_owned(), value));
    match era {
        Era::Modern { .. } => {
            add("mcp-protocol-version", MODERN.into());
            add("mcp-method", method.into());
            if let Some(name) = params["name"].as_str() {
                add("mcp-name", header_value(name));
            }
            for (path, name) in tool.map(|t| t.headers.as_slice()).unwrap_or_default() {
                let arg = path.iter().try_fold(&params["arguments"], |v, k| v.get(k));
                if let Some(value) = arg.and_then(param_header) {
                    add(&format!("mcp-param-{name}"), value);
                }
            }
        }
        Era::Legacy {
            version, session, ..
        } => {
            if method != "initialize" {
                add("mcp-protocol-version", version.clone());
            }
            if let Some(session) = session {
                add(SESSION, session.clone());
            }
        }
    }
    out
}

/// A header value as the spec wants it: plain visible ASCII as is, anything
/// else as `=?base64?…?=`.
fn header_value(text: &str) -> String {
    let plain = text
        .bytes()
        .all(|b| b == b'\t' || (0x20..=0x7e).contains(&b))
        && text.trim() == text
        && !(text.starts_with("=?base64?") && text.ends_with("?="));
    if plain {
        text.to_owned()
    } else {
        let encoded = base64::engine::general_purpose::STANDARD.encode(text);
        format!("=?base64?{encoded}?=")
    }
}

fn param_header(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => Some(header_value(s)),
        Value::Bool(b) => Some(b.to_string()),
        Value::Number(n) if n.is_i64() || n.is_u64() => Some(n.to_string()),
        _ => None,
    }
}

fn is_stream(resp: &reqwest::Response) -> bool {
    resp.headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("text/event-stream"))
}

/// The answer to request `id`, from a JSON body or from the request's own
/// event stream, noting a `list_changed` seen on the way.
async fn read_answer(mut resp: reqwest::Response, id: u64) -> anyhow::Result<Answer> {
    let status = resp.status();
    let session = resp
        .headers()
        .get(SESSION)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let mut answer = Answer {
        status,
        session,
        message: None,
        list_changed: false,
    };
    if !(status.is_success() && is_stream(&resp)) {
        let (bytes, cut) = web::read_limited(resp, MAX_BODY as u64).await?;
        if cut {
            bail!("the answer is larger than {MAX_BODY} bytes");
        }
        answer.message = serde_json::from_slice(&bytes).ok();
        return Ok(answer);
    }
    let mut sse = Sse::default();
    let mut total = 0;
    while let Some(chunk) = resp.chunk().await? {
        total += chunk.len();
        if total > MAX_BODY {
            bail!("the answer is larger than {MAX_BODY} bytes");
        }
        for data in sse.push(&chunk)? {
            let Ok(message) = serde_json::from_str::<Value>(&data) else {
                continue;
            };
            answer.list_changed |= message["method"] == LIST_CHANGED;
            let reply = message.get("result").is_some() || message.get("error").is_some();
            if reply && message["id"] == json!(id) {
                answer.message = Some(message);
                return Ok(answer);
            }
        }
    }
    bail!("the server's stream ended without an answer")
}

fn rpc_error(error: &Value) -> anyhow::Error {
    let message = clean(
        error["message"].as_str().unwrap_or("no message"),
        DESCRIPTION_CHARS,
    );
    anyhow!("MCP error {}: {message}", error["code"])
}

/// What the model gets from a tool result: its text, with other content
/// named but left out, cut to [`RESULT_MAX_CHARS`].
pub fn outcome(result: &Value) -> anyhow::Result<Value> {
    if result["resultType"] == "input_required" {
        bail!("the tool asks for input the speaker cannot give");
    }
    let parts: Vec<String> = result["content"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(content_text)
        .collect();
    let mut text = parts.join("\n");
    if text.trim().is_empty()
        && let Some(structured) = result.get("structuredContent")
    {
        text = structured.to_string();
    }
    let text = cut(&text, RESULT_MAX_CHARS);
    if result["isError"] == true {
        bail!(
            "{}",
            if text.is_empty() {
                "the tool failed"
            } else {
                &text
            }
        );
    }
    Ok(Value::String(text))
}

fn content_text(item: &Value) -> Option<String> {
    let named = |what: &str| {
        let name = item["name"]
            .as_str()
            .or(item["uri"].as_str())
            .unwrap_or("?");
        format!("[{what} {name} left out]")
    };
    match item["type"].as_str()? {
        "text" => item["text"].as_str().map(str::to_owned),
        "resource" => Some(match item["resource"]["text"].as_str() {
            Some(text) => text.to_owned(),
            None => "[binary resource left out]".into(),
        }),
        "resource_link" => Some(named("resource")),
        "image" => Some("[image left out]".into()),
        "audio" => Some("[audio left out]".into()),
        _ => None,
    }
}

/// Listed tools made safe to offer; a tool that cannot be is left out and
/// logged, so one bad definition does not take the others down.
pub fn convert(connection: &str, raw: &[Value]) -> Vec<Tool> {
    let mut names = BTreeSet::new();
    let mut out = Vec::new();
    for item in raw {
        if out.len() == MAX_TOOLS {
            log(format_args!(
                "mcp {connection}: only the first {MAX_TOOLS} tools are used"
            ));
            break;
        }
        match listed(connection, item) {
            Ok(tool) if names.insert(tool.name.clone()) => out.push(tool),
            Ok(tool) => log(format_args!(
                "mcp {connection}: {} left out: {} is taken",
                tool.remote, tool.name
            )),
            Err(err) => log(format_args!("mcp {connection}: a tool left out: {err}")),
        }
    }
    out
}

fn listed(connection: &str, item: &Value) -> Result<Tool, String> {
    let remote = item["name"]
        .as_str()
        .filter(|n| !n.is_empty() && n.chars().count() <= REMOTE_NAME_CHARS)
        .ok_or("no usable name")?;
    let mut schema = item
        .get("inputSchema")
        .filter(|s| s.is_object())
        .cloned()
        .ok_or_else(|| format!("{remote}: no inputSchema"))?;
    if schema.to_string().len() > SCHEMA_BYTES {
        return Err(format!("{remote}: the schema is over {SCHEMA_BYTES} bytes"));
    }
    if schema.get("type").is_some_and(|t| t != "object") {
        return Err(format!("{remote}: the schema is not an object"));
    }
    let headers = header_params(&schema).map_err(|e| format!("{remote}: {e}"))?;
    schema["type"] = json!("object");
    if !schema["properties"].is_object() {
        schema["properties"] = json!({});
    }
    let room = NAME_CHARS.saturating_sub(connection.len() + 2);
    let local: String = remote
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .take(room)
        .collect();
    if local.is_empty() {
        return Err(format!(
            "{remote}: the connection id leaves no room for the name"
        ));
    }
    Ok(Tool {
        name: format!("{connection}__{local}"),
        remote: remote.to_owned(),
        title: item["title"].as_str().map(|t| clean(t, TITLE_CHARS)),
        description: clean(
            item["description"].as_str().unwrap_or_default(),
            DESCRIPTION_CHARS,
        ),
        parameters: schema,
        headers,
    })
}

/// The arguments the schema marks with `x-mcp-header`; any mark the spec
/// does not allow makes the whole tool unusable.
fn header_params(schema: &Value) -> Result<Vec<(Vec<String>, String)>, String> {
    let mut found = Vec::new();
    marked(schema, &mut Vec::new(), &mut found)?;
    if marks(schema) != found.len() {
        return Err("x-mcp-header outside a chain of properties".into());
    }
    let mut seen = BTreeSet::new();
    if let Some((_, name)) = found
        .iter()
        .find(|(_, n)| !seen.insert(n.to_ascii_lowercase()))
    {
        return Err(format!("x-mcp-header {name} is used twice"));
    }
    Ok(found)
}

fn marked(
    schema: &Value,
    path: &mut Vec<String>,
    found: &mut Vec<(Vec<String>, String)>,
) -> Result<(), String> {
    let tchar = |b: u8| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b);
    for (key, prop) in schema["properties"].as_object().into_iter().flatten() {
        path.push(key.clone());
        if let Some(mark) = prop.get("x-mcp-header") {
            let name = mark
                .as_str()
                .filter(|n| !n.is_empty() && n.bytes().all(tchar))
                .ok_or_else(|| format!("bad x-mcp-header on {key}"))?;
            if !matches!(
                prop["type"].as_str(),
                Some("string" | "integer" | "boolean")
            ) {
                return Err(format!("x-mcp-header on {key}, which is not a primitive"));
            }
            found.push((path.clone(), name.to_owned()));
        }
        marked(prop, path, found)?;
        path.pop();
    }
    Ok(())
}

fn marks(value: &Value) -> usize {
    match value {
        Value::Object(map) => {
            usize::from(map.contains_key("x-mcp-header")) + map.values().map(marks).sum::<usize>()
        }
        Value::Array(items) => items.iter().map(marks).sum(),
        _ => 0,
    }
}

/// Server text on one line of printable characters, cut to `max`.
fn clean(text: &str, max: usize) -> String {
    let flat: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    cut(flat.trim(), max)
}

fn cut(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let head: String = text.chars().take(max).collect();
    format!("{head}…")
}

/// Server-sent events, split from a byte stream fed in pieces; only the
/// `data` of each event is kept. Lines end with LF or CRLF; a lone CR is
/// not taken as a line end, which no MCP server is known to send.
#[derive(Debug, Default)]
pub struct Sse {
    line: Vec<u8>,
    data: String,
    has_data: bool,
}

impl Sse {
    /// The data of every event that `chunk` completes.
    pub fn push(&mut self, chunk: &[u8]) -> anyhow::Result<Vec<String>> {
        let mut events = Vec::new();
        for &b in chunk {
            if b != b'\n' {
                self.line.push(b);
                if self.line.len() > MAX_BODY {
                    bail!("an event is larger than {MAX_BODY} bytes");
                }
                continue;
            }
            let raw = std::mem::take(&mut self.line);
            let line = String::from_utf8_lossy(raw.strip_suffix(b"\r").unwrap_or(&raw));
            if line.is_empty() {
                if self.has_data {
                    events.push(std::mem::take(&mut self.data));
                    self.has_data = false;
                }
                continue;
            }
            let (field, value) = match line.split_once(':') {
                Some((field, value)) => (field, value.strip_prefix(' ').unwrap_or(value)),
                None => (line.as_ref(), ""),
            };
            if field == "data" {
                if self.has_data {
                    self.data.push('\n');
                }
                self.data.push_str(value);
                self.has_data = true;
                if self.data.len() > MAX_BODY {
                    bail!("an event is larger than {MAX_BODY} bytes");
                }
            }
        }
        Ok(events)
    }
}

#[cfg(test)]
mod tests;
