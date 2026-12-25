//! Native Yandex Station cloud stack: hardware identity, OP-TEE keymaster
//! signing, OAuth2 account storage, Quasar backend REST API, persistent Alice
//! UniProxy client, and native DirectiveSequencer.

pub mod auth;
pub mod backend;
pub mod ble_setup;
pub mod directives;
pub mod glagol;
pub mod identity;
pub mod keymaster;
pub mod mdns;
pub mod music;
pub mod runtime;
pub mod smart_volume;
pub mod uniproxy;
pub mod uniproxy_proto;

use serde::{Deserialize, Serialize};

/// Configuration for native Yandex services interoperability (`yandexmicro` defaults).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct YandexConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_backend_url")]
    pub backend_url: String,
    #[serde(default = "default_uniproxy_url")]
    pub uniproxy_url: String,
    #[serde(default = "default_music_ws_url")]
    pub music_ws_url: String,
    #[serde(default = "default_keymaster_socket")]
    pub keymaster_socket: String,
    #[serde(default = "default_account_storage")]
    pub account_storage: String,
    #[serde(default = "default_api_key")]
    pub api_key: String,
    #[serde(default = "default_software_version")]
    pub software_version: String,
    #[serde(default = "default_device_name")]
    pub device_name: String,
}

impl Default for YandexConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            backend_url: default_backend_url(),
            uniproxy_url: default_uniproxy_url(),
            music_ws_url: default_music_ws_url(),
            keymaster_socket: default_keymaster_socket(),
            account_storage: default_account_storage(),
            api_key: default_api_key(),
            software_version: default_software_version(),
            device_name: default_device_name(),
        }
    }
}

fn default_backend_url() -> String {
    "https://quasar.yandex.net".into()
}

fn default_uniproxy_url() -> String {
    "wss://uniproxy.alice.yandex.net/uni.ws".into()
}

fn default_music_ws_url() -> String {
    "wss://ws.api.music.yandex.net/quasar/websocket".into()
}

fn default_keymaster_socket() -> String {
    keymaster::DEFAULT_SOCKET.into()
}

fn default_account_storage() -> String {
    "/data/quasar/account_storage.dat".into()
}

fn default_api_key() -> String {
    "51ae06cc-5c8f-48dc-93ae-7214517679e6".into()
}

fn default_software_version() -> String {
    "0.369.1.46.4778262442.20261013.297".into()
}

fn default_device_name() -> String {
    "Яндекс.Станция Лайт".into()
}
