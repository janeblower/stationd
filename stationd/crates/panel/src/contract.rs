#![allow(dead_code, unused_variables)]

use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;

use anyhow::Result;
use stationd_assistant::Assistant;
use stationd_wifi::Wifi;

/// The page, gzipped.
static PAGE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/index.html.gz"));

/// Serves the panel at `panel.listen` of the config until the process ends;
/// the certificate and the password in `dir` are made at the first start.
pub async fn start(dir: &Path, a: Arc<Assistant>, w: Arc<Wifi>) -> Result<SocketAddr> {
    todo!()
}
