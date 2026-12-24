//! Bluetooth speaker control (`S51bluetoothd` + `S52bluealsa` + AVRCP) over
//! BlueZ system D-Bus (`org.bluez.Adapter1`, `org.bluez.Device1`,
//! `org.bluez.MediaPlayer1`).
//!
//! Uses `dbus-send` on Linux so static `aarch64-unknown-linux-musl` builds need
//! no libdbus C dependency while staying 100% compatible with Station Lite's
//! stock `bluetoothd`.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

pub const DEFAULT_ADAPTER: &str = "/org/bluez/hci0";
pub const KNOWN_DEVICES_FILE: &str = "/data/quasar/data/bt_known_devices.dat";

/// Abstraction over BlueZ D-Bus calls for testability.
pub trait BluezBus: Send + Sync {
    fn set_property(&self, path: &str, iface: &str, prop: &str, typed_value: &str) -> Result<()>;
    fn call(&self, path: &str, iface: &str, method: &str, args: &[&str]) -> Result<String>;
}

/// Real BlueZ D-Bus transport invoking `/usr/bin/dbus-send --system`.
pub struct SystemDbus;

impl BluezBus for SystemDbus {
    fn set_property(&self, path: &str, iface: &str, prop: &str, typed_value: &str) -> Result<()> {
        let out = Command::new("dbus-send")
            .args([
                "--system",
                "--print-reply",
                "--dest=org.bluez",
                path,
                "org.freedesktop.DBus.Properties.Set",
                &format!("string:{iface}"),
                &format!("string:{prop}"),
                &format!("variant:{typed_value}"),
            ])
            .output()
            .context("run dbus-send Properties.Set")?;
        if !out.status.success() {
            bail!(
                "dbus-send Set {iface}.{prop}: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        Ok(())
    }

    fn call(&self, path: &str, iface: &str, method: &str, args: &[&str]) -> Result<String> {
        let mut cmd = Command::new("dbus-send");
        cmd.args([
            "--system",
            "--print-reply",
            "--dest=org.bluez",
            path,
            &format!("{iface}.{method}"),
        ]);
        cmd.args(args);
        let out = cmd
            .output()
            .with_context(|| format!("run dbus-send {iface}.{method}"))?;
        if !out.status.success() {
            bail!(
                "dbus-send {iface}.{method}: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KnownDevice {
    pub mac: String,
    pub name: String,
}

/// High-level Bluetooth A2DP sink & AVRCP controller.
pub struct BluetoothController {
    bus: Box<dyn BluezBus>,
    adapter: String,
    devices_path: PathBuf,
}

impl BluetoothController {
    pub fn speaker() -> Self {
        Self::new(Box::new(SystemDbus), DEFAULT_ADAPTER, KNOWN_DEVICES_FILE)
    }

    pub fn new(
        bus: Box<dyn BluezBus>,
        adapter: impl Into<String>,
        devices_path: impl Into<PathBuf>,
    ) -> Self {
        Self {
            bus,
            adapter: adapter.into(),
            devices_path: devices_path.into(),
        }
    }

    /// Powers the Bluetooth adapter on/off and sets visible alias (`Yandex Station Lite ...`).
    pub fn set_powered(&self, on: bool, alias: Option<&str>) -> Result<()> {
        if let Some(name) = alias {
            let _ = self.bus.set_property(
                &self.adapter,
                "org.bluez.Adapter1",
                "Alias",
                &format!("string:{name}"),
            );
        }
        self.bus.set_property(
            &self.adapter,
            "org.bluez.Adapter1",
            "Powered",
            &format!("boolean:{on}"),
        )
    }

    /// Enters or exits pairing mode (`Discoverable` + `Pairable`).
    pub fn set_pairing(&self, on: bool, timeout_secs: u32) -> Result<()> {
        self.bus.set_property(
            &self.adapter,
            "org.bluez.Adapter1",
            "DiscoverableTimeout",
            &format!("uint32:{timeout_secs}"),
        )?;
        self.bus.set_property(
            &self.adapter,
            "org.bluez.Adapter1",
            "Pairable",
            &format!("boolean:{on}"),
        )?;
        self.bus.set_property(
            &self.adapter,
            "org.bluez.Adapter1",
            "Discoverable",
            &format!("boolean:{on}"),
        )
    }

    /// Connects or disconnects a paired device by MAC (`AA:BB:CC:DD:EE:FF`).
    pub fn connect_device(&self, mac: &str, connect: bool) -> Result<()> {
        let path = self.device_path(mac);
        let method = if connect { "Connect" } else { "Disconnect" };
        self.bus.call(&path, "org.bluez.Device1", method, &[])?;
        Ok(())
    }

    /// Sends an AVRCP MediaPlayer1 command (`Play`, `Pause`, `Next`, `Previous`, `Stop`).
    pub fn avrcp(&self, mac: &str, action: &str) -> Result<()> {
        let player_path = format!("{}/player0", self.device_path(mac));
        self.bus
            .call(&player_path, "org.bluez.MediaPlayer1", action, &[])?;
        Ok(())
    }

    pub fn load_known_devices(&self) -> Vec<KnownDevice> {
        read_known(&self.devices_path)
    }

    pub fn remember_device(&self, mac: &str, name: &str) -> Result<()> {
        let mut list = read_known(&self.devices_path);
        let mac_up = mac.to_ascii_uppercase();
        if let Some(existing) = list.iter_mut().find(|d| d.mac == mac_up) {
            existing.name = name.to_owned();
        } else {
            list.push(KnownDevice {
                mac: mac_up,
                name: name.to_owned(),
            });
        }
        if let Some(parent) = self.devices_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&self.devices_path, serde_json::to_string_pretty(&list)?)?;
        Ok(())
    }

    fn device_path(&self, mac: &str) -> String {
        let norm = mac.trim().to_ascii_uppercase().replace(':', "_");
        format!("{}/dev_{norm}", self.adapter)
    }
}

fn read_known(path: &Path) -> Vec<KnownDevice> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    struct MockBus(Arc<Mutex<Vec<String>>>);

    impl BluezBus for MockBus {
        fn set_property(
            &self,
            path: &str,
            iface: &str,
            prop: &str,
            typed_value: &str,
        ) -> Result<()> {
            self.0
                .lock()
                .unwrap()
                .push(format!("SET {path} {iface}.{prop}={typed_value}"));
            Ok(())
        }

        fn call(&self, path: &str, iface: &str, method: &str, _args: &[&str]) -> Result<String> {
            self.0
                .lock()
                .unwrap()
                .push(format!("CALL {path} {iface}.{method}"));
            Ok(String::new())
        }
    }

    #[test]
    fn powers_adapter_pairs_controls_avrcp_and_persists_known_devices() {
        let dir = std::env::temp_dir().join(format!("stationd-bt-{}", uuid::Uuid::new_v4()));
        let calls = Arc::new(Mutex::new(Vec::new()));
        let bt = BluetoothController::new(
            Box::new(MockBus(calls.clone())),
            DEFAULT_ADAPTER,
            dir.join("bt_known_devices.dat"),
        );

        bt.set_powered(true, Some("Yandex Station Lite B0VCB"))
            .unwrap();
        bt.set_pairing(true, 180).unwrap();
        bt.connect_device("aa:bb:cc:dd:ee:ff", true).unwrap();
        bt.avrcp("aa:bb:cc:dd:ee:ff", "Next").unwrap();
        bt.remember_device("aa:bb:cc:dd:ee:ff", "Pixel").unwrap();

        let log = calls.lock().unwrap();
        assert!(
            log.iter()
                .any(|c| c == "SET /org/bluez/hci0 org.bluez.Adapter1.Powered=boolean:true")
        );
        assert!(
            log.iter()
                .any(|c| c == "SET /org/bluez/hci0 org.bluez.Adapter1.Discoverable=boolean:true")
        );
        assert!(
            log.iter().any(
                |c| c == "CALL /org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF org.bluez.Device1.Connect"
            )
        );
        assert!(log.iter().any(|c| c
            == "CALL /org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF/player0 org.bluez.MediaPlayer1.Next"));

        let known = bt.load_known_devices();
        assert_eq!(
            known,
            vec![KnownDevice {
                mac: "AA:BB:CC:DD:EE:FF".into(),
                name: "Pixel".into()
            }]
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}
