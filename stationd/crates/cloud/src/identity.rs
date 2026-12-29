//! How the speaker introduces itself to the cloud.

use std::fmt::Write as _;
use std::sync::Arc;

use anyhow::{Result, bail};
use reqwest::Client;
use ring::digest::{SHA256, digest};
use stationd_core::Profile;
use stationd_core::profile::Stock;
use stationd_helpers::gate::Gate;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::http::Uri;

/// What stationd can carry out, whatever the model's own firmware can.
pub const FEATURES: [&str; 21] = [
    "relative_volume_change",
    "absolute_volume_change",
    "change_alarm_sound",
    "change_alarm_sound_level",
    "audio_client",
    "audio_client_hls",
    "tts_play_placeholder",
    "publicly_available",
    "directive_sequencer",
    "bluetooth_player",
    "set_alarm_semantic_frame_v2",
    "set_alarm_semantic_frame_v3",
    "thin_fm_radio_client",
    "notifications",
    "audio_bitrate192",
    "audio_bitrate320",
    "prefetch_invalidation",
    "play_tts_sound_level",
    "supports_streaming_response",
    "supports_directive_payload_raw",
    "supports_inner_directive_payload_raw",
];

#[derive(Debug, Clone, PartialEq)]
pub struct Identity {
    pub device_id: String,
    pub uuid: String,
    /// `cucumber`, `yandexmicro`, …
    pub model: String,
    pub name: String,
    pub firmware: String,
    pub stock: Stock,
}

impl Identity {
    pub fn of(profile: &Profile) -> Result<Self> {
        let stock = &profile.stock;
        let known = [
            &profile.firmware,
            &stock.api_key,
            &stock.x_client.1,
            &stock.auth_client.1,
        ];
        if known.iter().any(|value| value.is_empty()) {
            bail!("не нашлись настройки прошивки Яндекса");
        }
        Ok(Self::new(profile, profile.device_id()?))
    }

    pub fn new(profile: &Profile, device_id: String) -> Self {
        Self {
            uuid: uuid(&device_id),
            device_id,
            model: profile.id.clone(),
            name: profile.name.clone(),
            firmware: profile.firmware.clone(),
            stock: profile.stock.clone(),
        }
    }
}

/// The cloud takes another value for another speaker.
fn uuid(device_id: &str) -> String {
    let hash = digest(
        &SHA256,
        format!("yandex-stationd-uuid:{device_id}").as_bytes(),
    );
    hash.as_ref()[..16]
        .iter()
        .fold(String::new(), |mut out, byte| {
            let _ = write!(out, "{byte:02x}");
            out
        })
}

/// The way to Yandex. Tests put their own servers in place of its hosts.
#[derive(Clone)]
pub struct Net {
    pub gate: Gate,
    pub oauth: Arc<str>,
    pub quasar: Arc<str>,
    pub uniproxy: Arc<str>,
}

impl Net {
    pub fn new(gate: Gate) -> Self {
        Self {
            gate,
            oauth: "https://oauth.yandex.ru".into(),
            quasar: "https://quasar.yandex.net".into(),
            uniproxy: "wss://uniproxy.alice.yandex.net/uni.ws".into(),
        }
    }

    pub fn http(&self) -> &Client {
        self.gate.http()
    }

    /// A connection for the WebSocket.
    pub async fn dial(&self) -> Result<TcpStream> {
        let uri: Uri = self.uniproxy.parse()?;
        let host = uri.host().unwrap_or_default();
        let tcp = match host.parse::<std::net::IpAddr>() {
            Ok(ip) => TcpStream::connect((ip, uri.port_u16().unwrap_or(443))).await?,
            Err(_) => self.gate.dial(host).await?,
        };
        tcp.set_nodelay(true)?;
        Ok(tcp)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use stationd_core::testing::profile;

    #[test]
    fn without_the_stock_config_there_is_no_identity() {
        let err = Identity::of(profile("cucumber")).unwrap_err();
        assert_eq!(err.to_string(), "не нашлись настройки прошивки Яндекса");
    }

    #[test]
    fn the_uuid_stays_that_of_the_device() {
        let id = Identity::new(profile("yandexmicro"), "L00TEST0000001".into());
        assert_eq!(id.model, "yandexmicro");
        assert_eq!(id.uuid, "684c2c9c31cbb86669a3364d2738db3b");
    }
}
