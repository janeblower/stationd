//! Bluetooth speaker control (`S51bluetoothd` + `S52bluealsa` + AVRCP) over
//! BlueZ system D-Bus (`org.bluez.Adapter1`, `org.bluez.Device1`,
//! `org.bluez.MediaPlayer1`).
//!
//! Runs `dbus-send` so static `aarch64-unknown-linux-musl` builds need
//! no libdbus C dependency while staying 100% compatible with Station Lite's
//! stock `bluetoothd`.

use std::process::Command;

use anyhow::{Context, Result, bail};

pub const DEFAULT_ADAPTER: &str = "/org/bluez/hci0";
/// Without it a stuck bluetoothd holds the caller for 25 s.
const REPLY_TIMEOUT: &str = "--reply-timeout=5000";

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
                REPLY_TIMEOUT,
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
            REPLY_TIMEOUT,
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectedDevice {
    pub mac: String,
    pub name: String,
    /// Its `MediaPlayer1`, if it has one.
    pub player: Option<String>,
}

/// High-level Bluetooth A2DP sink & AVRCP controller. Its calls block until
/// BlueZ answers.
pub struct BluetoothController {
    bus: Box<dyn BluezBus>,
    adapter: String,
}

impl BluetoothController {
    pub fn speaker() -> Self {
        Self::new(Box::new(SystemDbus), DEFAULT_ADAPTER)
    }

    pub fn new(bus: Box<dyn BluezBus>, adapter: impl Into<String>) -> Self {
        Self {
            bus,
            adapter: adapter.into(),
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

    /// The devices connected now.
    pub fn connected_devices(&self) -> Result<Vec<ConnectedDevice>> {
        let objects = self.bus.call(
            "/",
            "org.freedesktop.DBus.ObjectManager",
            "GetManagedObjects",
            &[],
        )?;
        Ok(parse_connected_devices(&objects))
    }

    /// Sends a MediaPlayer1 command (`Play`, `Pause`, `Next`, `Previous`,
    /// `Stop`) to the first connected device with a player; `false` if there
    /// is none.
    pub fn avrcp_active(&self, action: &str) -> Result<bool> {
        let devices = self.connected_devices()?;
        let Some(player) = devices.into_iter().find_map(|d| d.player) else {
            return Ok(false);
        };
        self.bus
            .call(&player, "org.bluez.MediaPlayer1", action, &[])?;
        Ok(true)
    }
}

/// The connected `Device1`s of a `GetManagedObjects` answer as `dbus-send
/// --print-reply` prints it, each with the `MediaPlayer1` below it.
fn parse_connected_devices(dbus_out: &str) -> Vec<ConnectedDevice> {
    #[derive(Default)]
    struct Object {
        path: String,
        mac: String,
        name: String,
        connected: bool,
        player: bool,
    }
    let mut objects: Vec<Object> = Vec::new();
    let (mut interface, mut key) = (String::new(), String::new());
    for line in dbus_out.lines().map(str::trim) {
        if let Some(path) = line.strip_prefix("object path ") {
            objects.push(Object {
                path: path.trim_matches('"').to_owned(),
                ..Object::default()
            });
            interface.clear();
            continue;
        }
        let Some(object) = objects.last_mut() else {
            continue;
        };
        if let Some(value) = line.strip_prefix("variant ") {
            let text = || {
                extract_quoted(value, "string \"")
                    .unwrap_or_default()
                    .to_owned()
            };
            match (interface.as_str(), key.as_str()) {
                ("org.bluez.Device1", "Address") => object.mac = text().to_ascii_uppercase(),
                ("org.bluez.Device1", "Name") => object.name = text(),
                ("org.bluez.Device1", "Alias") if object.name.is_empty() => object.name = text(),
                ("org.bluez.Device1", "Connected") => {
                    object.connected = value.contains("boolean true");
                }
                _ => {}
            }
            key.clear();
        } else if let Some(word) = extract_quoted(line, "string \"") {
            if word.starts_with("org.") {
                object.player |= word == "org.bluez.MediaPlayer1";
                word.clone_into(&mut interface);
            }
            word.clone_into(&mut key);
        }
    }
    objects
        .iter()
        .filter(|o| o.connected && !o.mac.is_empty())
        .map(|o| ConnectedDevice {
            mac: o.mac.clone(),
            name: if o.name.is_empty() { &o.mac } else { &o.name }.clone(),
            player: objects
                .iter()
                .find(|p| p.player && p.path.starts_with(&format!("{}/", o.path)))
                .map(|p| p.path.clone()),
        })
        .collect()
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

    struct MockBus {
        calls: Arc<Mutex<Vec<String>>>,
        objects: Option<&'static str>,
    }

    impl BluezBus for MockBus {
        fn set_property(
            &self,
            path: &str,
            iface: &str,
            prop: &str,
            typed_value: &str,
        ) -> Result<()> {
            let call = format!("SET {path} {iface}.{prop}={typed_value}");
            self.calls.lock().unwrap().push(call);
            Ok(())
        }

        fn call(&self, path: &str, iface: &str, method: &str, _args: &[&str]) -> Result<String> {
            let call = format!("CALL {path} {iface}.{method}");
            self.calls.lock().unwrap().push(call);
            Ok(self.objects.context("no bluetoothd")?.to_owned())
        }
    }

    fn controller(objects: Option<&'static str>) -> (BluetoothController, Arc<Mutex<Vec<String>>>) {
        let calls = Arc::default();
        let bus = MockBus {
            calls: Arc::clone(&calls),
            objects,
        };
        (
            BluetoothController::new(Box::new(bus), DEFAULT_ADAPTER),
            calls,
        )
    }

    const PHONE: &str = r#"
      dict entry(
         object path "/org/bluez/hci0/dev_11_22_33_44_55_66/player1"
         array [
            dict entry(
               string "org.bluez.MediaPlayer1"
               array [
                  dict entry(
                     string "Name"
                     variant                         string "Player"
                  )
               ]
            )
         ]
      )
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
                     string "Adapter"
                     variant                         object path "/org/bluez/hci0"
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

    #[test]
    fn powers_the_adapter_and_pairs() {
        let (bt, calls) = controller(Some(""));
        bt.set_powered(true, Some("Speaker")).unwrap();
        bt.set_pairing(true, 180).unwrap();
        let calls = calls.lock().unwrap();
        for want in ["Powered=boolean:true", "Discoverable=boolean:true"] {
            let want = format!("SET /org/bluez/hci0 org.bluez.Adapter1.{want}");
            assert!(calls.contains(&want), "{want}");
        }
    }

    #[test]
    fn controls_the_player_of_the_connected_device() {
        let (bt, calls) = controller(Some(PHONE));
        let player = "/org/bluez/hci0/dev_11_22_33_44_55_66/player1";
        assert_eq!(
            bt.connected_devices().unwrap(),
            [ConnectedDevice {
                mac: "11:22:33:44:55:66".into(),
                name: "My Phone".into(),
                player: Some(player.into()),
            }]
        );
        assert!(bt.avrcp_active("Next").unwrap());
        let want = format!("CALL {player} org.bluez.MediaPlayer1.Next");
        assert_eq!(calls.lock().unwrap().last(), Some(&want));
    }

    #[test]
    fn a_dead_bus_is_an_error_not_an_empty_list() {
        let (bt, _) = controller(None);
        assert!(bt.connected_devices().is_err());
        assert!(bt.avrcp_active("Next").is_err());
        let (bt, _) = controller(Some(""));
        assert!(!bt.avrcp_active("Next").unwrap());
    }
}
