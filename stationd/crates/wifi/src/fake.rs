//! A speaker in memory: what its wpa_supplicant saved and holds, which
//! networks are on the air with which password, and the programs that move
//! wlan0 around.

use std::collections::{BTreeMap, VecDeque};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use stationd_helpers::lock;

use crate::ap::PID;
use crate::change::hex;
use crate::system::{Said, System, redact};
use crate::wpa::Supplicant;

const HOSTAPD_PID: &str = "77";
const ROUTES: &str = "wlan0\t00000000\t0101A8C0\t0003\t0\t0\t303\t00000000\t0\t0\t0\n";

pub type Fake = Arc<Mutex<State>>;

#[derive(Debug, Clone, Default)]
pub struct Net {
    pub fields: BTreeMap<String, String>,
    pub disabled: bool,
}

impl Net {
    fn get(&self, field: &str) -> &str {
        self.fields.get(field).map_or("", String::as_str)
    }

    fn ssid(&self) -> String {
        let hex = self.get("ssid");
        let bytes: Vec<u8> = (0..hex.len() / 2)
            .filter_map(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).ok())
            .collect();
        String::from_utf8_lossy(&bytes).into_owned()
    }

    fn priority(&self) -> i32 {
        self.get("priority").parse().unwrap_or(0)
    }
}

#[derive(Default)]
pub struct State {
    pub saved: BTreeMap<u32, Net>,
    pub held: BTreeMap<u32, Net>,
    next: u32,
    current: Option<u32>,
    /// The name it was joined by, whatever is edited since.
    joined: String,
    /// Name and quoted password of each network on the air.
    air: Vec<(String, String)>,
    /// Name and dBm of what each next scan hears in place of `air`.
    pub scans: VecDeque<Vec<(String, i32)>>,
    /// The scan heard so far, once `scans` was taken from.
    heard: Option<Vec<(String, i32)>>,
    pub requests: Vec<String>,
    /// The programs run that change something.
    pub runs: Vec<String>,
    pub probed: Vec<SocketAddr>,
    pub files: BTreeMap<String, String>,
    pub region: String,
    pub stopped: bool,
    pub gateway_dead: bool,
    /// wpa_supplicant ends as soon as it is started.
    pub start_fails: bool,
    pub hostapd_works: bool,
    /// hostapd starts, but wlan0 does not become an access point.
    pub no_ap_mode: bool,
    hostapd: bool,
}

impl State {
    pub fn asked(&self, cmd: &str) -> usize {
        self.requests
            .iter()
            .filter(|r| r.split(' ').next() == Some(cmd))
            .count()
    }

    pub fn ran(&self, line: &str) -> usize {
        self.runs.iter().filter(|r| r.contains(line)).count()
    }

    /// The name of the network joined.
    pub fn here(&self) -> Option<&str> {
        self.current.map(|_| self.joined.as_str())
    }

    pub fn set_air(&mut self, air: &[(&str, &str)]) {
        self.air = air
            .iter()
            .map(|(s, p)| ((*s).to_owned(), format!("\"{p}\"")))
            .collect();
    }

    fn joins(&self, net: &Net) -> bool {
        self.air
            .iter()
            .any(|(ssid, psk)| *ssid == net.ssid() && *psk == net.get("psk"))
    }

    /// wpa_supplicant's pick: the network joined while it is there, else
    /// the enabled one of the highest priority on the air.
    fn settle(&mut self) {
        let enabled = |id| self.held.get(id).is_some_and(|n| !n.disabled);
        let there = self.air.iter().any(|(ssid, _)| *ssid == self.joined);
        if self.current.as_ref().is_some_and(enabled) && there {
            return;
        }
        self.current = self
            .held
            .iter()
            .filter(|(_, n)| !n.disabled && self.joins(n))
            .max_by_key(|(_, n)| n.priority())
            .map(|(id, _)| *id);
        if let Some(id) = self.current {
            self.joined = self.held[&id].ssid();
        }
    }

    fn run(&mut self, argv: &[&str]) -> Said {
        let argv = match argv {
            [_, "--library-path", _, _, rest @ ..] => &[&["hostapd"], rest].concat()[..],
            _ => argv,
        };
        let said = |ok: bool, text: &str| Said {
            ok,
            text: text.to_owned(),
        };
        match argv {
            ["pidof", _] => return said(!self.stopped, ""),
            ["hostapd", "-v"] if self.hostapd_works => return said(false, "hostapd v2.10\n"),
            ["hostapd", "-v"] => return said(false, "not found"),
            ["iw", "dev", ..] if self.hostapd && !self.no_ap_mode => {
                return said(true, "\ttype AP\n");
            }
            ["iw", "dev", ..] => return said(true, "\ttype managed\n"),
            ["iw", "reg", "get"] => {
                let text = format!(
                    "global\ncountry {}: DFS-UNSET\n\t(2402 - 2482 @ 40), (N/A, 20), (N/A)\n",
                    self.region
                );
                return said(true, &text);
            }
            _ => self.runs.push(argv.join(" ")),
        }
        match argv {
            ["hostapd", ..] => {
                self.hostapd = self.stopped;
                return said(self.hostapd, "");
            }
            ["iw", "reg", "set", country] => self.region = (*country).to_owned(),
            ["kill", HOSTAPD_PID] => self.hostapd = false,
            ["setsid", "/etc/init.d/S40wifi", _] if !self.hostapd && !self.start_fails => {
                self.stopped = false;
                self.reply("RECONFIGURE");
            }
            _ => {}
        }
        said(true, "")
    }

    fn status(&mut self) -> String {
        self.settle();
        let Some(id) = self.current else {
            return "wpa_state=SCANNING\n".to_owned();
        };
        format!(
            "wpa_state=COMPLETED\nmode=station\nid={id}\nssid={}\nfreq=2437\n\
             ip_address=192.168.1.5\n",
            self.joined
        )
    }

    fn list(&self) -> String {
        let mut out = "network id / ssid / bssid / flags\n".to_owned();
        for (id, n) in &self.held {
            let current = if self.current == Some(*id) {
                "[CURRENT]"
            } else {
                ""
            };
            let disabled = if n.disabled { "[DISABLED]" } else { "" };
            out += &format!("{id}\t{}\tany\t{current}{disabled}\n", n.ssid());
        }
        out
    }

    fn scan_results(&self) -> String {
        let heard = self.heard.clone().unwrap_or_else(|| {
            let air = self.air.iter();
            air.map(|(ssid, _)| (ssid.clone(), -50)).collect()
        });
        let mut out = "bssid / frequency / signal level / flags / ssid\n".to_owned();
        for (ssid, dbm) in heard {
            out += &format!("00:11:22:33:44:55\t2412\t{dbm}\t[WPA2-PSK-CCMP]\t{ssid}\n");
        }
        out
    }

    fn reply(&mut self, cmd: &str) -> String {
        let words: Vec<&str> = cmd.splitn(4, ' ').collect();
        let id = words
            .get(1)
            .and_then(|w| w.parse().ok())
            .unwrap_or(u32::MAX);
        match words[0] {
            "STATUS" => return self.status(),
            "LIST_NETWORKS" => return self.list(),
            "SCAN_RESULTS" => return self.scan_results(),
            "SIGNAL_POLL" => return "RSSI=-50\n".to_owned(),
            "GET_NETWORK" => {
                let net = self.held.get(&id);
                return net.map_or("FAIL".into(), |n| n.get(words[2]).to_owned());
            }
            "ADD_NETWORK" => {
                let new = Net {
                    disabled: true,
                    ..Net::default()
                };
                self.held.insert(self.next, new);
                self.next += 1;
                return (self.next - 1).to_string();
            }
            _ => {}
        }
        let done = match words[0] {
            "SET_NETWORK" => self.held.get_mut(&id).map(|n| {
                n.fields.insert(words[2].into(), words[3].into());
            }),
            "ENABLE_NETWORK" => self.held.get_mut(&id).map(|n| n.disabled = false),
            "DISABLE_NETWORK" => self.held.get_mut(&id).map(|n| n.disabled = true),
            "REMOVE_NETWORK" => self.held.remove(&id).map(drop),
            // The network joined stays joined, as it was.
            "SELECT_NETWORK" => self.held.contains_key(&id).then(|| {
                for (other, n) in &mut self.held {
                    n.disabled = *other != id;
                }
            }),
            "SAVE_CONFIG" => {
                self.saved = self.held.clone();
                Some(())
            }
            "RECONFIGURE" => {
                self.held = self.saved.clone();
                self.next = self.held.keys().max().map_or(0, |m| m + 1);
                self.current = None;
                Some(())
            }
            "TERMINATE" => {
                self.stopped = true;
                self.current = None;
                Some(())
            }
            "SCAN" => {
                self.heard = self.scans.pop_front().or(self.heard.take());
                Some(())
            }
            "REASSOCIATE" => Some(()),
            _ => None,
        };
        if !self.stopped {
            self.settle();
        }
        if done.is_some() { "OK" } else { "FAIL" }.to_owned()
    }
}

/// Starts with `known` saved, each with its password, and `air`.
pub fn wpa(known: &[(&str, &str)], air: &[(&str, &str)]) -> Supplicant<Fake> {
    let mut state = State {
        region: "00".into(),
        hostapd_works: true,
        next: known.len() as u32,
        ..State::default()
    };
    for (id, (ssid, psk)) in known.iter().enumerate() {
        let mut net = Net::default();
        net.fields.insert("ssid".into(), hex(ssid.as_bytes()));
        net.fields.insert("psk".into(), format!("\"{psk}\""));
        state.saved.insert(id as u32, net);
    }
    state.set_air(air);
    state.held = state.saved.clone();
    state.settle();
    Supplicant {
        system: Arc::new(Mutex::new(state)),
    }
}

impl System for Fake {
    async fn request(&self, cmd: &str) -> anyhow::Result<String> {
        let mut state = lock(self);
        state.requests.push(redact(cmd));
        anyhow::ensure!(!state.stopped, "no wpa_supplicant");
        Ok(state.reply(cmd))
    }

    async fn scan(&self) -> anyhow::Result<()> {
        self.request("SCAN").await.map(drop)
    }

    async fn run(&self, argv: &[&str]) -> Said {
        lock(self).run(argv)
    }

    async fn answers(&self, to: SocketAddr) -> bool {
        let mut state = lock(self);
        state.probed.push(to);
        !state.gateway_dead
    }

    fn read(&self, path: &str) -> Option<Vec<u8>> {
        let state = lock(self);
        let text = match path {
            "/proc/net/route" if state.current.is_some() => Some(ROUTES),
            PID if state.hostapd => Some(HOSTAPD_PID),
            "/proc/77/cmdline" if state.hostapd => Some("ld-linux\0hostapd\0"),
            _ => state.files.get(path).map(String::as_str),
        };
        text.map(|t| t.as_bytes().to_vec())
    }

    async fn write(&self, path: &str, data: &[u8]) -> anyhow::Result<()> {
        let text = String::from_utf8(data.to_vec())?;
        lock(self).files.insert(path.into(), text);
        Ok(())
    }

    fn remove(&self, path: &str) {
        lock(self).files.remove(path);
    }
}
