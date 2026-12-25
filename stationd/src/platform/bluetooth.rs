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

    /// Queries BlueZ ObjectManager for currently connected devices.
    pub fn connected_devices(&self) -> Vec<KnownDevice> {
        let Ok(out) = self.bus.call(
            "/",
            "org.freedesktop.DBus.ObjectManager",
            "GetManagedObjects",
            &[],
        ) else {
            return Vec::new();
        };
        parse_connected_devices(&out)
    }

    /// Sends an AVRCP MediaPlayer1 command to the first currently connected device.
    pub fn avrcp_active(&self, action: &str) -> Result<bool> {
        let devices = self.connected_devices();
        let Some(dev) = devices.first() else {
            return Ok(false);
        };
        self.avrcp(&dev.mac, action)?;
        Ok(true)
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

/// Parses `dbus-send --print-reply / org.freedesktop.DBus.ObjectManager.GetManagedObjects`
/// output to extract connected `org.bluez.Device1` entries (`Address`, `Name`/`Alias`, `Connected=true`).
fn parse_connected_devices(dbus_out: &str) -> Vec<KnownDevice> {
    let mut devices = Vec::new();
    let mut in_device = false;
    let mut cur_mac = String::new();
    let mut cur_name = String::new();
    let mut cur_connected = false;
    let mut last_key = String::new();

    let flush =
        |out: &mut Vec<KnownDevice>, mac: &mut String, name: &mut String, conn: &mut bool| {
            if *conn && !mac.is_empty() {
                out.push(KnownDevice {
                    mac: mac.to_ascii_uppercase(),
                    name: if name.is_empty() {
                        mac.clone()
                    } else {
                        name.clone()
                    },
                });
            }
            mac.clear();
            name.clear();
            *conn = false;
        };

    for raw in dbus_out.lines() {
        let line = raw.trim();
        if line.starts_with("object path \"") {
            flush(
                &mut devices,
                &mut cur_mac,
                &mut cur_name,
                &mut cur_connected,
            );
            in_device = false;
            last_key.clear();
        } else if line == "string \"org.bluez.Device1\"" {
            in_device = true;
            last_key.clear();
        } else if in_device && line.starts_with("string \"org.bluez.") {
            in_device = false;
            last_key.clear();
        } else if in_device {
            if let Some(val) = extract_quoted(line, "string \"")
                && !line.starts_with("variant ")
            {
                last_key = val.to_owned();
            } else if let Some(rest) = line.strip_prefix("variant ") {
                match last_key.as_str() {
                    "Address" => {
                        if let Some(v) = extract_quoted(rest, "string \"") {
                            cur_mac = v.to_owned();
                        }
                    }
                    "Name" | "Alias" if cur_name.is_empty() => {
                        if let Some(v) = extract_quoted(rest, "string \"") {
                            cur_name = v.to_owned();
                        }
                    }
                    "Connected" => {
                        cur_connected = rest.contains("boolean true");
                    }
                    _ => {}
                }
                last_key.clear();
            }
        }
    }
    flush(
        &mut devices,
        &mut cur_mac,
        &mut cur_name,
        &mut cur_connected,
    );
    devices
}

fn extract_quoted<'a>(line: &'a str, prefix: &str) -> Option<&'a str> {
    let idx = line.find(prefix)? + prefix.len();
    let rest = &line[idx..];
    let end = rest.find('"')?;
    Some(&rest[..end])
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

        let sample_dbus = r#"
      dict entry(
         object path "/org/bluez/hci0/dev_11_22_33_44_55_66"
         array [
            dict entry(
               string "org.bluez.Device1"
               array [
                  dict entry(
                     string "Address"
                     variant                         string "11:22:33:44:55:66"
                  )
                  dict entry(
                     string "Name"
                     variant                         string "My Phone"
                  )
                  dict entry(
                     string "Connected"
                     variant                         boolean true
                  )
               ]
            )
         ]
      )
"#;
        assert_eq!(
            parse_connected_devices(sample_dbus),
            vec![KnownDevice {
                mac: "11:22:33:44:55:66".into(),
                name: "My Phone".into(),
            }]
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}
