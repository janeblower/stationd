//! The client side of wlan0: requests to wpa_supplicant and what its
//! replies mean. Changes stay in its memory until [`Supplicant::save`];
//! [`Supplicant::revert`] reads the file back instead.

use std::net::Ipv4Addr;
use std::time::Duration;

use anyhow::{Result, bail};
use serde::Serialize;
use tokio::time::Instant;

use crate::system::{System, redact};

/// Where S40wifi points wpa_supplicant: `/bkupgrade` on older speakers.
const CONFIGS: [&str; 2] = [
    "/bkupgrade/data/wpa_supplicant.conf",
    "/data/wpa_supplicant.conf",
];
const BACKUP: &str = ".stationd.bak";
pub const WIFI_SCRIPT: &str = "/etc/init.d/S40wifi";
pub const DHCP_SCRIPT: &str = "/etc/init.d/S41dhcpcd";
/// Scans whose results are merged: one misses networks now and then,
/// most often those on channels it only listens on.
const SCANS: usize = 2;
/// How long a started wpa_supplicant may take to open its socket.
const START_WAIT: Duration = Duration::from_secs(10);
pub const POLL: Duration = Duration::from_millis(500);

/// wpa_supplicant's `STATUS`.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Status {
    pub state: String,
    pub ssid: Option<String>,
    pub id: Option<u32>,
    pub ip: Option<String>,
    pub freq: Option<u32>,
}

impl Status {
    pub fn parse(text: &str) -> Self {
        let mut status = Self::default();
        for (key, value) in text.lines().filter_map(|l| l.split_once('=')) {
            match key {
                "wpa_state" => status.state = value.to_owned(),
                "ssid" => status.ssid = Some(unescape(value)),
                "id" => status.id = value.parse().ok(),
                "ip_address" => status.ip = Some(value.to_owned()),
                "freq" => status.freq = value.parse().ok(),
                _ => {}
            }
        }
        status
    }

    pub fn associated(&self) -> bool {
        self.state == "COMPLETED"
    }

    /// Joined with an address of that network: dhcpcd makes up a 169.254
    /// one where nobody gives any.
    pub fn connected(&self) -> bool {
        let ip = self.ip.as_deref().and_then(|ip| ip.parse().ok());
        self.associated() && ip.is_some_and(|ip: Ipv4Addr| !ip.is_link_local())
    }
}

/// A network in the config, without its password.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Network {
    pub id: u32,
    pub ssid: String,
    /// Only this access point, when set.
    pub bssid: Option<String>,
    pub priority: i32,
    pub current: bool,
    pub disabled: bool,
    /// Needs a password.
    pub secured: bool,
}

/// `LIST_NETWORKS`; priorities are asked for one by one afterwards.
fn parse_networks(text: &str) -> Vec<Network> {
    text.lines()
        .skip(1)
        .filter_map(|line| {
            let mut cols = line.split('\t');
            let id = cols.next()?.parse().ok()?;
            let ssid = unescape(cols.next()?);
            let bssid = cols.next().filter(|b| *b != "any").map(str::to_owned);
            let flags = cols.next().unwrap_or_default();
            Some(Network {
                id,
                ssid,
                bssid,
                priority: 0,
                current: flags.contains("[CURRENT]"),
                disabled: flags.contains("[DISABLED]"),
                secured: true,
            })
        })
        .collect()
}

/// A network heard in a scan.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Seen {
    pub ssid: String,
    /// dBm.
    pub signal: i32,
    /// Percent, from [`quality`].
    pub quality: u8,
    pub freq: u32,
    /// Needs a password.
    pub secured: bool,
}

/// Link quality in percent from dBm: Windows' WLAN_SIGNAL_QUALITY, linear
/// from -100 dBm (0) to -50 dBm (100), the scale NetworkManager shows too.
pub fn quality(dbm: i32) -> u8 {
    // The clamp keeps the result within 0..=100.
    ((dbm.clamp(-100, -50) + 100) * 2) as u8
}

/// `SCAN_RESULTS`, the strongest of each name once, best first; hidden
/// networks left out.
fn parse_scan(text: &str) -> Vec<Seen> {
    let mut seen: Vec<Seen> = Vec::new();
    for line in text.lines().skip(1) {
        let cols: Vec<&str> = line.splitn(5, '\t').collect();
        let [_, freq, signal, flags, ssid] = cols.as_slice() else {
            continue;
        };
        let ssid = unescape(ssid);
        let (Ok(freq), Ok(signal)) = (freq.parse(), signal.parse()) else {
            continue;
        };
        if ssid.is_empty() || ssid.chars().all(|c| c == '\0') {
            continue;
        }
        let one = Seen {
            secured: ["WPA", "WEP", "SAE", "RSN"]
                .iter()
                .any(|k| flags.contains(k)),
            ssid,
            signal,
            quality: quality(signal),
            freq,
        };
        match seen.iter_mut().find(|s| s.ssid == one.ssid) {
            Some(s) if s.signal < one.signal => *s = one,
            Some(_) => {}
            None => seen.push(one),
        }
    }
    seen.sort_by_key(|s| std::cmp::Reverse(s.quality));
    seen
}

/// wpa_supplicant's printf escapes (`\xNN`, `\\`, `\"`) undone; bytes
/// that are not UTF-8 are replaced.
fn unescape(text: &str) -> String {
    let mut bytes = Vec::with_capacity(text.len());
    let mut rest = text.as_bytes();
    while let Some((&b, tail)) = rest.split_first() {
        rest = tail;
        if b != b'\\' {
            bytes.push(b);
            continue;
        }
        match rest {
            [b'x', h, l, tail @ ..] => {
                let hex = [*h, *l];
                match std::str::from_utf8(&hex)
                    .ok()
                    .and_then(|h| u8::from_str_radix(h, 16).ok())
                {
                    Some(v) => {
                        bytes.push(v);
                        rest = tail;
                    }
                    None => bytes.push(b'\\'),
                }
            }
            [c @ (b'\\' | b'"' | b'e' | b'n' | b'r' | b't'), tail @ ..] => {
                bytes.push(match c {
                    b'e' => 0x1b,
                    b'n' => b'\n',
                    b'r' => b'\r',
                    b't' => b'\t',
                    c => *c,
                });
                rest = tail;
            }
            _ => bytes.push(b'\\'),
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

pub struct Supplicant<S> {
    pub system: S,
}

impl<S: System> Supplicant<S> {
    pub async fn ok(&self, cmd: &str) -> Result<()> {
        let reply = self.system.request(cmd).await?;
        if reply.trim() != "OK" {
            bail!("{}: {}", redact(cmd), reply.trim());
        }
        Ok(())
    }

    pub async fn status(&self) -> Result<Status> {
        Ok(Status::parse(&self.system.request("STATUS").await?))
    }

    /// dBm of the network joined.
    pub async fn signal(&self) -> Option<i32> {
        let reply = self.system.request("SIGNAL_POLL").await.ok()?;
        reply
            .lines()
            .find_map(|l| l.strip_prefix("RSSI="))
            .and_then(|v| v.parse().ok())
    }

    pub async fn networks(&self) -> Result<Vec<Network>> {
        let mut networks = parse_networks(&self.system.request("LIST_NETWORKS").await?);
        for n in &mut networks {
            let priority = self.field(n.id, "priority").await?;
            let key_mgmt = self.field(n.id, "key_mgmt").await?;
            n.priority = priority.trim().parse().unwrap_or(0);
            n.secured = key_mgmt.trim() != "NONE";
        }
        Ok(networks)
    }

    async fn field(&self, id: u32, name: &str) -> Result<String> {
        self.system
            .request(&format!("GET_NETWORK {id} {name}"))
            .await
    }

    /// Scans [`SCANS`] times and merges what was heard.
    pub async fn scan(&self) -> Result<Vec<Seen>> {
        let mut heard = String::new();
        for _ in 0..SCANS {
            self.system.scan().await?;
            heard += &self.system.request("SCAN_RESULTS").await?;
            heard.push('\n');
        }
        Ok(parse_scan(&heard))
    }

    /// Saves what wpa_supplicant holds, after a copy of the file as it was.
    pub async fn save(&self) -> Result<()> {
        let found = CONFIGS
            .iter()
            .find_map(|path| Some((path, self.system.read(path)?)));
        if let Some((path, saved)) = found {
            let backup = format!("{path}{BACKUP}");
            self.system.write(&backup, &saved).await?;
        }
        self.ok("SAVE_CONFIG").await
    }

    /// Throws away what was not saved.
    pub async fn revert(&self) -> Result<()> {
        self.ok("RECONFIGURE").await
    }

    /// Whether the process is there, answering or not.
    pub async fn running(&self) -> bool {
        self.system.run(&["pidof", "wpa_supplicant"]).await.ok
    }

    /// Starts wpa_supplicant and dhcpcd as the boot does, in a session of
    /// their own: ending stationd's group must not take Wi-Fi with it.
    pub async fn start(&self) {
        let system = &self.system;
        system.act(&["setsid", WIFI_SCRIPT, "restart"]).await;
        self.restart_dhcp().await;
        if !self.started().await {
            // The script of another model may know no `restart`.
            system.act(&["setsid", WIFI_SCRIPT, "start"]).await;
            self.started().await;
        }
    }

    async fn started(&self) -> bool {
        let deadline = Instant::now() + START_WAIT;
        while self.status().await.is_err() {
            if Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(POLL).await;
        }
        true
    }

    pub async fn restart_dhcp(&self) {
        self.system.act(&["setsid", DHCP_SCRIPT, "restart"]).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake;
    use stationd_helpers::lock;

    #[test]
    fn reads_status_networks_and_scans() {
        let status = Status::parse(
            "bssid=02:00:00:00:00:01\nfreq=2447\nssid=Home\nid=0\nmode=station\n\
             wpa_state=COMPLETED\nip_address=192.168.1.191\n",
        );
        assert!(status.connected());
        assert_eq!((status.id, status.freq), (Some(0), Some(2447)));
        let networks = parse_networks(
            "network id / ssid / bssid / flags\n0\tHome\tany\t[CURRENT]\n\
             1\tHome\t02:00:00:00:00:01\t\n2\t\\xd0\\x94\\xd0\\xbe\\xd0\\xbc\tany\t[DISABLED]\n",
        );
        assert_eq!(networks.len(), 3);
        assert!(networks[0].current && networks[0].bssid.is_none());
        assert_eq!(networks[1].bssid.as_deref(), Some("02:00:00:00:00:01"));
        assert_eq!(networks[2].ssid, "Дом");
        assert!(networks[2].disabled);
        let seen = parse_scan(
            "bssid / frequency / signal level / flags / ssid\n\
             a\t2412\t-70\t[WPA2-PSK-CCMP][ESS]\tHome\n\
             b\t5180\t-40\t[WPA2-PSK-CCMP][ESS]\tHome\n\
             c\t2437\t-60\t[ESS]\tCafe\n\
             d\t2437\t-30\t[WPA2-PSK-CCMP][ESS]\t\n",
        );
        assert_eq!(seen.len(), 2, "{seen:?}");
        assert_eq!((seen[0].ssid.as_str(), seen[0].signal), ("Home", -40));
        assert_eq!((seen[0].quality, seen[1].quality), (100, 80));
        assert!(!seen[1].secured);
    }

    #[test]
    fn an_address_made_up_by_dhcpcd_is_none() {
        let with = |ip| Status::parse(&format!("wpa_state=COMPLETED\n{ip}"));
        assert!(with("ip_address=192.168.1.5").connected());
        assert!(!with("ip_address=169.254.7.8").connected());
        assert!(!with("").connected());
    }

    #[tokio::test]
    async fn a_scan_merges_what_each_round_heard() {
        let wpa = fake::wpa(&[], &[]);
        lock(&wpa.system).scans = [
            vec![("A".to_owned(), -70)],
            vec![("B".to_owned(), -60), ("A".to_owned(), -50)],
            vec![],
        ]
        .into();
        let seen = wpa.scan().await.unwrap();
        let got: Vec<(&str, i32)> = seen.iter().map(|s| (s.ssid.as_str(), s.signal)).collect();
        assert_eq!(got, [("A", -50), ("B", -60)]);
        assert_eq!(lock(&wpa.system).asked("SCAN"), SCANS);
    }

    #[test]
    fn quality_is_linear_between_the_ends() {
        assert_eq!(
            [-120, -100, -75, -67, -50, -30].map(quality),
            [0, 0, 50, 66, 100, 100]
        );
    }
}
