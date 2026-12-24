//! BLE GATT primary setup & provisioning (`ble_initd` equivalent) for
//! Yandex Station Lite (`yandexmicro`).
//!
//! Service and characteristic UUIDs match `/system/vendor/quasar/quasar.cfg`:
//! - Service:       `664578b6-c390-42d8-956e-c1ae8b646436`
//! - `deviceId`:    `4276d829-46ce-4ce9-9f30-30dbb9a43724` (Read)
//! - `wifiList`:    `e985aa00-e701-4d5d-96b9-f38ae3d7ee16` (Read)
//! - `connect`:     `f25d4a0d-6266-4254-943e-3e20606f2fa6` (Write)
//! - `token`:       `5b66e7df-1b0f-4a9d-8492-5c3f3b866c80` (Write)
//! - `status`:      `9879f69f-510f-4a0c-b500-79de90342997` (Read / Notify, plain)
//! - `longWriteTest`: `29d49103-16f4-4fcd-85c7-42d0e43d16d9` (Write)

use std::future::Future;
use std::pin::Pin;
use std::process::Command;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

pub const SERVICE_UUID: &str = "664578b6-c390-42d8-956e-c1ae8b646436";
pub const CHAR_DEVICE_ID: &str = "4276d829-46ce-4ce9-9f30-30dbb9a43724";
pub const CHAR_WIFI_LIST: &str = "e985aa00-e701-4d5d-96b9-f38ae3d7ee16";
pub const CHAR_CONNECT: &str = "f25d4a0d-6266-4254-943e-3e20606f2fa6";
pub const CHAR_TOKEN: &str = "5b66e7df-1b0f-4a9d-8492-5c3f3b866c80";
pub const CHAR_STATUS: &str = "9879f69f-510f-4a0c-b500-79de90342997";
pub const CHAR_LONG_WRITE_TEST: &str = "29d49103-16f4-4fcd-85c7-42d0e43d16d9";

/// Plain-protocol setup status values emitted on `CHAR_STATUS`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SetupStatus {
    Idle,
    WifiConnecting,
    WifiConnected,
    Authenticating,
    Configured,
    Error(String),
}

impl SetupStatus {
    pub fn as_plain(&self) -> String {
        match self {
            Self::Idle => "IDLE".into(),
            Self::WifiConnecting => "WIFI_CONNECTING".into(),
            Self::WifiConnected => "WIFI_CONNECTED".into(),
            Self::Authenticating => "AUTHENTICATING".into(),
            Self::Configured => "CONFIGURED".into(),
            Self::Error(msg) => format!("ERROR:{msg}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WifiNetwork {
    pub ssid: String,
    pub rssi: i32,
    pub secure: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ConnectPayload {
    pub ssid: String,
    #[serde(default)]
    pub password: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TokenPayload {
    #[serde(alias = "xToken", alias = "code", alias = "token")]
    pub auth_code: String,
}

/// Hardware Wi-Fi + account linking hooks used by [`BleSetupSession`].
pub trait SetupBackend: Send + Sync {
    fn scan_wifi(&self) -> Pin<Box<dyn Future<Output = Result<Vec<WifiNetwork>>> + Send + '_>>;
    fn connect_wifi<'a>(
        &'a self,
        ssid: &'a str,
        password: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>>;
    fn link_account<'a>(
        &'a self,
        auth_code: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>>;
}

/// Real Wi-Fi scanning/connection implementation backed by `wpa_cli`.
pub struct WpaCliWifi {
    pub iface: String,
}

impl Default for WpaCliWifi {
    fn default() -> Self {
        Self {
            iface: "wlan0".into(),
        }
    }
}

impl WpaCliWifi {
    pub fn scan(&self) -> Result<Vec<WifiNetwork>> {
        let _ = Command::new("wpa_cli")
            .args(["-i", &self.iface, "scan"])
            .status();
        let out = Command::new("wpa_cli")
            .args(["-i", &self.iface, "scan_results"])
            .output()
            .context("run wpa_cli scan_results")?;
        if !out.status.success() {
            bail!("wpa_cli scan_results failed");
        }
        Ok(parse_wpa_scan_results(&String::from_utf8_lossy(
            &out.stdout,
        )))
    }

    pub fn connect(&self, ssid: &str, password: &str) -> Result<()> {
        let id_out = Command::new("wpa_cli")
            .args(["-i", &self.iface, "add_network"])
            .output()
            .context("wpa_cli add_network")?;
        let id = String::from_utf8_lossy(&id_out.stdout).trim().to_owned();
        if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
            bail!("unexpected network id: {id}");
        }
        let run = |args: &[&str]| -> Result<()> {
            let status = Command::new("wpa_cli")
                .args(["-i", &self.iface])
                .args(args)
                .status()
                .context("run wpa_cli")?;
            if !status.success() {
                bail!("wpa_cli {:?} failed", args);
            }
            Ok(())
        };
        let q_ssid = format!("\"{ssid}\"");
        run(&["set_network", &id, "ssid", &q_ssid])?;
        if password.is_empty() {
            run(&["set_network", &id, "key_mgmt", "NONE"])?;
        } else {
            let q_psk = format!("\"{password}\"");
            run(&["set_network", &id, "psk", &q_psk])?;
        }
        run(&["enable_network", &id])?;
        run(&["select_network", &id])?;
        run(&["save_config"])?;
        Ok(())
    }
}

/// Parses standard `wpa_cli scan_results` tab-separated output.
pub fn parse_wpa_scan_results(text: &str) -> Vec<WifiNetwork> {
    let mut best: std::collections::BTreeMap<String, WifiNetwork> =
        std::collections::BTreeMap::new();
    for line in text.lines().skip(1) {
        let cols: Vec<&str> = line.split('\t').collect();
        if cols.len() < 5 {
            continue;
        }
        let rssi = cols[2].trim().parse::<i32>().unwrap_or(-100);
        let flags = cols[3];
        let ssid = cols[4].trim();
        if ssid.is_empty() {
            continue;
        }
        let secure = flags.contains("WPA") || flags.contains("WEP") || flags.contains("RSN");
        best.entry(ssid.to_owned())
            .and_modify(|n| {
                if rssi > n.rssi {
                    n.rssi = rssi;
                }
            })
            .or_insert(WifiNetwork {
                ssid: ssid.to_owned(),
                rssi,
                secure,
            });
    }
    let mut list: Vec<_> = best.into_values().collect();
    list.sort_by_key(|a| std::cmp::Reverse(a.rssi));
    list
}

/// Reassembles multi-packet BLE writes terminated by `'\0'` or complete JSON.
#[derive(Default)]
pub struct PacketAssembler {
    buf: Vec<u8>,
}

impl PacketAssembler {
    pub fn push(&mut self, chunk: &[u8]) -> Option<Vec<u8>> {
        if let Some(nul) = chunk.iter().position(|&b| b == 0) {
            self.buf.extend_from_slice(&chunk[..nul]);
            return Some(std::mem::take(&mut self.buf));
        }
        self.buf.extend_from_slice(chunk);
        if self.buf.starts_with(b"{")
            && serde_json::from_slice::<serde_json::Value>(&self.buf).is_ok()
        {
            return Some(std::mem::take(&mut self.buf));
        }
        None
    }

    pub fn clear(&mut self) {
        self.buf.clear();
    }
}

/// GATT session handling reads and writes across all 6 Yandex setup characteristics.
pub struct BleSetupSession {
    device_id: String,
    backend: Arc<dyn SetupBackend>,
    status_tx: watch::Sender<SetupStatus>,
    connect_asm: Mutex<PacketAssembler>,
    token_asm: Mutex<PacketAssembler>,
    long_write_bytes: Mutex<Vec<u8>>,
}

impl BleSetupSession {
    pub fn new(device_id: impl Into<String>, backend: Arc<dyn SetupBackend>) -> Self {
        let (status_tx, _) = watch::channel(SetupStatus::Idle);
        Self {
            device_id: device_id.into(),
            backend,
            status_tx,
            connect_asm: Mutex::default(),
            token_asm: Mutex::default(),
            long_write_bytes: Mutex::default(),
        }
    }

    pub fn subscribe_status(&self) -> watch::Receiver<SetupStatus> {
        self.status_tx.subscribe()
    }

    pub fn status(&self) -> SetupStatus {
        self.status_tx.borrow().clone()
    }

    /// Handles a GATT Read on one of the setup characteristic UUIDs.
    pub async fn read_characteristic(&self, uuid: &str) -> Result<Vec<u8>> {
        match uuid.to_ascii_lowercase().as_str() {
            CHAR_DEVICE_ID => Ok(self.device_id.as_bytes().to_vec()),
            CHAR_STATUS => Ok(self.status().as_plain().into_bytes()),
            CHAR_WIFI_LIST => {
                let nets = self.backend.scan_wifi().await?;
                Ok(serde_json::to_vec(&nets)?)
            }
            other => bail!("BLE characteristic {other} is not readable"),
        }
    }

    /// Handles a GATT Write on one of the setup characteristic UUIDs.
    pub async fn write_characteristic(&self, uuid: &str, data: &[u8]) -> Result<()> {
        match uuid.to_ascii_lowercase().as_str() {
            CHAR_LONG_WRITE_TEST => {
                *self
                    .long_write_bytes
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = data.to_vec();
                Ok(())
            }
            CHAR_CONNECT => {
                let complete = self
                    .connect_asm
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(data);
                let Some(payload_bytes) = complete else {
                    return Ok(());
                };
                let payload: ConnectPayload =
                    serde_json::from_slice(&payload_bytes).context("parse BLE connect JSON")?;
                self.status_tx.send_replace(SetupStatus::WifiConnecting);
                match self
                    .backend
                    .connect_wifi(&payload.ssid, &payload.password)
                    .await
                {
                    Ok(()) => {
                        self.status_tx.send_replace(SetupStatus::WifiConnected);
                        Ok(())
                    }
                    Err(err) => {
                        self.status_tx
                            .send_replace(SetupStatus::Error(format!("wifi:{err}")));
                        Err(err)
                    }
                }
            }
            CHAR_TOKEN => {
                let complete = self
                    .token_asm
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(data);
                let Some(payload_bytes) = complete else {
                    return Ok(());
                };
                let auth_code = match serde_json::from_slice::<TokenPayload>(&payload_bytes) {
                    Ok(p) => p.auth_code,
                    Err(_) => String::from_utf8_lossy(&payload_bytes).trim().to_owned(),
                };
                self.status_tx.send_replace(SetupStatus::Authenticating);
                match self.backend.link_account(&auth_code).await {
                    Ok(()) => {
                        self.status_tx.send_replace(SetupStatus::Configured);
                        Ok(())
                    }
                    Err(err) => {
                        self.status_tx
                            .send_replace(SetupStatus::Error(format!("auth:{err}")));
                        Err(err)
                    }
                }
            }
            other => bail!("BLE characteristic {other} is not writable"),
        }
    }

    pub fn last_long_write(&self) -> Vec<u8> {
        self.long_write_bytes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FakeBackend {
        connected: Mutex<Option<(String, String)>>,
        linked: Mutex<Option<String>>,
    }

    impl SetupBackend for FakeBackend {
        fn scan_wifi(&self) -> Pin<Box<dyn Future<Output = Result<Vec<WifiNetwork>>> + Send + '_>> {
            Box::pin(async {
                Ok(vec![WifiNetwork {
                    ssid: "HomeWiFi".into(),
                    rssi: -45,
                    secure: true,
                }])
            })
        }

        fn connect_wifi<'a>(
            &'a self,
            ssid: &'a str,
            password: &'a str,
        ) -> Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>> {
            *self.connected.lock().unwrap() = Some((ssid.to_owned(), password.to_owned()));
            Box::pin(async { Ok(()) })
        }

        fn link_account<'a>(
            &'a self,
            auth_code: &'a str,
        ) -> Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>> {
            *self.linked.lock().unwrap() = Some(auth_code.to_owned());
            Box::pin(async { Ok(()) })
        }
    }

    #[test]
    fn parses_wpa_cli_scan_results_and_deduplicates_by_best_rssi() {
        let sample = "\
bssid / frequency / signal level / flags / ssid
aa:bb:cc:dd:ee:01\t2412\t-70\t[WPA2-PSK-CCMP][ESS]\tMyHome
aa:bb:cc:dd:ee:02\t5180\t-48\t[WPA2-PSK-CCMP][ESS]\tMyHome
aa:bb:cc:dd:ee:03\t2437\t-60\t[ESS]\tOpenCafe
aa:bb:cc:dd:ee:04\t2462\t-80\t[WPA2-PSK-CCMP]\t
";
        let nets = parse_wpa_scan_results(sample);
        assert_eq!(nets.len(), 2);
        assert_eq!(nets[0].ssid, "MyHome");
        assert_eq!(nets[0].rssi, -48);
        assert!(nets[0].secure);
        assert_eq!(nets[1].ssid, "OpenCafe");
        assert!(!nets[1].secure);
    }

    #[tokio::test]
    async fn ble_setup_flow_handles_all_six_characteristics_and_split_packets() {
        let backend = Arc::new(FakeBackend {
            connected: Mutex::default(),
            linked: Mutex::default(),
        });
        let ble = BleSetupSession::new("L00TDT400B0VCB", backend.clone());

        assert_eq!(
            ble.read_characteristic(CHAR_DEVICE_ID).await.unwrap(),
            b"L00TDT400B0VCB"
        );
        assert_eq!(ble.read_characteristic(CHAR_STATUS).await.unwrap(), b"IDLE");

        let list_bytes = ble.read_characteristic(CHAR_WIFI_LIST).await.unwrap();
        let list: Vec<WifiNetwork> = serde_json::from_slice(&list_bytes).unwrap();
        assert_eq!(list[0].ssid, "HomeWiFi");

        // Long write test
        ble.write_characteristic(CHAR_LONG_WRITE_TEST, &[0xAB; 256])
            .await
            .unwrap();
        assert_eq!(ble.last_long_write().len(), 256);

        // Split JSON write to CHAR_CONNECT across two 20-byte BLE packets
        let connect_json = br#"{"ssid":"HomeWiFi","password":"secret"}"#;
        ble.write_characteristic(CHAR_CONNECT, &connect_json[..18])
            .await
            .unwrap();
        assert_eq!(ble.status(), SetupStatus::Idle);
        ble.write_characteristic(CHAR_CONNECT, &connect_json[18..])
            .await
            .unwrap();
        assert_eq!(ble.status(), SetupStatus::WifiConnected);
        assert_eq!(
            *backend.connected.lock().unwrap(),
            Some(("HomeWiFi".into(), "secret".into()))
        );

        // Token write -> CONFIGURED
        ble.write_characteristic(CHAR_TOKEN, br#"{"code":"oauth-code-77"}"#)
            .await
            .unwrap();
        assert_eq!(ble.status(), SetupStatus::Configured);
        assert_eq!(
            *backend.linked.lock().unwrap(),
            Some("oauth-code-77".into())
        );
    }
}
