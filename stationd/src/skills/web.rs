//! `http` tools: a request built from a template, sent only to the hosts its
//! connection allows, with the connection's secret added by stationd.

use std::collections::BTreeMap;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use anyhow::{Context, anyhow, bail};
use reqwest::{Client, Method, StatusCode, Url, header};
use serde::Serialize;
use serde_json::{Map, Value};

use crate::config::{HttpConnection, HttpTool, OpenMeteoConnection, fill, whole_placeholder};
use crate::providers::USER_AGENT;

const DEFAULT_MAX_BYTES: u64 = 256 << 10;
/// The most the model gets back; a longer result is cut.
pub const RESULT_MAX_CHARS: usize = 4000;
const MAX_REDIRECTS: usize = 5;
const ERROR_BODY_CHARS: usize = 200;
const HIDDEN: &str = "•••";

/// An http connection ready to use.
#[derive(Debug, Clone)]
pub struct Api {
    pub conn: HttpConnection,
    pub key_file: PathBuf,
    /// A secret typed in the UI but not saved yet; it wins over the file.
    pub key: Option<String>,
}

impl Api {
    pub fn new(conn: HttpConnection, key_file: PathBuf) -> Self {
        Self {
            conn,
            key_file,
            key: None,
        }
    }

    fn secret(&self) -> anyhow::Result<Option<String>> {
        if self.conn.auth.is_none() {
            return Ok(None);
        }
        let stored = || std::fs::read_to_string(&self.key_file).unwrap_or_default();
        let secret = self.key.clone().unwrap_or_else(stored);
        match secret.trim() {
            "" => bail!("the connection's secret is not set"),
            s => Ok(Some(s.to_owned())),
        }
    }

    /// Whether a connection that needs a secret has one; checked on every use.
    pub fn ready(&self) -> bool {
        self.secret().is_ok()
    }

    /// Refuses `url` unless it is http(s) on an allowed host and, for an
    /// address literal, outside private networks when those are not allowed.
    /// Named hosts are checked again when they are resolved.
    fn check(&self, url: &Url) -> anyhow::Result<()> {
        if !matches!(url.scheme(), "http" | "https") {
            bail!("{} is not http(s)", url.scheme());
        }
        let host = url.host_str().context("the URL has no host")?;
        let base = Url::parse(&self.conn.base_url)?;
        let allowed = match self.conn.allowed_hosts.as_slice() {
            [] => base.host_str().into_iter().any(|h| h == host),
            hosts => hosts.iter().any(|h| h == host),
        };
        if !allowed {
            bail!("host {host} is not allowed for this connection");
        }
        let literal = host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .parse::<IpAddr>()
            .ok();
        if !self.conn.allow_private && literal.is_some_and(private) {
            bail!("{host} is in a private network; the connection does not allow that");
        }
        Ok(())
    }

    fn client(&self) -> anyhow::Result<&'static Client> {
        client(self.conn.allow_private)
    }
}

/// The request as a person may see it: the secret is hidden.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Shown {
    pub method: String,
    pub url: String,
    pub headers: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<Value>,
}

/// One run of a tool: what was sent, the status, and the result for the model.
#[derive(Debug)]
pub struct Exchange {
    pub request: Option<Shown>,
    pub status: Option<u16>,
    pub result: anyhow::Result<Value>,
}

/// A request filled in from the template and checked against the connection.
#[derive(Debug)]
pub struct Prepared {
    method: Method,
    url: Url,
    headers: Vec<(String, String)>,
    body: Option<Value>,
}

pub fn prepare(api: &Api, tool: &HttpTool, args: &Map<String, Value>) -> anyhow::Result<Prepared> {
    let path = fill(&tool.url, |name| {
        Ok::<_, anyhow::Error>(encode(&text(arg(args, name)?)))
    })?;
    let url = if path.starts_with("http://") || path.starts_with("https://") {
        path
    } else {
        under(&api.conn.base_url, &path)
    };
    let mut url = Url::parse(&url).with_context(|| format!("bad URL {url}"))?;
    let pairs = filled(&tool.query, args)?;
    if !pairs.is_empty() {
        let mut query = url.query_pairs_mut();
        for (k, v) in &pairs {
            query.append_pair(k, v);
        }
    }
    api.check(&url)?;
    let method = Method::from_bytes(tool.method.as_bytes())?;
    let body = match &tool.body {
        Some(template) => render_body(template, args)?,
        None => None,
    };
    Ok(Prepared {
        method,
        url,
        headers: filled(&tool.headers, args)?,
        body,
    })
}

impl Prepared {
    fn show(&self, api: &Api) -> Shown {
        let mut headers: BTreeMap<String, String> = self.headers.iter().cloned().collect();
        if let Some(auth) = &api.conn.auth {
            let shown = match &auth.scheme {
                Some(scheme) => format!("{scheme} {HIDDEN}"),
                None => HIDDEN.to_owned(),
            };
            headers.insert(auth.header.clone(), shown);
        }
        Shown {
            method: self.method.to_string(),
            url: self.url.to_string(),
            headers,
            body: self.body.clone(),
        }
    }
}

/// Runs `tool` once with `args`; the caller bounds the time.
pub async fn call(api: &Api, tool: &HttpTool, args: &Value) -> Exchange {
    let empty = Map::new();
    let args = args.as_object().unwrap_or(&empty);
    let prepared = match prepare(api, tool, args) {
        Ok(p) => p,
        Err(err) => {
            return Exchange {
                request: None,
                status: None,
                result: Err(err),
            };
        }
    };
    let request = Some(prepared.show(api));
    let max = tool.max_bytes.unwrap_or(DEFAULT_MAX_BYTES);
    let pointer = tool.result.as_deref().map(|p| {
        fill(p, |n| {
            let token = text(arg(args, n)?);
            Ok::<_, anyhow::Error>(token.replace('~', "~0").replace('/', "~1"))
        })
    });
    let (status, result) = match (pointer.transpose(), send(api, prepared, max).await) {
        (Err(err), _) => (None, Err(err)),
        (Ok(pointer), Ok((status, body, cut))) if status.is_success() => {
            (Some(status), extract(pointer.as_deref(), &body, cut, max))
        }
        (_, Ok((status, body, _))) => (
            Some(status),
            Err(anyhow!("HTTP {status}: {}", snippet(&body))),
        ),
        (_, Err(err)) => (None, Err(err)),
    };
    Exchange {
        request,
        status: status.map(|s| s.as_u16()),
        result,
    }
}

/// Sends the request, following redirects only within the allowed hosts,
/// and reads at most `max` bytes of the answer.
async fn send(api: &Api, p: Prepared, max: u64) -> anyhow::Result<(StatusCode, Vec<u8>, bool)> {
    let resp = open(api, p.method, p.url, &p.headers, p.body).await?;
    let status = resp.status();
    let (bytes, cut) = read_limited(resp, max).await?;
    Ok((status, hide(api, bytes)?, cut))
}

pub(crate) fn hide_text(api: &Api, text: String) -> anyhow::Result<String> {
    Ok(String::from_utf8_lossy(&hide(api, text.into_bytes())?).into_owned())
}

/// `body` with every copy of the connection's secret hidden, as a server
/// may echo the request back.
fn hide(api: &Api, body: Vec<u8>) -> anyhow::Result<Vec<u8>> {
    let Some(secret) = api.secret()? else {
        return Ok(body);
    };
    let secret = secret.as_bytes();
    let mut out = Vec::with_capacity(body.len());
    let mut rest = body.as_slice();
    while !rest.is_empty() {
        if rest.starts_with(secret) {
            out.extend_from_slice(HIDDEN.as_bytes());
            rest = &rest[secret.len()..];
        } else {
            out.push(rest[0]);
            rest = &rest[1..];
        }
    }
    Ok(out)
}

/// Sends a request with the connection's secret, following redirects only
/// within the allowed hosts, and returns the answer unread.
pub(crate) async fn open(
    api: &Api,
    mut method: Method,
    mut url: Url,
    headers: &[(String, String)],
    mut body: Option<Value>,
) -> anyhow::Result<reqwest::Response> {
    api.check(&url)?;
    let client = api.client()?;
    let secret = api.secret()?;
    for _ in 0..=MAX_REDIRECTS {
        let mut req = client.request(method.clone(), url.clone());
        for (name, value) in headers {
            req = req.header(name, value);
        }
        if let (Some(auth), Some(secret)) = (&api.conn.auth, &secret) {
            let value = match &auth.scheme {
                Some(scheme) => format!("{scheme} {secret}"),
                None => secret.clone(),
            };
            let mut value = header::HeaderValue::from_str(&value)
                .map_err(|_| anyhow!("the secret is not a valid header value"))?;
            value.set_sensitive(true);
            req = req.header(&auth.header, value);
        }
        if let Some(body) = &body {
            req = req.json(body);
        }
        let resp = req
            .send()
            .await
            .map_err(|e| anyhow::Error::new(e.without_url()))?;
        let status = resp.status();
        if status.is_redirection()
            && let Some(location) = resp.headers().get(header::LOCATION)
        {
            let next = url.join(location.to_str()?)?;
            api.check(&next).context("redirect refused")?;
            let to_get = status == StatusCode::SEE_OTHER
                || (method == Method::POST
                    && matches!(status, StatusCode::MOVED_PERMANENTLY | StatusCode::FOUND));
            if to_get {
                method = Method::GET;
                body = None;
            }
            url = next;
            continue;
        }
        return Ok(resp);
    }
    bail!("more than {MAX_REDIRECTS} redirects")
}

pub(crate) async fn read_limited(
    mut resp: reqwest::Response,
    max: u64,
) -> anyhow::Result<(Vec<u8>, bool)> {
    let max = usize::try_from(max).unwrap_or(usize::MAX);
    let mut out = Vec::new();
    while let Some(chunk) = resp.chunk().await? {
        let room = max - out.len();
        if chunk.len() > room {
            out.extend_from_slice(&chunk[..room]);
            return Ok((out, true));
        }
        out.extend_from_slice(&chunk);
    }
    Ok((out, false))
}

/// The part of the answer the model gets, cut to [`RESULT_MAX_CHARS`].
fn extract(pointer: Option<&str>, body: &[u8], cut: bool, max: u64) -> anyhow::Result<Value> {
    let value = match pointer.filter(|p| !p.is_empty()) {
        Some(_) if cut => bail!("the answer is larger than {max} bytes"),
        Some(ptr) => serde_json::from_slice::<Value>(body)
            .context("the answer is not JSON")?
            .pointer(ptr)
            .cloned()
            .with_context(|| format!("no {ptr} in the answer"))?,
        None => match serde_json::from_slice(body) {
            Ok(value) if !cut => value,
            _ => Value::String(String::from_utf8_lossy(body).into_owned()),
        },
    };
    let shown = text(&value);
    Ok(if shown.chars().count() > RESULT_MAX_CHARS {
        let head: String = shown.chars().take(RESULT_MAX_CHARS).collect();
        Value::String(format!("{head}…"))
    } else {
        value
    })
}

/// A request a script makes: `path` under the connection's base URL or a
/// full URL on an allowed host, with the same host, redirect, private
/// network and size rules as `http` tools.
/// The answer is JSON when it parses, text otherwise, and never shows the
/// secret, even if the server echoes it back.
pub async fn script_request(
    api: &Api,
    method: &str,
    path: &str,
    query: &[(String, String)],
    body: Option<Value>,
    max: u64,
) -> anyhow::Result<(u16, Value)> {
    let method = method.to_ascii_uppercase();
    if !crate::config::HTTP_METHODS.contains(&method.as_str()) {
        bail!(
            "method must be one of {}",
            crate::config::HTTP_METHODS.join(", ")
        );
    }
    if body.is_some() && method == "GET" {
        bail!("a GET request has no body");
    }
    let mut url = if path.starts_with('/') {
        Url::parse(&under(&api.conn.base_url, path))?
    } else if path.starts_with("https://") || path.starts_with("http://") {
        Url::parse(path)?
    } else {
        bail!("path must start with / or be a full URL on an allowed host");
    };
    if !query.is_empty() {
        url.query_pairs_mut().extend_pairs(query);
    }
    let method = Method::from_bytes(method.as_bytes())?;
    let resp = open(api, method, url, &[], body).await?;
    let status = resp.status().as_u16();
    let (bytes, cut) = read_limited(resp, max).await?;
    let text = String::from_utf8_lossy(&hide(api, bytes)?).into_owned();
    let value = match serde_json::from_str(&text) {
        Ok(value) if !cut => value,
        _ => Value::String(text),
    };
    Ok((status, value))
}

/// The keyless Open-Meteo API as a connection, checked with the smallest
/// forecast for the home place.
pub fn open_meteo(home: &OpenMeteoConnection) -> Api {
    let conn = HttpConnection {
        base_url: "https://api.open-meteo.com".into(),
        auth: None,
        allowed_hosts: vec![
            "api.open-meteo.com".into(),
            "geocoding-api.open-meteo.com".into(),
        ],
        health_path: Some(format!(
            "/v1/forecast?latitude={}&longitude={}&current=temperature_2m",
            home.latitude, home.longitude
        )),
        allow_private: false,
    };
    Api::new(conn, PathBuf::new())
}

/// Whether the connection answers: `health_path` must give 2xx, and without
/// it any answer to `HEAD base_url` below 500 will do; 429 passes either way.
pub async fn probe(api: &Api) -> anyhow::Result<()> {
    let path = api.conn.health_path.as_deref();
    let url = Url::parse(&path.map_or_else(
        || api.conn.base_url.clone(),
        |p| under(&api.conn.base_url, p),
    ))?;
    api.check(&url)?;
    let tool = HttpTool {
        method: if path.is_some() { "GET" } else { "HEAD" }.into(),
        url: url.to_string(),
        query: BTreeMap::new(),
        headers: BTreeMap::new(),
        body: None,
        result: None,
        timeout_ms: None,
        max_bytes: Some(1),
    };
    // Without a health path only reachability is checked, and a keyed
    // request every minute gets keys like Tavily's blocked.
    let anonymous;
    let api = match path {
        Some(_) => api,
        None => {
            anonymous = Api {
                conn: HttpConnection {
                    auth: None,
                    ..api.conn.clone()
                },
                ..api.clone()
            };
            &anonymous
        }
    };
    let prepared = prepare(api, &tool, &Map::new())?;
    let (status, _, _) = send(api, prepared, 1).await?;
    // A limit on the probe itself says nothing about the real requests, and
    // treating it as down makes the retry spend even more of that limit.
    let fine = if status == StatusCode::TOO_MANY_REQUESTS {
        true
    } else if path.is_some() {
        status.is_success()
    } else {
        !status.is_server_error()
    };
    if !fine {
        bail!("HTTP {status}");
    }
    Ok(())
}

fn under(base: &str, path: &str) -> String {
    format!(
        "{}/{}",
        base.trim_end_matches('/'),
        path.trim_start_matches('/')
    )
}

/// Template pairs filled in; a pair whose whole value is a missing argument
/// is left out.
fn filled(
    templates: &BTreeMap<String, String>,
    args: &Map<String, Value>,
) -> anyhow::Result<Vec<(String, String)>> {
    let mut out = Vec::new();
    for (k, v) in templates {
        if whole_placeholder(v).is_some_and(|n| args.get(n).is_none_or(Value::is_null)) {
            continue;
        }
        out.push((
            k.clone(),
            fill(v, |n| Ok::<_, anyhow::Error>(text(arg(args, n)?)))?,
        ));
    }
    Ok(out)
}

/// The body template with arguments in place as JSON values; an object key
/// whose value is a missing argument is left out.
fn render_body(template: &Value, args: &Map<String, Value>) -> anyhow::Result<Option<Value>> {
    Ok(match template {
        Value::String(s) => match whole_placeholder(s) {
            Some(name) => args.get(name).filter(|v| !v.is_null()).cloned(),
            None => Some(Value::String(fill(s, |n| {
                Ok::<_, anyhow::Error>(text(arg(args, n)?))
            })?)),
        },
        Value::Array(items) => Some(Value::Array(
            items
                .iter()
                .map(|v| Ok(render_body(v, args)?.unwrap_or(Value::Null)))
                .collect::<anyhow::Result<_>>()?,
        )),
        Value::Object(map) => {
            let mut out = Map::new();
            for (k, v) in map {
                if let Some(v) = render_body(v, args)? {
                    out.insert(k.clone(), v);
                }
            }
            Some(Value::Object(out))
        }
        other => Some(other.clone()),
    })
}

fn arg<'a>(args: &'a Map<String, Value>, name: &str) -> anyhow::Result<&'a Value> {
    args.get(name)
        .filter(|v| !v.is_null())
        .with_context(|| format!("missing argument {name}"))
}

fn text(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// Percent-encodes everything but RFC 3986 unreserved characters, so an
/// argument cannot add path segments, a query or a fragment.
fn encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn snippet(body: &[u8]) -> String {
    String::from_utf8_lossy(body)
        .chars()
        .take(ERROR_BODY_CHARS)
        .collect()
}

/// Loopback, private, link-local, carrier-grade NAT, multicast and
/// unspecified addresses: none of them belongs to a public API.
pub fn private(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, ..] = v4.octets();
            v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_multicast()
                || a == 0
                || (a == 100 && (b & 0xc0) == 64)
        }
        IpAddr::V6(v6) => {
            let s = v6.segments();
            // IPv4-compatible and NAT64 addresses reach the IPv4 address inside.
            let nat64 = (s[..6] == [0x64, 0xff9b, 0, 0, 0, 0])
                .then(|| std::net::Ipv4Addr::from(u32::from(s[6]) << 16 | u32::from(s[7])));
            v6.to_ipv4()
                .or(nat64)
                .is_some_and(|v4| private(IpAddr::V4(v4)))
                || v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (s[0] & 0xfe00) == 0xfc00
                || (s[0] & 0xffc0) == 0xfe80
        }
    }
}

/// Resolves names and, unless private networks are allowed, refuses any
/// that point into one; checking here, not before the request, leaves no
/// window for the name to change its address.
struct Resolver {
    allow_private: bool,
}

impl reqwest::dns::Resolve for Resolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let allow_private = self.allow_private;
        let host = name.as_str().to_owned();
        Box::pin(async move {
            let addrs: Vec<SocketAddr> =
                tokio::net::lookup_host((host.as_str(), 0)).await?.collect();
            if !allow_private && let Some(a) = addrs.iter().find(|a| private(a.ip())) {
                return Err(format!("{host} is in a private network ({})", a.ip()).into());
            }
            Ok(Box::new(addrs.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

/// One client per private-network setting. Redirects are followed by hand
/// and a proxy from the environment would hide the real address, so both
/// are off; pooled connections are not kept, as tool calls are rare.
fn client(allow_private: bool) -> anyhow::Result<&'static Client> {
    static CLIENTS: [OnceLock<Result<Client, String>>; 2] = [OnceLock::new(), OnceLock::new()];
    CLIENTS[usize::from(allow_private)]
        .get_or_init(|| {
            Client::builder()
                .user_agent(USER_AGENT)
                .redirect(reqwest::redirect::Policy::none())
                .no_proxy()
                .pool_max_idle_per_host(0)
                .dns_resolver(Arc::new(Resolver { allow_private }))
                .build()
                .map_err(|e| e.to_string())
        })
        .as_ref()
        .map_err(|e| anyhow!("http client: {e}"))
}

#[cfg(test)]
mod tests;
