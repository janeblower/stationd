//! Signed REST client for `https://quasar.yandex.net` (`syncd` / `backend` /
//! `glagol` backend endpoints).
//!
//! Every request signs its query string with hardware `X-Quasar-Signature` v2
//! headers via [`crate::yandex::keymaster::Signer`] and attaches
//! `Authorization: OAuth <auth_token>`.

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::yandex::identity::DeviceIdentity;
use crate::yandex::keymaster::{self, Signer};

pub const DEFAULT_BACKEND_URL: &str = "https://quasar.yandex.net";

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct SyncInfo {
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub account_config: Option<Value>,
    #[serde(default)]
    pub device_config: Option<Value>,
    #[serde(default)]
    pub system_config: Option<Value>,
    #[serde(default)]
    pub subscription: Option<Value>,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, Value>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct GlagolDeviceList {
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub devices: Vec<GlagolDevice>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct GlagolDevice {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub platform: String,
    #[serde(default)]
    pub glagol: Option<GlagolInfo>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct GlagolInfo {
    #[serde(default)]
    pub security: Option<GlagolSecurity>,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct GlagolSecurity {
    #[serde(default)]
    pub server_certificate: String,
    #[serde(default)]
    pub server_private_key: String,
}

impl std::fmt::Debug for GlagolSecurity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GlagolSecurity")
            .field("server_certificate_len", &self.server_certificate.len())
            .field("server_private_key", &"<redacted>")
            .finish()
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct GlagolTokenResponse {
    pub token: String,
}

/// Client for `quasar.yandex.net` signed REST API.
pub struct BackendClient {
    http: reqwest::Client,
    base_url: String,
    identity: DeviceIdentity,
    signer: Arc<dyn Signer>,
}

impl BackendClient {
    pub fn new(
        http: reqwest::Client,
        base_url: impl Into<String>,
        identity: DeviceIdentity,
        signer: Arc<dyn Signer>,
    ) -> Self {
        Self {
            http,
            base_url: base_url.into().trim_end_matches('/').to_owned(),
            identity,
            signer,
        }
    }

    pub async fn get_sync_info(&self, auth_token: &str) -> Result<SyncInfo> {
        let params = self.base_params(&[]);
        self.request_json(
            Method::GET,
            "/get_sync_info",
            &params,
            Some(auth_token),
            None,
        )
        .await
    }

    pub async fn register(&self, auth_token: &str, extra_params: &[(&str, &str)]) -> Result<Value> {
        let params = self.base_params(extra_params);
        self.request_json(Method::POST, "/register", &params, Some(auth_token), None)
            .await
    }

    pub async fn set_device_state(&self, auth_token: &str, body: &Value) -> Result<Value> {
        let params = self.base_params(&[]);
        self.request_json(
            Method::POST,
            "/set_device_state",
            &params,
            Some(auth_token),
            Some(body),
        )
        .await
    }

    pub async fn update_device_state(&self, auth_token: &str, body: &Value) -> Result<Value> {
        let params = self.base_params(&[]);
        self.request_json(
            Method::POST,
            "/update_device_state",
            &params,
            Some(auth_token),
            Some(body),
        )
        .await
    }

    pub async fn set_device_capability(&self, auth_token: &str, body: &Value) -> Result<Value> {
        let params = self.base_params(&[]);
        self.request_json(
            Method::POST,
            "/set_device_capability",
            &params,
            Some(auth_token),
            Some(body),
        )
        .await
    }

    pub async fn glagol_device_list(&self, auth_token: &str) -> Result<GlagolDeviceList> {
        let params = self.base_params(&[]);
        self.request_json(
            Method::GET,
            "/glagol/device_list",
            &params,
            Some(auth_token),
            None,
        )
        .await
    }

    pub async fn glagol_token(&self, auth_token: &str) -> Result<GlagolTokenResponse> {
        let params = self.base_params(&[]);
        self.request_json(
            Method::GET,
            "/glagol/token",
            &params,
            Some(auth_token),
            None,
        )
        .await
    }

    pub async fn glagol_check_token(
        &self,
        auth_token: &str,
        conversation_token: &str,
    ) -> Result<Value> {
        let params = self.base_params(&[]);
        let body = serde_json::json!({ "token": conversation_token });
        self.request_json(
            Method::POST,
            "/glagol/v2.0/check_token",
            &params,
            Some(auth_token),
            Some(&body),
        )
        .await
    }

    pub async fn push_events_batch(&self, auth_token: &str, body: &Value) -> Result<Value> {
        let params = self.base_params(&[]);
        self.request_json(
            Method::POST,
            "/gproxy/push_events_batch",
            &params,
            Some(auth_token),
            Some(body),
        )
        .await
    }

    fn base_params(&self, extra: &[(&str, &str)]) -> String {
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs())
            .to_string();
        let mut pairs: Vec<(&str, &str)> = vec![
            ("device_id", &self.identity.device_id),
            ("platform", &self.identity.device_type),
            ("software_version", &self.identity.software_version),
            ("ts", &ts),
        ];
        pairs.extend_from_slice(extra);
        pairs
            .into_iter()
            .map(|(k, v)| {
                format!(
                    "{}={}",
                    keymaster::percent_encode_rfc3986(k),
                    keymaster::percent_encode_rfc3986(v)
                )
            })
            .collect::<Vec<_>>()
            .join("&")
    }

    async fn request_json<T: for<'de> Deserialize<'de>>(
        &self,
        method: Method,
        endpoint: &str,
        url_params: &str,
        auth_token: Option<&str>,
        body: Option<&Value>,
    ) -> Result<T> {
        let url = format!("{}{endpoint}?{url_params}", self.base_url);
        let sig_headers = keymaster::sign_v2_headers(self.signer.as_ref(), url_params).await?;
        let mut req = self.http.request(method, &url);
        for (name, val) in sig_headers {
            req = req.header(name, val);
        }
        if let Some(token) = auth_token {
            req = req.header("Authorization", format!("OAuth {token}"));
        }
        if let Some(json) = body {
            req = req.json(json);
        }
        let resp = req
            .send()
            .await
            .with_context(|| format!("request {endpoint}"))?;
        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            bail!("quasar backend {endpoint} HTTP {status}: {text}");
        }
        resp.json::<T>()
            .await
            .with_context(|| format!("decode {endpoint} JSON"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::future::Future;
    use std::pin::Pin;
    use wiremock::matchers::{header, header_exists, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    struct FixedSigner;

    impl Signer for FixedSigner {
        fn sign<'a>(
            &'a self,
            data: &'a [u8],
        ) -> Pin<Box<dyn Future<Output = Result<Vec<u8>>> + Send + 'a>> {
            let sig = ring::digest::digest(&ring::digest::SHA256, data)
                .as_ref()
                .to_vec();
            Box::pin(async move { Ok(sig) })
        }
    }

    fn test_identity() -> DeviceIdentity {
        DeviceIdentity {
            device_id: "L00TEST0000001".into(),
            device_type: "yandexmicro".into(),
            manufacturer: "Yandex".into(),
            software_version: "0.369.1.46.4778262442.20261013.297".into(),
            os: "Linux".into(),
            os_version: "1.0".into(),
            app_id: "aliced".into(),
            app_version: "1.0".into(),
            localization: "ru".into(),
            uuid: "0123456789abcdef0123456789abcdef".into(),
            chip_id: None,
        }
    }

    #[tokio::test]
    async fn signs_and_calls_get_sync_info_and_glagol_device_list() {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/get_sync_info"))
            .and(query_param("device_id", "L00TEST0000001"))
            .and(query_param("platform", "yandexmicro"))
            .and(header("authorization", "OAuth test-tok"))
            .and(header("x-quasar-signature-version", "2"))
            .and(header("x-quasar-signature-cryptography", "keymaster_proxy"))
            .and(header_exists("x-quasar-signature"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "status": "ok",
                "device_config": {"name": "Станция Лайт"}
            })))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/glagol/device_list"))
            .and(header("x-quasar-signature-version", "2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "status": "ok",
                "devices": [{
                    "id": "L00TEST0000001",
                    "name": "Лайт",
                    "platform": "yandexmicro",
                    "glagol": {
                        "security": {
                            "server_certificate": "CERT",
                            "server_private_key": "SECRET-KEY"
                        }
                    }
                }]
            })))
            .mount(&server)
            .await;

        let client = BackendClient::new(
            reqwest::Client::new(),
            server.uri(),
            test_identity(),
            Arc::new(FixedSigner),
        );

        let sync = client.get_sync_info("test-tok").await.unwrap();
        assert_eq!(sync.status.as_deref(), Some("ok"));
        assert_eq!(sync.device_config.unwrap()["name"], "Станция Лайт");

        let list = client.glagol_device_list("test-tok").await.unwrap();
        assert_eq!(list.devices.len(), 1);
        let sec = list.devices[0]
            .glagol
            .as_ref()
            .unwrap()
            .security
            .as_ref()
            .unwrap();
        assert_eq!(sec.server_certificate, "CERT");
        assert!(!format!("{sec:?}").contains("SECRET-KEY"));
    }
}
