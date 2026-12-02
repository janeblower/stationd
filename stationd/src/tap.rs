//! Transparent WebSocket relay that records every frame between aliced and an
//! upstream Uniproxy. Used to learn which server events aliced depends on.

use base64::Engine;
use serde::Serialize;
use tokio_tungstenite::tungstenite::http::{HeaderMap, HeaderName, HeaderValue};

/// Headers that belong to the downstream handshake and must not be replayed upstream.
const HANDSHAKE_HEADERS: [&str; 7] = [
    "host",
    "connection",
    "upgrade",
    "sec-websocket-key",
    "sec-websocket-version",
    "sec-websocket-extensions",
    "sec-websocket-protocol",
];

const SECRET_MARKERS: [&str; 5] = ["auth", "cookie", "token", "key", "session"];

/// Returns the client's handshake headers that should be sent to the upstream.
pub fn forwarded_headers(headers: &HeaderMap) -> Vec<(HeaderName, HeaderValue)> {
    headers
        .iter()
        .filter(|(name, _)| !HANDSHAKE_HEADERS.contains(&name.as_str()))
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect()
}

/// Splits a `Sec-WebSocket-Protocol` header into the offered subprotocols.
pub fn offered_subprotocols(headers: &HeaderMap) -> Vec<String> {
    headers
        .get_all("sec-websocket-protocol")
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Appends the client's query string to the upstream URL.
pub fn upstream_url(base: &str, query: Option<&str>) -> String {
    match query.filter(|q| !q.is_empty()) {
        None => base.to_owned(),
        Some(q) if base.contains('?') => format!("{base}&{q}"),
        Some(q) => format!("{base}?{q}"),
    }
}

/// Header map rendered for the trace, with credential-like values masked.
pub fn redacted_headers(headers: &HeaderMap) -> Vec<(String, String)> {
    headers
        .iter()
        .map(|(name, value)| {
            let name = name.as_str().to_owned();
            let secret = SECRET_MARKERS.iter().any(|m| name.contains(m));
            let value = if secret {
                format!("<redacted {} bytes>", value.len())
            } else {
                String::from_utf8_lossy(value.as_bytes()).into_owned()
            };
            (name, value)
        })
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Direction {
    Client,
    Server,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum FrameKind {
    Text,
    Binary,
    Close,
}

/// One JSONL line of the trace.
#[derive(Debug, Serialize)]
pub struct FrameRecord {
    pub ms: u128,
    pub dir: Direction,
    pub kind: FrameKind,
    pub len: usize,
    pub data: String,
}

impl FrameRecord {
    pub fn new(ms: u128, dir: Direction, kind: FrameKind, payload: &[u8]) -> Self {
        Self {
            ms,
            dir,
            kind,
            len: payload.len(),
            data: base64::engine::general_purpose::STANDARD.encode(payload),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.append(*name, HeaderValue::from_static(value));
        }
        map
    }

    #[test]
    fn forwarded_headers_drop_handshake_and_host() {
        let map = headers(&[
            ("host", "127.0.0.1:8443"),
            ("sec-websocket-key", "abc"),
            ("sec-websocket-protocol", "x"),
            ("x-yandex-device", "station"),
        ]);
        let names: Vec<_> = forwarded_headers(&map)
            .into_iter()
            .map(|(n, _)| n.to_string())
            .collect();
        assert_eq!(names, ["x-yandex-device"]);
    }

    #[test]
    fn offered_subprotocols_split_and_trim() {
        let map = headers(&[
            ("sec-websocket-protocol", "a, b ,"),
            ("sec-websocket-protocol", "c"),
        ]);
        assert_eq!(offered_subprotocols(&map), ["a", "b", "c"]);
    }

    #[test]
    fn upstream_url_merges_query() {
        assert_eq!(upstream_url("wss://h/uni.ws", None), "wss://h/uni.ws");
        assert_eq!(upstream_url("wss://h/uni.ws", Some("")), "wss://h/uni.ws");
        assert_eq!(
            upstream_url("wss://h/uni.ws", Some("a=1")),
            "wss://h/uni.ws?a=1"
        );
        assert_eq!(
            upstream_url("wss://h/uni.ws?x=2", Some("a=1")),
            "wss://h/uni.ws?x=2&a=1"
        );
    }

    #[test]
    fn redacted_headers_mask_credentials() {
        let map = headers(&[("authorization", "OAuth secret"), ("user-agent", "quasar")]);
        let out = redacted_headers(&map);
        assert_eq!(
            out[0],
            ("authorization".into(), "<redacted 12 bytes>".into())
        );
        assert_eq!(out[1], ("user-agent".into(), "quasar".into()));
    }

    #[test]
    fn frame_record_encodes_payload() {
        let rec = FrameRecord::new(5, Direction::Client, FrameKind::Binary, &[1, 2, 3]);
        let json = serde_json::to_string(&rec).unwrap();
        assert_eq!(
            json,
            r#"{"ms":5,"dir":"client","kind":"binary","len":3,"data":"AQID"}"#
        );
    }
}
