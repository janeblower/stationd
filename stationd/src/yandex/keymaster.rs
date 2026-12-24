//! Client for the OP-TEE hardware cryptography daemon `/dev/keymaster_svc`
//! and generator of `X-Quasar-Signature` v2 HTTP headers.
//!
//! Wire protocol (verified against `/usr/bin/keymaster_svc`):
//!   `u32_be(0x42fa851f) || u32_be(payload_len) || protobuf(Request | Response)`
//!
//! Signature v2 algorithm (verified against `/system/vendor/quasar/maind`):
//! 1. `sig = keymaster.sign(url_params.as_bytes())`
//! 2. `b64 = base64_standard(sig)`
//! 3. `header = rfc3986_percent_encode(b64)`
//!
//! Headers:
//! - `X-Quasar-Signature-Version: 2`
//! - `X-Quasar-Signature-Cryptography: keymaster_proxy`
//! - `X-Quasar-Signature: <header>`

use std::fmt::Write as _;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use base64::Engine as _;
use prost::Message;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;

pub const DEFAULT_SOCKET: &str = "/dev/keymaster_svc";
pub const FRAME_MAGIC: u32 = 0x42fa_851f;
const MAX_FRAME_LEN: usize = 1 << 20;
const IO_TIMEOUT: Duration = Duration::from_secs(5);

pub const HEADER_SIGNATURE: &str = "X-Quasar-Signature";
pub const HEADER_VERSION: &str = "X-Quasar-Signature-Version";
pub const HEADER_CRYPTOGRAPHY: &str = "X-Quasar-Signature-Cryptography";
pub const CRYPTOGRAPHY_KEYMASTER_PROXY: &str = "keymaster_proxy";

/// `quasar.keymaster_proxy_client.proto.Request`
#[derive(Clone, PartialEq, prost::Message)]
pub struct Request {
    #[prost(oneof = "request::Body", tags = "1, 2, 3")]
    pub body: Option<request::Body>,
}

pub mod request {
    #[derive(Clone, PartialEq, prost::Oneof)]
    pub enum Body {
        #[prost(message, tag = "1")]
        Sign(super::SignRequest),
        #[prost(message, tag = "2")]
        Decrypt(super::DecryptRequest),
        #[prost(message, tag = "3")]
        ExportKey(super::ExportKeyRequest),
    }
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct SignRequest {
    #[prost(bytes = "vec", tag = "1")]
    pub data: Vec<u8>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct DecryptRequest {
    #[prost(bytes = "vec", tag = "1")]
    pub data: Vec<u8>,
}

#[derive(Clone, Copy, PartialEq, Eq, prost::Message)]
pub struct ExportKeyRequest {}

/// `quasar.keymaster_proxy_client.proto.Response`
#[derive(Clone, PartialEq, prost::Message)]
pub struct Response {
    #[prost(oneof = "response::Body", tags = "1, 2, 3, 4")]
    pub body: Option<response::Body>,
}

pub mod response {
    #[derive(Clone, PartialEq, prost::Oneof)]
    pub enum Body {
        #[prost(message, tag = "1")]
        Error(super::ErrorResponse),
        #[prost(message, tag = "2")]
        Sign(super::SignResponse),
        #[prost(message, tag = "3")]
        Decrypt(super::DecryptResponse),
        #[prost(message, tag = "4")]
        ExportKey(super::ExportKeyResponse),
    }
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct ErrorResponse {
    #[prost(int32, tag = "1")]
    pub code: i32,
    #[prost(string, tag = "2")]
    pub message: String,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct SignResponse {
    #[prost(bytes = "vec", tag = "1")]
    pub signature: Vec<u8>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct DecryptResponse {
    #[prost(bytes = "vec", tag = "1")]
    pub data: Vec<u8>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct ExportKeyResponse {
    #[prost(bytes = "vec", tag = "1")]
    pub key: Vec<u8>,
}

/// Abstract hardware signer so HTTP clients can be tested without OP-TEE.
pub trait Signer: Send + Sync {
    fn sign<'a>(
        &'a self,
        data: &'a [u8],
    ) -> Pin<Box<dyn Future<Output = Result<Vec<u8>>> + Send + 'a>>;

    fn cryptography(&self) -> &'static str {
        CRYPTOGRAPHY_KEYMASTER_PROXY
    }
}

/// Async client talking to `/dev/keymaster_svc`.
#[derive(Debug, Clone)]
pub struct KeymasterClient {
    socket_path: PathBuf,
}

impl Default for KeymasterClient {
    fn default() -> Self {
        Self::new(DEFAULT_SOCKET)
    }
}

impl KeymasterClient {
    pub fn new(socket_path: impl Into<PathBuf>) -> Self {
        Self {
            socket_path: socket_path.into(),
        }
    }

    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    pub async fn sign_bytes(&self, data: &[u8]) -> Result<Vec<u8>> {
        let resp = self
            .exchange(Request {
                body: Some(request::Body::Sign(SignRequest {
                    data: data.to_vec(),
                })),
            })
            .await?;
        match resp.body {
            Some(response::Body::Sign(s)) => Ok(s.signature),
            Some(response::Body::Error(e)) => {
                bail!("keymaster sign error {}: {}", e.code, e.message)
            }
            other => bail!("keymaster unexpected response to SignRequest: {other:?}"),
        }
    }

    pub async fn decrypt_bytes(&self, data: &[u8]) -> Result<Vec<u8>> {
        let resp = self
            .exchange(Request {
                body: Some(request::Body::Decrypt(DecryptRequest {
                    data: data.to_vec(),
                })),
            })
            .await?;
        match resp.body {
            Some(response::Body::Decrypt(d)) => Ok(d.data),
            Some(response::Body::Error(e)) => {
                bail!("keymaster decrypt error {}: {}", e.code, e.message)
            }
            other => bail!("keymaster unexpected response to DecryptRequest: {other:?}"),
        }
    }

    pub async fn export_public_key(&self) -> Result<Vec<u8>> {
        let resp = self
            .exchange(Request {
                body: Some(request::Body::ExportKey(ExportKeyRequest {})),
            })
            .await?;
        match resp.body {
            Some(response::Body::ExportKey(k)) => Ok(k.key),
            Some(response::Body::Error(e)) => {
                bail!("keymaster export_key error {}: {}", e.code, e.message)
            }
            other => bail!("keymaster unexpected response to ExportKeyRequest: {other:?}"),
        }
    }

    async fn exchange(&self, req: Request) -> Result<Response> {
        let payload = req.encode_to_vec();
        ensure!(
            payload.len() <= MAX_FRAME_LEN,
            "keymaster request too large"
        );
        let mut frame = Vec::with_capacity(8 + payload.len());
        frame.extend_from_slice(&FRAME_MAGIC.to_be_bytes());
        frame.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        frame.extend_from_slice(&payload);

        let path = &self.socket_path;
        let fut = async {
            let mut stream = UnixStream::connect(path)
                .await
                .with_context(|| format!("connect {}", path.display()))?;
            stream
                .write_all(&frame)
                .await
                .context("write keymaster frame")?;

            let mut hdr = [0u8; 8];
            stream
                .read_exact(&mut hdr)
                .await
                .context("read keymaster header")?;
            let magic = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
            ensure!(
                magic == FRAME_MAGIC,
                "bad keymaster response magic: 0x{magic:08x}"
            );
            let len = u32::from_be_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]) as usize;
            ensure!(len <= MAX_FRAME_LEN, "keymaster response too large: {len}");
            let mut body = vec![0u8; len];
            stream
                .read_exact(&mut body)
                .await
                .context("read keymaster body")?;
            Response::decode(body.as_slice()).context("decode keymaster Response")
        };
        tokio::time::timeout(IO_TIMEOUT, fut)
            .await
            .context("keymaster timeout")?
    }
}

impl Signer for KeymasterClient {
    fn sign<'a>(
        &'a self,
        data: &'a [u8],
    ) -> Pin<Box<dyn Future<Output = Result<Vec<u8>>> + Send + 'a>> {
        Box::pin(self.sign_bytes(data))
    }
}

/// Encodes raw signature bytes into `X-Quasar-Signature` v2 value:
/// standard Base64 followed by RFC 3986 percent-encoding (keeping `A-Za-z0-9-._~`).
pub fn encode_signature_v2(raw_signature: &[u8]) -> String {
    let b64 = base64::engine::general_purpose::STANDARD.encode(raw_signature);
    percent_encode_rfc3986(&b64)
}

pub fn percent_encode_rfc3986(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 16);
    for b in input.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(b));
        } else {
            let _ = write!(&mut out, "%{b:02X}");
        }
    }
    out
}

/// Produces the three `X-Quasar-Signature*` headers for `url_params` (version 2).
pub async fn sign_v2_headers(
    signer: &dyn Signer,
    url_params: &str,
) -> Result<[(&'static str, String); 3]> {
    let sig = signer.sign(url_params.as_bytes()).await?;
    Ok([
        (HEADER_VERSION, "2".into()),
        (HEADER_CRYPTOGRAPHY, signer.cryptography().into()),
        (HEADER_SIGNATURE, encode_signature_v2(&sig)),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::UnixListener;

    #[test]
    fn encodes_signature_v2_as_percent_encoded_base64() {
        // Bytes [0xfb, 0xff, 0xfe] -> Base64 "+//+" -> percent-encoded "%2B%2F%2F%2B"
        assert_eq!(encode_signature_v2(&[0xfb, 0xff, 0xfe]), "%2B%2F%2F%2B");
        // Bytes [0x01] -> Base64 "AQ==" -> percent-encoded "AQ%3D%3D"
        assert_eq!(encode_signature_v2(&[0x01]), "AQ%3D%3D");
    }

    #[tokio::test]
    async fn exchanges_framed_protobuf_over_unix_socket() {
        let dir = std::env::temp_dir().join(format!("stationd-km-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("keymaster_svc");
        let listener = UnixListener::bind(&sock).unwrap();

        let server = tokio::spawn(async move {
            for _ in 0..4 {
                let (mut conn, _) = listener.accept().await.unwrap();
                let mut hdr = [0u8; 8];
                conn.read_exact(&mut hdr).await.unwrap();
                assert_eq!(
                    u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]),
                    FRAME_MAGIC
                );
                let len = u32::from_be_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]) as usize;
                let mut body = vec![0u8; len];
                conn.read_exact(&mut body).await.unwrap();
                let req = Request::decode(body.as_slice()).unwrap();
                let resp = match req.body {
                    Some(request::Body::Sign(s)) if s.data == b"fail" => Response {
                        body: Some(response::Body::Error(ErrorResponse {
                            code: -1,
                            message: "bad input".into(),
                        })),
                    },
                    Some(request::Body::Sign(s)) => {
                        let mut sig = s.data;
                        sig.reverse();
                        Response {
                            body: Some(response::Body::Sign(SignResponse { signature: sig })),
                        }
                    }
                    Some(request::Body::Decrypt(d)) => Response {
                        body: Some(response::Body::Decrypt(DecryptResponse {
                            data: d.data.into_iter().map(|b| b ^ 0x55).collect(),
                        })),
                    },
                    Some(request::Body::ExportKey(_)) => Response {
                        body: Some(response::Body::ExportKey(ExportKeyResponse {
                            key: b"PUBKEY".to_vec(),
                        })),
                    },
                    None => unreachable!(),
                };
                let out = resp.encode_to_vec();
                let mut frame = Vec::with_capacity(8 + out.len());
                frame.extend_from_slice(&FRAME_MAGIC.to_be_bytes());
                frame.extend_from_slice(&(out.len() as u32).to_be_bytes());
                frame.extend_from_slice(&out);
                conn.write_all(&frame).await.unwrap();
            }
        });

        let client = KeymasterClient::new(&sock);
        let headers = sign_v2_headers(&client, "device_id=L001&ts=123")
            .await
            .unwrap();
        assert_eq!(headers[0], (HEADER_VERSION, "2".into()));
        assert_eq!(headers[1], (HEADER_CRYPTOGRAPHY, "keymaster_proxy".into()));
        let expected_sig: Vec<u8> = b"device_id=L001&ts=123".iter().copied().rev().collect();
        assert_eq!(
            headers[2],
            (HEADER_SIGNATURE, encode_signature_v2(&expected_sig))
        );

        assert_eq!(
            client.decrypt_bytes(&[0x55, 0x00]).await.unwrap(),
            vec![0x00, 0x55]
        );
        assert_eq!(client.export_public_key().await.unwrap(), b"PUBKEY");
        let err = client.sign_bytes(b"fail").await.unwrap_err().to_string();
        assert!(err.contains("bad input"), "{err}");

        server.await.unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }
}
