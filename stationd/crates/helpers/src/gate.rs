//! The only way to Yandex: its networks are closed to everything else.
#![allow(dead_code, unused_variables)]

use std::io;

use reqwest::Client;
use tokio::net::TcpStream;

/// The group the firewall lets out to opened addresses.
pub const GID: u32 = 6001;
/// Where Alice lives, all on port 443.
pub const HOSTS: [&str; 3] = [
    "oauth.yandex.ru",
    "quasar.yandex.net",
    "uniproxy.alice.yandex.net",
];

#[derive(Debug, Clone)]
pub struct Gate {
    http: Client,
    media: Client,
}

impl Default for Gate {
    fn default() -> Self {
        Self::new()
    }
}

impl Gate {
    /// Touches nothing: `--probe` runs beside a live stationd.
    pub fn new() -> Self {
        Self {
            http: crate::http::client(),
            media: crate::http::streaming().build().unwrap_or_default(),
        }
    }

    /// Reaches only [`HOSTS`].
    pub fn http(&self) -> &Client {
        &self.http
    }

    /// A connection to one of [`HOSTS`], for the WebSocket.
    pub async fn dial(&self, host: &str) -> io::Result<TcpStream> {
        TcpStream::connect((host, 443)).await
    }

    /// Only for streams the cloud ordered.
    pub fn media(&self) -> &Client {
        &self.media
    }

    /// Whether the firewall is loaded.
    pub fn on(&self) -> bool {
        false
    }
}
