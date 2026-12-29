//! A Model Context Protocol client over Streamable HTTP.
//!
//! The server lists its tools and each is offered as `<connection>__<tool>`.
//! Revision 2026-07-28 is tried first: it needs no handshake and every
//! request carries its version. A server that does not know it gets the
//! `initialize` handshake and session of revisions 2025-03-26..2025-11-25.
//!
//! There is no stdio transport on purpose: it means starting programs on
//! the speaker, and a folder could then run anything there.

use std::collections::BTreeSet;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, anyhow, bail};
use base64::Engine;
use reqwest::{StatusCode, header};
use serde_json::{Value, json};
use stationd_helpers::journal::log;
use stationd_helpers::text::cut;
use stationd_helpers::web::Guarded;
use stationd_helpers::{http, lock};

const MODERN: &str = "2026-07-28";
const LEGACY: &str = "2025-11-25";
const LEGACY_KNOWN: [&str; 3] = [LEGACY, "2025-06-18", "2025-03-26"];
/// Of an answer, or of everything the stream of a request sends.
const MAX_BODY: usize = 1 << 20;
const MAX_PAGES: usize = 20;
const MAX_TOOLS: usize = 128;
/// Descriptions are the server's words sent to the model on every request.
const DESCRIPTION_CHARS: usize = 600;
const SCHEMA_BYTES: usize = 16 << 10;
/// The longest function name model APIs accept.
const NAME_CHARS: usize = 64;
const REMOTE_NAME_CHARS: usize = 128;
const SESSION: &str = "mcp-session-id";
const ACCEPT_BOTH: &str = "application/json, text/event-stream";
const UNSUPPORTED_VERSION: i64 = -32022;
const HEADER_MISMATCH: i64 = -32020;

/// How the server speaks, found on first contact and kept until a request
/// fails at the HTTP level.
#[derive(Debug, Clone, PartialEq)]
enum Era {
    Modern,
    Legacy {
        version: String,
        session: Option<String>,
    },
}

/// A tool as the server lists it, ready to offer.
#[derive(Debug, Clone, PartialEq)]
pub struct Tool {
    /// The name the model and skills use: `<connection>__<tool>`.
    pub name: String,
    /// The name on the server.
    remote: String,
    pub description: String,
    parameters: Value,
    /// Arguments mirrored into `Mcp-Param-*` headers: property path, header name.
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
    api: Guarded,
    /// Sent with every request.
    extra: Vec<(String, String)>,
    era: Mutex<Option<Era>>,
    tools: Mutex<Vec<Tool>>,
    next_id: AtomicU64,
}

struct Answer {
    status: StatusCode,
    session: Option<String>,
    message: Option<Value>,
}

impl Client {
    pub fn new(id: &str, api: Guarded, extra: Vec<(String, String)>) -> Self {
        Self {
            id: id.to_owned(),
            api,
            extra,
            era: Mutex::default(),
            tools: Mutex::default(),
            next_id: AtomicU64::new(1),
        }
    }

    /// The tools as last listed.
    pub fn tools(&self) -> Vec<Tool> {
        lock(&self.tools).clone()
    }

    pub fn lists(&self, name: &str) -> bool {
        lock(&self.tools).iter().any(|t| t.name == name)
    }

    /// Lists the server's tools, all pages, and keeps the list. Success is
    /// what makes the connection up.
    pub async fn refresh(&self) -> anyhow::Result<()> {
        let mut raw = Vec::new();
        let mut params = json!({});
        for _ in 0..MAX_PAGES {
            let mut page = self.request("tools/list", params, None).await?;
            if let Value::Array(tools) = page["tools"].take() {
                raw.extend(tools);
            }
            let Some(cursor) = page["nextCursor"].as_str() else {
                *lock(&self.tools) = convert(&self.id, &raw);
                return Ok(());
            };
            params = json!({ "cursor": cursor });
        }
        bail!("список инструментов длиннее {MAX_PAGES} страниц")
    }

    /// Calls a listed tool; the text it returns goes to the model, and a
    /// result the server marks as an error comes back as an error.
    pub async fn call(&self, name: &str, args: &Value) -> anyhow::Result<String> {
        let tool = lock(&self.tools).iter().find(|t| t.name == name).cloned();
        let tool = tool.with_context(|| format!("{name} is no longer on the server"))?;
        let params = json!({ "name": tool.remote, "arguments": args });
        let result = self.request("tools/call", params, Some(&tool)).await?;
        match outcome(&result) {
            Ok(text) => Ok(self.api.hide(&text)),
            Err(err) => Err(anyhow!(self.api.hide(&format!("{err:#}")))),
        }
    }

    async fn request(
        &self,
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
            let had_session = matches!(&era, Era::Legacy { session, .. } if session.is_some());
            if answer.status == StatusCode::NOT_FOUND && had_session && !retry {
                self.forget();
                continue;
            }
            return match answer.message {
                Some(m) if m.get("error").is_some() => {
                    let error = rpc_error(&m["error"]).to_string();
                    Err(anyhow!(self.api.hide(&error)))
                }
                Some(m) if answer.status.is_success() => m
                    .get("result")
                    .cloned()
                    .context("в ответе сервера нет result"),
                _ => {
                    self.forget();
                    Err(anyhow!("HTTP {}", answer.status))
                }
            };
        }
        bail!("сервер дважды оборвал сеанс")
    }

    fn forget(&self) {
        *lock(&self.era) = None;
    }

    async fn era(&self) -> anyhow::Result<Era> {
        let known = lock(&self.era).clone();
        if let Some(era) = known {
            return Ok(era);
        }
        let era = self.connect().await?;
        *lock(&self.era) = Some(era.clone());
        Ok(era)
    }

    /// Asks in the current revision first; anything but a result or an
    /// error only a current server sends means an older server.
    async fn connect(&self) -> anyhow::Result<Era> {
        let answer = self
            .post(&Era::Modern, "server/discover", json!({}), None)
            .await?;
        let message = answer.message.unwrap_or_default();
        if answer.status.is_success()
            && let Some(result) = message.get("result")
        {
            let versions = result["supportedVersions"].as_array();
            if versions.is_some_and(|v| !v.iter().any(|v| v == MODERN)) {
                bail!("сервер не знает MCP {MODERN}");
            }
            return Ok(Era::Modern);
        }
        match message["error"]["code"].as_i64() {
            Some(UNSUPPORTED_VERSION) => bail!(
                "сервер знает только MCP {}",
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
            bail!("версия MCP {version:?} не поддерживается");
        }
        let era = Era::Legacy {
            version: version.to_owned(),
            session: answer.session,
        };
        let method = "notifications/initialized";
        let headers = self.headers(&era, method, &json!({}), None);
        let body = json!({"jsonrpc": "2.0", "method": method});
        let done = self.api.open("POST", "", &[], &headers, Some(body)).await?;
        if !done.status().is_success() {
            bail!("{method}: HTTP {}", done.status());
        }
        Ok(era)
    }

    async fn post(
        &self,
        era: &Era,
        method: &str,
        params: Value,
        tool: Option<&Tool>,
    ) -> anyhow::Result<Answer> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let headers = self.headers(era, method, &params, tool);
        let body = envelope(era, id, method, params);
        let response = self.api.open("POST", "", &[], &headers, Some(body)).await?;
        read_answer(response, id).await
    }

    fn headers(
        &self,
        era: &Era,
        method: &str,
        params: &Value,
        tool: Option<&Tool>,
    ) -> Vec<(String, String)> {
        let mut all = headers(era, method, params, tool);
        all.extend(self.extra.iter().cloned());
        all
    }
}

fn client_info() -> Value {
    json!({"name": "stationd", "version": env!("CARGO_PKG_VERSION")})
}

/// The JSON-RPC message; a current server also gets the version and who
/// asks in `_meta`.
fn envelope(era: &Era, id: u64, method: &str, mut params: Value) -> Value {
    if *era == Era::Modern {
        params["_meta"] = json!({
            "io.modelcontextprotocol/protocolVersion": MODERN,
            "io.modelcontextprotocol/clientInfo": client_info(),
            "io.modelcontextprotocol/clientCapabilities": {},
        });
    }
    json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
}

/// Headers for a request: the current revision mirrors the method, the tool
/// name and marked arguments; older ones carry the session.
fn headers(era: &Era, method: &str, params: &Value, tool: Option<&Tool>) -> Vec<(String, String)> {
    let mut out = vec![("accept".to_owned(), ACCEPT_BOTH.to_owned())];
    let mut add = |name: &str, value: String| out.push((name.to_owned(), value));
    match era {
        Era::Modern => {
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
        Era::Legacy { version, session } => {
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
/// event stream.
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
    };
    if !(status.is_success() && is_stream(&resp)) {
        let bytes = http::body(resp, MAX_BODY).await?;
        answer.message = serde_json::from_slice(&bytes).ok();
        return Ok(answer);
    }
    let mut sse = Sse::default();
    let mut total = 0;
    while let Some(chunk) = resp.chunk().await? {
        total += chunk.len();
        if total > MAX_BODY {
            bail!("ответ больше {MAX_BODY} байт");
        }
        for data in sse.push(&chunk)? {
            let Ok(message) = serde_json::from_str::<Value>(&data) else {
                continue;
            };
            let reply = message.get("result").is_some() || message.get("error").is_some();
            if reply && message["id"] == json!(id) {
                answer.message = Some(message);
                return Ok(answer);
            }
        }
    }
    bail!("сервер закрыл соединение, не ответив")
}

fn rpc_error(error: &Value) -> anyhow::Error {
    let message = clean(
        error["message"].as_str().unwrap_or("без пояснений"),
        DESCRIPTION_CHARS,
    );
    match error["code"].as_i64() {
        Some(code) => anyhow!("MCP-сервер ответил ошибкой {code}: {message}"),
        None => anyhow!("MCP-сервер ответил ошибкой: {message}"),
    }
}

/// What the model gets from a tool result: its text, with other content
/// named but left out.
fn outcome(result: &Value) -> anyhow::Result<String> {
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
    if result["isError"] == true {
        let why = if text.is_empty() {
            "the tool failed"
        } else {
            &text
        };
        bail!("{why}");
    }
    Ok(text)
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
fn convert(connection: &str, raw: &[Value]) -> Vec<Tool> {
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

/// Server-sent events, split from a byte stream fed in pieces; only the
/// `data` of each event is kept. Lines end with LF or CRLF; a lone CR is
/// not taken as a line end, which no MCP server is known to send.
#[derive(Debug, Default)]
struct Sse {
    line: Vec<u8>,
    data: String,
    has_data: bool,
}

impl Sse {
    /// The data of every event that `chunk` completes.
    fn push(&mut self, chunk: &[u8]) -> anyhow::Result<Vec<String>> {
        let mut events = Vec::new();
        for &b in chunk {
            if b != b'\n' {
                self.line.push(b);
                if self.line.len() > MAX_BODY {
                    bail!("событие больше {MAX_BODY} байт");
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
                    bail!("событие больше {MAX_BODY} байт");
                }
            }
        }
        Ok(events)
    }
}

#[cfg(test)]
mod tests;
