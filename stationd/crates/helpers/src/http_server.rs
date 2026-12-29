//! Just enough HTTP/1.1 for the UI: one request per connection, bounded sizes.

use serde::Serialize;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

const MAX_HEAD: usize = 16 * 1024;
const MAX_BODY: usize = 1024 * 1024;
/// As much of a body that is too large is read to be answered.
const MAX_SKIPPED: usize = 16 * 1024 * 1024;
const MAX_HEADERS: usize = 32;

#[derive(Debug, thiserror::Error)]
pub enum HttpError {
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("malformed request: {0}")]
    Malformed(String),
    #[error("request too large")]
    TooLarge,
    #[error("connection closed")]
    Closed,
}

#[derive(Debug, Clone, Default)]
pub struct Request {
    pub method: String,
    pub path: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Request {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    pub fn cookie(&self, name: &str) -> Option<&str> {
        self.header("cookie")?
            .split(';')
            .filter_map(|c| c.trim().split_once('='))
            .find(|(n, _)| *n == name)
            .map(|(_, v)| v)
    }
}

#[derive(Debug, Clone)]
pub struct Response {
    pub status: u16,
    pub content_type: &'static str,
    pub headers: Vec<(&'static str, String)>,
    pub body: Vec<u8>,
}

impl Response {
    pub fn new(status: u16, content_type: &'static str, body: impl Into<Vec<u8>>) -> Self {
        Self {
            status,
            content_type,
            headers: Vec::new(),
            body: body.into(),
        }
    }

    pub fn json(status: u16, value: &impl Serialize) -> Self {
        match serde_json::to_vec(value) {
            Ok(body) => Self::new(status, "application/json", body),
            Err(err) => Self::error(500, &format!("encode: {err}")),
        }
    }

    pub fn error(status: u16, message: &str) -> Self {
        Self::json(status, &serde_json::json!({ "error": message }))
    }

    pub fn with_header(mut self, name: &'static str, value: impl Into<String>) -> Self {
        self.headers.push((name, value.into()));
        self
    }
}

pub async fn read_request(r: &mut (impl AsyncRead + Unpin)) -> Result<Request, HttpError> {
    let (mut req, mut body) = read_head(r).await?;
    let length = req.header("content-length").map(|v| v.trim().parse());
    let length: usize = length
        .unwrap_or(Ok(0))
        .map_err(|_| HttpError::Malformed("content-length".into()))?;
    if length > MAX_BODY {
        // Closed with the rest unread, the connection is reset and the browser
        // sees no answer.
        let rest = (length - body.len().min(length)).min(MAX_SKIPPED);
        tokio::io::copy(&mut r.take(rest as u64), &mut tokio::io::sink()).await?;
        return Err(HttpError::TooLarge);
    }
    let have = body.len().min(length);
    body.resize(length, 0);
    r.read_exact(&mut body[have..]).await?;
    req.body = body;
    Ok(req)
}

/// The request without its body, and what came after its head.
async fn read_head(r: &mut (impl AsyncRead + Unpin)) -> Result<(Request, Vec<u8>), HttpError> {
    let mut buf = Vec::with_capacity(4096);
    let mut chunk = [0u8; 4096];
    loop {
        let n = r.read(&mut chunk).await?;
        if n == 0 {
            return Err(HttpError::Closed);
        }
        buf.extend_from_slice(&chunk[..n]);
        let mut headers = [httparse::EMPTY_HEADER; MAX_HEADERS];
        let mut parsed = httparse::Request::new(&mut headers);
        let status = parsed
            .parse(&buf)
            .map_err(|e| HttpError::Malformed(e.to_string()))?;
        let httparse::Status::Complete(length) = status else {
            if buf.len() > MAX_HEAD {
                return Err(HttpError::TooLarge);
            }
            continue;
        };
        let headers = parsed.headers.iter().map(|h| {
            let value = String::from_utf8_lossy(h.value).into_owned();
            (h.name.to_owned(), value)
        });
        let req = Request {
            method: parsed.method.unwrap_or_default().to_owned(),
            path: parsed.path.unwrap_or_default().to_owned(),
            headers: headers.collect(),
            body: Vec::new(),
        };
        return Ok((req, buf.split_off(length)));
    }
}

pub async fn write_response(
    w: &mut (impl AsyncWrite + Unpin),
    resp: &Response,
) -> std::io::Result<()> {
    let mut head = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\
         X-Content-Type-Options: nosniff\r\nX-Frame-Options: DENY\r\nCache-Control: no-store\r\n",
        resp.status,
        reason(resp.status),
        resp.content_type,
        resp.body.len()
    );
    for (name, value) in &resp.headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("\r\n");
    w.write_all(head.as_bytes()).await?;
    w.write_all(&resp.body).await?;
    w.flush().await
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        301 => "Moved Permanently",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        413 => "Payload Too Large",
        422 => "Unprocessable Content",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        _ => "Error",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn parse(raw: &[u8]) -> Result<Request, HttpError> {
        let mut r = raw;
        read_request(&mut r).await
    }

    #[tokio::test]
    async fn reads_head_and_body() {
        let req = parse(
            b"POST /api/login HTTP/1.1\r\nHost: x\r\nContent-Length: 5\r\n\
              Cookie: a=1; stationd_session=t.k\r\n\r\nhello",
        )
        .await
        .unwrap();
        assert_eq!(
            (req.method.as_str(), req.path.as_str()),
            ("POST", "/api/login")
        );
        assert_eq!(req.body, b"hello");
        assert_eq!(req.cookie("stationd_session"), Some("t.k"));
        assert_eq!(req.header("HOST"), Some("x"));
    }

    #[tokio::test]
    async fn an_oversized_body_is_read_and_refused() {
        let length = MAX_BODY + 1;
        let mut raw = format!("POST / HTTP/1.1\r\nContent-Length: {length}\r\n\r\n");
        raw.push_str(&"a".repeat(length));
        let mut left = raw.as_bytes();
        let read = read_request(&mut left).await;
        assert!(matches!(read, Err(HttpError::TooLarge)));
        assert!(left.is_empty());
    }

    #[tokio::test]
    async fn rejects_endless_heads() {
        let raw = format!("GET / HTTP/1.1\r\nX: {}", "a".repeat(MAX_HEAD + 10));
        assert!(matches!(
            parse(raw.as_bytes()).await,
            Err(HttpError::TooLarge)
        ));
    }
}
