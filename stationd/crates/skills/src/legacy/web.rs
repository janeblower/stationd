//! `http` tools: a request built from a template, sent only to the hosts its
//! connection allows, with the connection's secret added by stationd.

use std::collections::BTreeMap;
use std::path::PathBuf;

use anyhow::{Context, anyhow, bail};
use reqwest::{Method, Url};
use serde::Serialize;
use serde_json::{Map, Value};
use stationd_helpers::legacy::web::{
    Api, HIDDEN, HttpConnection, Prepared, fill, send, under, whole_placeholder,
};

use super::config::{HttpTool, OpenMeteoConnection};

const DEFAULT_MAX_BYTES: u64 = 256 << 10;
/// The most the model gets back; a longer result is cut.
pub const RESULT_MAX_CHARS: usize = 4000;
const ERROR_BODY_CHARS: usize = 200;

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

fn show(p: &Prepared, api: &Api) -> Shown {
    let mut headers: BTreeMap<String, String> = p.headers.iter().cloned().collect();
    if let Some(auth) = &api.conn.auth {
        let shown = match &auth.scheme {
            Some(scheme) => format!("{scheme} {HIDDEN}"),
            None => HIDDEN.to_owned(),
        };
        headers.insert(auth.header.clone(), shown);
    }
    Shown {
        method: p.method.to_string(),
        url: p.url.to_string(),
        headers,
        body: p.body.clone(),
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
    let request = Some(show(&prepared, api));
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

#[cfg(test)]
mod tests;
