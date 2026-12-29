//! Requests with a connection's secret, sent only to the hosts it allows.

use std::net::IpAddr;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, bail};
use reqwest::{Method, StatusCode, Url};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::web::{Auth, Guarded};
pub use crate::web::{HIDDEN, private};

/// The callers bound their requests themselves.
const NO_LIMIT: Duration = Duration::from_secs(24 * 3600);
pub const HTTP_METHODS: [&str; 5] = ["GET", "POST", "PUT", "PATCH", "DELETE"];

/// A web API that `http` tools call.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HttpConnection {
    pub base_url: String,
    /// The secret itself lives in the connection's key file, written from the UI.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<HttpAuth>,
    /// Hosts the tools may reach; empty means the host of `base_url`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_hosts: Vec<String>,
    /// Checked for a 2xx answer; without it any answer to `HEAD base_url`
    /// below 500 counts as up.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub health_path: Option<String>,
    /// Lets tools reach loopback, private and link-local addresses, such as a
    /// home server; off, a public API cannot be pointed at the home network.
    #[serde(default, skip_serializing_if = "is_false")]
    pub allow_private: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HttpAuth {
    #[serde(default = "default_auth_header")]
    pub header: String,
    /// Put before the secret, as in `Bearer <secret>`; without it the header
    /// is the secret alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scheme: Option<String>,
}

fn default_auth_header() -> String {
    "Authorization".into()
}

fn is_false(v: &bool) -> bool {
    !v
}

/// `text` with every `{name}` replaced by what `each` returns for it; a
/// name is latin letters, digits and `_`, and other braces stay as they are.
pub fn fill<E>(text: &str, mut each: impl FnMut(&str) -> Result<String, E>) -> Result<String, E> {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        match after.find('}') {
            Some(close) if is_param(&after[..close]) => {
                out.push_str(&each(&after[..close])?);
                rest = &after[close + 1..];
            }
            _ => {
                out.push('{');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    Ok(out)
}

/// The parameter a template string consists of entirely, as in `"{amount}"`.
pub fn whole_placeholder(text: &str) -> Option<&str> {
    text.strip_prefix('{')
        .and_then(|t| t.strip_suffix('}'))
        .filter(|name| is_param(name))
}

fn is_param(name: &str) -> bool {
    !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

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
    pub fn check(&self, url: &Url) -> anyhow::Result<()> {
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
}

#[derive(Debug)]
pub struct Prepared {
    pub method: Method,
    pub url: Url,
    pub headers: Vec<(String, String)>,
    pub body: Option<Value>,
}

/// Sends the request, following redirects only within the allowed hosts,
/// and reads at most `max` bytes of the answer.
pub async fn send(api: &Api, p: Prepared, max: u64) -> anyhow::Result<(StatusCode, Vec<u8>, bool)> {
    let resp = open(api, p.method, p.url, &p.headers, p.body).await?;
    let status = resp.status();
    let (bytes, cut) = read_limited(resp, max).await?;
    Ok((status, hide(api, bytes)?, cut))
}

pub fn hide_text(api: &Api, text: String) -> anyhow::Result<String> {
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
pub async fn open(
    api: &Api,
    method: Method,
    url: Url,
    headers: &[(String, String)],
    body: Option<Value>,
) -> anyhow::Result<reqwest::Response> {
    let auth = api
        .secret()?
        .zip(api.conn.auth.as_ref())
        .map(|(secret, auth)| Auth {
            header: auth.header.clone(),
            scheme: auth.scheme.clone(),
            secret,
        });
    let hosts = &api.conn.allowed_hosts;
    Guarded::new(
        &api.conn.base_url,
        hosts,
        auth,
        api.conn.allow_private,
        NO_LIMIT,
    )?
    .open(method.as_str(), url.as_str(), &[], headers, body)
    .await
}

pub async fn read_limited(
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
    if !HTTP_METHODS.contains(&method.as_str()) {
        bail!("method must be one of {}", HTTP_METHODS.join(", "));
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

/// Whether the connection answers: `health_path` must give 2xx, and without
/// it any answer to `HEAD base_url` below 500 will do; 429 passes either way.
pub async fn probe(api: &Api) -> anyhow::Result<()> {
    let path = api.conn.health_path.as_deref();
    let url = Url::parse(&path.map_or_else(
        || api.conn.base_url.clone(),
        |p| under(&api.conn.base_url, p),
    ))?;
    api.check(&url)?;
    let probe = Prepared {
        method: match path {
            Some(_) => Method::GET,
            None => Method::HEAD,
        },
        url,
        headers: Vec::new(),
        body: None,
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
    let (status, _, _) = send(api, probe, 1).await?;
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

pub fn under(base: &str, path: &str) -> String {
    format!(
        "{}/{}",
        base.trim_end_matches('/'),
        path.trim_start_matches('/')
    )
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use wiremock::matchers::path;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;

    fn api(base: &str, extra: Value) -> Api {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let mut conn = json!({"base_url": base});
        conn.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        Api::new(
            serde_json::from_value(conn).unwrap(),
            PathBuf::from("no-such-key-file"),
        )
    }

    #[tokio::test]
    async fn probes_check_the_health_path_or_any_answer() {
        let server = MockServer::start().await;
        Mock::given(path("/health"))
            .respond_with(ResponseTemplate::new(503))
            .mount(&server)
            .await;
        let plain = api(&server.uri(), json!({"allow_private": true}));
        probe(&plain).await.unwrap();
        let checked = api(
            &server.uri(),
            json!({"allow_private": true, "health_path": "/health"}),
        );
        assert!(probe(&checked).await.is_err());
        assert!(probe(&api(&server.uri(), json!({}))).await.is_err());
    }

    #[tokio::test]
    async fn a_rate_limited_probe_keeps_the_connection_up() {
        let server = MockServer::start().await;
        Mock::given(path("/usage"))
            .respond_with(ResponseTemplate::new(429))
            .expect(1)
            .mount(&server)
            .await;
        let checked = api(
            &server.uri(),
            json!({"allow_private": true, "health_path": "/usage"}),
        );
        probe(&checked).await.unwrap();
    }

    #[tokio::test]
    async fn a_reachability_probe_spends_no_key() {
        let server = MockServer::start().await;
        Mock::given(wiremock::matchers::header_exists("authorization"))
            .respond_with(ResponseTemplate::new(503))
            .mount(&server)
            .await;
        let mut keyed = api(
            &server.uri(),
            json!({"allow_private": true, "auth": {"scheme": "Bearer"}}),
        );
        keyed.key = Some("s3cret".into());
        probe(&keyed).await.unwrap();
    }
}
