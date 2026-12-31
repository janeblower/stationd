//! The firmware's BlueZ over D-Bus. `dbus-send` spares a static binary the
//! C library.

use std::sync::Arc;

use anyhow::{Context, Result, bail};
use stationd_core::BtMedia;
use stationd_helpers::child;

const ADAPTER: &str = "/org/bluez/hci0";
const PAIRING_SECS: u32 = 180;
/// Without it a stuck bluetoothd holds the caller for 25 s.
const REPLY_TIMEOUT: &str = "--reply-timeout=5000";

/// Sends a path, a method and its arguments; gives the printed answer.
type Bus = dyn Fn(&str, &str, &[String]) -> Result<String> + Send + Sync;

/// The speaker as a Bluetooth loudspeaker. The calls block until BlueZ
/// answers: not for async code.
#[derive(Clone)]
pub struct Bluetooth {
    name: String,
    bus: Arc<Bus>,
}

/// Current state of the local BlueZ adapter and any connected phone.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BtStatus {
    pub powered: bool,
    pub discoverable: bool,
    pub connected: bool,
    pub playing: bool,
}

impl Bluetooth {
    /// `name` is what phones see.
    pub fn new(name: &str) -> Self {
        Self {
            name: name.into(),
            bus: Arc::new(dbus_send),
        }
    }

    /// Powers the adapter and lets phones pair for three minutes, or hides it.
    pub fn enable(&self, on: bool) -> Result<()> {
        if !on {
            return self.set("Powered", "boolean:false");
        }
        // Under another name it works as well.
        let _ = self.set("Alias", &format!("string:{}", self.name));
        self.set("Powered", "boolean:true")?;
        self.set("DiscoverableTimeout", &format!("uint32:{PAIRING_SECS}"))?;
        self.set("Pairable", "boolean:true")?;
        self.set("Discoverable", "boolean:true")
    }

    /// Whether a phone is connected.
    pub fn connected(&self) -> Result<bool> {
        Ok(!self.phones()?.is_empty())
    }

    /// Queries adapter power/discoverable state and whether a phone is
    /// connected or actively streaming audio.
    pub fn status(&self) -> Result<BtStatus> {
        let method = "org.freedesktop.DBus.ObjectManager.GetManagedObjects";
        Ok(parse_status(&(self.bus)("/", method, &[])?))
    }

    /// False when no phone is there to be told.
    pub fn media(&self, m: BtMedia) -> Result<bool> {
        let Some(player) = self.phones()?.into_iter().find_map(|p| p.player) else {
            return Ok(false);
        };
        (self.bus)(&player, &format!("org.bluez.MediaPlayer1.{m:?}"), &[])?;
        Ok(true)
    }

    fn set(&self, property: &str, value: &str) -> Result<()> {
        let args = [
            "string:org.bluez.Adapter1".into(),
            format!("string:{property}"),
            format!("variant:{value}"),
        ];
        (self.bus)(ADAPTER, "org.freedesktop.DBus.Properties.Set", &args)?;
        Ok(())
    }

    fn phones(&self) -> Result<Vec<Phone>> {
        let method = "org.freedesktop.DBus.ObjectManager.GetManagedObjects";
        Ok(connected_phones(&(self.bus)("/", method, &[])?))
    }
}

fn dbus_send(path: &str, method: &str, args: &[String]) -> Result<String> {
    let out = child::command("dbus-send")
        .args(["--system", "--print-reply", REPLY_TIMEOUT])
        .args(["--dest=org.bluez", path, method])
        .args(args)
        .output()
        .context("dbus-send")?;
    if !out.status.success() {
        let why = String::from_utf8_lossy(&out.stderr);
        bail!("{method}: {}", why.trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

#[derive(Debug, PartialEq)]
struct Phone {
    path: String,
    /// The path of its `MediaPlayer1`, if it has one.
    player: Option<String>,
}

/// The connected `Device1`s of a `GetManagedObjects` answer as `dbus-send
/// --print-reply` prints it, each with the `MediaPlayer1` below it.
fn connected_phones(printed: &str) -> Vec<Phone> {
    let (mut phones, mut players) = (Vec::new(), Vec::new());
    let (mut path, mut interface, mut key) = ("", "", "");
    for line in printed.lines().map(str::trim) {
        if let Some(object) = line.strip_prefix("object path ") {
            path = object.trim_matches('"');
        } else if let Some(value) = line.strip_prefix("variant ") {
            let on = value.trim() == "boolean true";
            if (interface, key, on) == ("org.bluez.Device1", "Connected", true) {
                phones.push(path);
            }
        } else if let Some(word) = line.strip_prefix("string ") {
            key = word.trim_matches('"');
            if key.starts_with("org.") {
                interface = key;
            }
            if key == "org.bluez.MediaPlayer1" {
                players.push(path);
            }
        }
    }
    let player_of = |phone: &str| {
        let below = |p: &&&str| p.strip_prefix(phone).is_some_and(|p| p.starts_with('/'));
        players.iter().find(below).map(|p| (*p).to_owned())
    };
    phones
        .into_iter()
        .map(|path| Phone {
            path: path.to_owned(),
            player: player_of(path),
        })
        .collect()
}

fn parse_status(printed: &str) -> BtStatus {
    let mut status = BtStatus::default();
    let (mut path, mut interface, mut key) = ("", "", "");
    for line in printed.lines().map(str::trim) {
        if let Some(object) = line.strip_prefix("object path ") {
            path = object.trim_matches('"');
        } else if let Some(value) = line.strip_prefix("variant ") {
            let value = value.trim();
            match (interface, key) {
                ("org.bluez.Adapter1", "Powered") if path == ADAPTER => {
                    status.powered = value == "boolean true";
                }
                ("org.bluez.Adapter1", "Discoverable") if path == ADAPTER => {
                    status.discoverable = value == "boolean true";
                }
                ("org.bluez.Device1", "Connected") if value == "boolean true" => {
                    status.connected = true;
                }
                ("org.bluez.MediaTransport1", "State") if value == r#"string "active""# => {
                    status.playing = true;
                }
                ("org.bluez.MediaPlayer1", "Status") if value == r#"string "playing""# => {
                    status.playing = true;
                }
                _ => {}
            }
        } else if let Some(word) = line.strip_prefix("string ") {
            key = word.trim_matches('"');
            if key.starts_with("org.") {
                interface = key;
            }
        }
    }
    status
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    /// A bus that answers `objects` and keeps the calls.
    fn bluetooth(objects: Option<&'static str>) -> (Bluetooth, Arc<Mutex<Vec<String>>>) {
        let calls: Arc<Mutex<Vec<String>>> = Arc::default();
        let sent = calls.clone();
        let bus = move |path: &str, method: &str, args: &[String]| {
            let call = [&[path.to_owned(), method.to_owned()], args].concat();
            sent.lock().unwrap().push(call.join(" "));
            objects.map(str::to_owned).context("no bluetoothd")
        };
        let bluetooth = Bluetooth {
            name: "Станция".into(),
            bus: Arc::new(bus),
        };
        (bluetooth, calls)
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
        let (bt, calls) = bluetooth(Some(""));
        bt.enable(true).unwrap();
        bt.enable(false).unwrap();
        let calls = calls.lock().unwrap();
        let set = |at: usize, want: &str| {
            let start = format!(
                "{ADAPTER} org.freedesktop.DBus.Properties.Set string:org.bluez.Adapter1 string:"
            );
            assert_eq!(calls[at], start + want);
        };
        set(0, "Alias variant:string:Станция");
        set(1, "Powered variant:boolean:true");
        set(2, "DiscoverableTimeout variant:uint32:180");
        set(4, "Discoverable variant:boolean:true");
        set(5, "Powered variant:boolean:false");
        assert_eq!(calls.len(), 6);
    }

    #[test]
    fn controls_the_player_of_the_connected_phone() {
        let (bt, calls) = bluetooth(Some(PHONE));
        assert!(bt.connected().unwrap());
        assert!(bt.media(BtMedia::Next).unwrap());
        let want = "/org/bluez/hci0/dev_11_22_33_44_55_66/player1 org.bluez.MediaPlayer1.Next";
        assert_eq!(calls.lock().unwrap().last().unwrap(), want);
    }

    #[test]
    fn a_phone_that_left_is_not_connected() {
        let left = PHONE.replace("boolean true", "boolean false");
        let (bt, _) = bluetooth(Some(left.leak()));
        assert!(!bt.connected().unwrap());
        assert!(!bt.media(BtMedia::Next).unwrap());
    }

    #[test]
    fn a_dead_bus_is_an_error() {
        let (bt, _) = bluetooth(None);
        assert!(bt.connected().is_err());
        assert!(bt.media(BtMedia::Next).is_err());
        assert!(bt.enable(true).is_err());
    }

    #[test]
    fn parses_adapter_and_active_transport_status() {
        let objects = format!(
            r#"
      dict entry(
         object path "/org/bluez/hci0"
         array [
            dict entry(
               string "org.bluez.Adapter1"
               array [
                  dict entry(
                     string "Powered"
                     variant                         boolean true
                  )
                  dict entry(
                     string "Discoverable"
                     variant                         boolean false
                  )
               ]
            )
         ]
      )
      dict entry(
         object path "/org/bluez/hci0/dev_11_22_33_44_55_66/fd0"
         array [
            dict entry(
               string "org.bluez.MediaTransport1"
               array [
                  dict entry(
                     string "State"
                     variant                         string "active"
                  )
               ]
            )
         ]
      )
{PHONE}"#
        );
        let (bt, _) = bluetooth(Some(objects.leak()));
        assert_eq!(
            bt.status().unwrap(),
            BtStatus {
                powered: true,
                discoverable: false,
                connected: true,
                playing: true,
            }
        );
    }
}
