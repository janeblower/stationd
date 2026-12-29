//! Native Yandex Station cloud stack: hardware identity, OP-TEE keymaster
//! signing, OAuth2 account storage, Quasar backend REST API, persistent Alice
//! UniProxy client, and native DirectiveSequencer.

pub mod alice;
pub mod auth;
pub mod backend;
pub mod directives;
pub mod dnd;
pub mod identity;
pub mod runtime;
pub mod smart_volume;
#[cfg(any(test, feature = "testing"))]
pub mod test_directives;
#[cfg(any(test, feature = "testing"))]
pub mod testing;
pub mod uniproxy;
pub mod uniproxy_proto;
pub mod wire;

#[cfg(test)]
mod fixtures;

use std::time::Duration;

use serde::{Deserialize, Serialize};

/// Bounds each request to the cloud, body included.
const HTTP_TIMEOUT: Duration = Duration::from_secs(15);

/// Configuration for native Yandex services interoperability .
/// What the speaker reports about itself has a default on Station Lite only.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct YandexConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_backend_url")]
    pub backend_url: String,
    #[serde(default = "default_uniproxy_url")]
    pub uniproxy_url: String,
    #[serde(default = "default_keymaster_socket")]
    pub keymaster_socket: String,
    #[serde(default = "default_account_storage")]
    pub account_storage: String,
    #[serde(default = "default_api_key")]
    pub api_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub software_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supported_features: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub experiments: Option<Vec<String>>,
}

impl Default for YandexConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            backend_url: default_backend_url(),
            uniproxy_url: default_uniproxy_url(),
            keymaster_socket: default_keymaster_socket(),
            account_storage: default_account_storage(),
            api_key: default_api_key(),
            software_version: None,
            device_name: None,
            supported_features: None,
            experiments: None,
        }
    }
}

fn default_backend_url() -> String {
    "https://quasar.yandex.net".into()
}

fn default_uniproxy_url() -> String {
    "wss://uniproxy.alice.yandex.net/uni.ws".into()
}

fn default_keymaster_socket() -> String {
    crate::keymaster::DEFAULT_SOCKET.into()
}

fn default_account_storage() -> String {
    "/data/quasar/account_storage.dat".into()
}

fn default_api_key() -> String {
    "51ae06cc-5c8f-48dc-93ae-7214517679e6".into()
}
