//! Signs requests with the key of the speaker's secure hardware, through the
//! firmware's `keymaster_svc`.
//!
//! Both ways: `u32_be(magic) || u32_be(length) || protobuf`.

use std::fmt::Write as _;
use std::io;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use base64::Engine as _;
use prost::Message;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub const SOCKET: &str = "/dev/keymaster_svc";
const MAGIC: u32 = 0x42fa_851f;
const MAX_FRAME: usize = 1 << 20;
const TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, PartialEq, prost::Message)]
struct Request {
    #[prost(message, optional, tag = "1")]
    sign: Option<Sign>,
}

#[derive(Clone, PartialEq, prost::Message)]
struct Sign {
    #[prost(bytes = "vec", tag = "1")]
    data: Vec<u8>,
}

#[derive(Clone, PartialEq, prost::Message)]
struct Response {
    #[prost(message, optional, tag = "1")]
    error: Option<Failure>,
    #[prost(message, optional, tag = "2")]
    sign: Option<Signed>,
}

#[derive(Clone, PartialEq, prost::Message)]
struct Failure {
    #[prost(int32, tag = "1")]
    code: i32,
    #[prost(string, tag = "2")]
    message: String,
}

#[derive(Clone, PartialEq, prost::Message)]
struct Signed {
    #[prost(bytes = "vec", tag = "1")]
    signature: Vec<u8>,
}

/// The value of `X-Quasar-Signature`, version 2, for the query of a URL.
pub async fn sign(socket: &Path, query: &str) -> Result<String> {
    let request = Request {
        sign: Some(Sign {
            data: query.as_bytes().to_vec(),
        }),
    };
    let answer = tokio::time::timeout(TIMEOUT, exchange(socket, &request))
        .await
        .context("keymaster: timeout")?
        .context("keymaster")?;
    match answer {
        Response { sign: Some(s), .. } => Ok(header(&s.signature)),
        Response { error: Some(e), .. } => bail!("keymaster: error {}: {}", e.code, e.message),
        _ => bail!("keymaster: an empty answer"),
    }
}

async fn exchange(socket: &Path, request: &Request) -> Result<Response> {
    let mut stream = connect(socket)
        .await
        .with_context(|| format!("connect {}", socket.display()))?;
    stream.write_all(&frame(request)).await?;
    let magic = stream.read_u32().await?;
    ensure!(magic == MAGIC, "bad magic 0x{magic:08x}");
    let len = stream.read_u32().await? as usize;
    ensure!(len <= MAX_FRAME, "an answer of {len} bytes");
    let mut body = vec![0; len];
    stream.read_exact(&mut body).await?;
    Ok(Response::decode(body.as_slice())?)
}

fn frame(message: &impl Message) -> Vec<u8> {
    let body = message.encode_to_vec();
    let len = body.len() as u32;
    [&MAGIC.to_be_bytes()[..], &len.to_be_bytes(), &body].concat()
}

#[cfg(unix)]
async fn connect(path: &Path) -> io::Result<impl AsyncRead + AsyncWrite + Unpin> {
    tokio::net::UnixStream::connect(path).await
}

#[cfg(not(unix))]
async fn connect(_: &Path) -> io::Result<impl AsyncRead + AsyncWrite + Unpin> {
    Err::<tokio::io::Empty, _>(io::ErrorKind::Unsupported.into())
}

fn header(signature: &[u8]) -> String {
    percent_encode(&base64::engine::general_purpose::STANDARD.encode(signature))
}

/// A query or a form. The string itself is signed, so the encoding is RFC
/// 3986 to the letter: a space is `%20`, never `+`.
pub fn encode_pairs(pairs: &[(&str, &str)]) -> String {
    let pairs: Vec<String> = pairs
        .iter()
        .map(|(k, v)| format!("{}={}", percent_encode(k), percent_encode(v)))
        .collect();
    pairs.join("&")
}

fn percent_encode(text: &str) -> String {
    text.bytes().fold(String::new(), |mut out, b| {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(char::from(b));
        } else {
            let _ = write!(out, "%{b:02X}");
        }
        out
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_signature_is_percent_encoded_base64() {
        assert_eq!(header(&[0xfb, 0xff, 0xfe]), "%2B%2F%2F%2B");
        assert_eq!(header(&[0x01]), "AQ%3D%3D");
        assert_eq!(
            encode_pairs(&[("a", "б c"), ("d", "1")]),
            "a=%D0%B1%20c&d=1"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_query_is_signed_over_the_socket() {
        let dir = stationd_helpers::testing::temp_dir("keymaster");
        let socket = dir.join("svc");
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        let answers = [
            Response {
                sign: Some(Signed {
                    signature: vec![0x01],
                }),
                error: None,
            },
            Response {
                sign: None,
                error: Some(Failure {
                    code: -1,
                    message: "bad input".into(),
                }),
            },
        ];
        let service = tokio::spawn(async move {
            for answer in answers {
                let (mut conn, _) = listener.accept().await.unwrap();
                assert_eq!(conn.read_u32().await.unwrap(), MAGIC);
                let mut body = vec![0; conn.read_u32().await.unwrap() as usize];
                conn.read_exact(&mut body).await.unwrap();
                let asked = Request::decode(body.as_slice()).unwrap();
                assert_eq!(asked.sign.unwrap().data, b"ts=1");
                conn.write_all(&frame(&answer)).await.unwrap();
            }
        });
        assert_eq!(sign(&socket, "ts=1").await.unwrap(), "AQ%3D%3D");
        let err = sign(&socket, "ts=1").await.unwrap_err().to_string();
        assert!(err.contains("bad input"), "{err}");
        service.await.unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }
}
