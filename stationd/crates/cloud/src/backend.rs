//! `quasar.yandex.net`: the settings made in the app, the speaker's own
//! certificate and the tokens of its clients on the LAN.

use std::path::Path;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use reqwest::Method;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use stationd_helpers::http;

use crate::auth::{HTTP_TIMEOUT, Refused};
use crate::identity::{Identity, Net};
use crate::keymaster;

const MAX_ANSWER: usize = 4 * 1024 * 1024;

#[derive(Deserialize)]
struct SyncInfo {
    #[serde(default)]
    device_config: Value,
}

#[derive(Deserialize)]
struct Devices {
    /// Those of the whole household, of every kind.
    #[serde(default)]
    devices: Vec<Value>,
}

/// What the app and Home Assistant know this speaker by. PEM.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Certificate {
    #[serde(rename = "server_certificate")]
    pub cert: String,
    #[serde(rename = "server_private_key")]
    pub key: String,
}

#[derive(Clone)]
pub struct Backend {
    net: Net,
    identity: Arc<Identity>,
}

impl Backend {
    pub fn new(net: Net, identity: Arc<Identity>) -> Self {
        Self { net, identity }
    }

    /// The settings of the speaker in the app.
    pub async fn device_config(&self, token: &str) -> Result<Value> {
        let info: SyncInfo = self.get("/get_sync_info", token).await?;
        Ok(info.device_config)
    }

    /// `None` if the cloud has none for this speaker.
    pub async fn certificate(&self, token: &str) -> Result<Option<Certificate>> {
        let list: Devices = self.get("/glagol/device_list", token).await?;
        Ok(ours(&list, &self.identity.device_id))
    }

    /// Whether a client on the LAN may command the speaker.
    pub async fn admits(&self, token: &str, client: &str) -> Result<bool> {
        let body = json!({ "token": client });
        let answer: Value = self
            .signed(Method::POST, "/glagol/v2.0/check_token", token, Some(&body))
            .await?;
        Ok(answer["status"] == "ok")
    }

    async fn get<T: DeserializeOwned>(&self, path: &str, token: &str) -> Result<T> {
        self.signed(Method::GET, path, token, None).await
    }

    async fn signed<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        token: &str,
        body: Option<&Value>,
    ) -> Result<T> {
        let query = self.query();
        let signature = keymaster::sign(Path::new(keymaster::SOCKET), &query).await?;
        self.send(method, path, token, body, (&query, &signature))
            .await
    }

    fn query(&self) -> String {
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs())
            .to_string();
        keymaster::encode_pairs(&[
            ("device_id", &self.identity.device_id),
            ("platform", &self.identity.model),
            ("software_version", &self.identity.firmware),
            ("ts", &ts),
        ])
    }

    async fn send<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        token: &str,
        body: Option<&Value>,
        (query, signature): (&str, &str),
    ) -> Result<T> {
        let url = format!("{}{path}?{query}", self.net.quasar);
        let mut request = self
            .net
            .http()
            .request(method, url)
            .timeout(HTTP_TIMEOUT)
            .header("X-Quasar-Signature-Version", "2")
            .header("X-Quasar-Signature-Cryptography", "keymaster_proxy")
            .header("X-Quasar-Signature", signature)
            .header("Authorization", format!("OAuth {token}"));
        if let Some(body) = body {
            request = request.json(body);
        }
        let answer = match http::send(request).await {
            Ok(answer) => answer,
            Err(
                err @ http::Error::Status {
                    code: 401 | 403, ..
                },
            ) => {
                return Err(Refused(format!("{path}: {err}")).into());
            }
            Err(err) => return Err(err).with_context(|| path.to_owned()),
        };
        let body = http::body(answer, MAX_ANSWER).await?;
        serde_json::from_slice(&body).with_context(|| format!("{path}: decode the answer"))
    }
}

fn ours(list: &Devices, id: &str) -> Option<Certificate> {
    let ours = list.devices.iter().find(|d| d["id"] == id)?;
    let found = Certificate::deserialize(&ours["glagol"]["security"]).ok();
    found.filter(|c| !c.cert.is_empty() && !c.key.is_empty())
}

#[cfg(test)]
mod tests {
    use wiremock::matchers::{header, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;
    use stationd_core::testing::profile;
    use stationd_helpers::gate::Gate;

    #[test]
    fn another_device_of_the_household_may_have_no_certificate() {
        let whole = json!({"server_certificate": "CERT", "server_private_key": "KEY"});
        let list = json!({"devices": [
            {"id": "tv", "glagol": {"security": {"server_certificate": null}}},
            {"id": 7},
            {"id": "ours", "glagol": {"security": whole}},
        ]});
        let list = serde_json::from_value(list).unwrap();
        assert_eq!(ours(&list, "ours").unwrap().key, "KEY");
        assert!(ours(&list, "tv").is_none() && ours(&list, "gone").is_none());
    }

    #[tokio::test]
    async fn requests_are_signed_and_a_refused_token_is_told_apart() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/get_sync_info"))
            .and(query_param("device_id", "L00TEST0000001"))
            .and(query_param("platform", "yandexmicro"))
            .and(header("authorization", "OAuth good"))
            .and(header("x-quasar-signature-version", "2"))
            .and(header("x-quasar-signature-cryptography", "keymaster_proxy"))
            .and(header("x-quasar-signature", "AQ%3D%3D"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "status": "ok",
                "device_config": {"name": "Лайт"}
            })))
            .mount(&server)
            .await;
        Mock::given(header("authorization", "OAuth bad"))
            .respond_with(ResponseTemplate::new(403))
            .mount(&server)
            .await;
        let net = Net {
            quasar: server.uri().into(),
            ..Net::new(Gate::new())
        };
        let identity = Identity::new(profile("yandexmicro"), "L00TEST0000001".into());
        let backend = Backend::new(net, Arc::new(identity));
        let query = backend.query();
        let get = |token| {
            let signed = (query.as_str(), "AQ%3D%3D");
            backend.send::<SyncInfo>(Method::GET, "/get_sync_info", token, None, signed)
        };
        assert_eq!(get("good").await.unwrap().device_config["name"], "Лайт");
        assert!(get("bad").await.err().unwrap().is::<Refused>());
    }
}
