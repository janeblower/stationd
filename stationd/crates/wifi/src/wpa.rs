//! wpa_supplicant through its control socket, as `wpa_cli` talks to it but
//! without a shell, and without a password among a process's arguments.
//! Changes stay in wpa_supplicant's memory until [`Supplicant::keep`]
//! saves them; [`Supplicant::revert`] reads the file back instead.
//!
//! The speaker's wpa_supplicant is built without AP mode («AP mode support
//! not included in the build»), and the driver runs one interface at a
//! time: the setup network is hostapd from Debian (deploy/fetch-hostapd.sh)
//! on wlan0 while wpa_supplicant is stopped.

use std::collections::BTreeSet;
use std::future::Future;
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

use anyhow::{Context, bail};
use serde::{Deserialize, Serialize};

use stationd_helpers::journal::log;

/// `ctrl_interface` of the speaker's wpa_supplicant.conf.
pub const CTRL: &str = "/var/run/wpa_supplicant/wlan0";
/// Where S40wifi points wpa_supplicant: `/bkupgrade` on older speakers.
const CONFIGS: [&str; 2] = [
    "/bkupgrade/data/wpa_supplicant.conf",
    "/data/wpa_supplicant.conf",
];
const BACKUP: &str = ".stationd.bak";
/// The longest a scan may take: a passive one over every 5 GHz channel.
const SCAN_WAIT: Duration = Duration::from_secs(10);
/// Scans whose results are merged: one misses networks now and then,
/// most often those on channels it only listens on.
const SCANS: usize = 2;
/// How long a started wpa_supplicant may take to open its socket.
const WPA_WAIT: Duration = Duration::from_secs(10);
const WPA_POLL: Duration = Duration::from_millis(500);
const IFACE: &str = "wlan0";
/// hostapd runs on the glibc of fetch-lib64.sh.
const LOADER: &str = "/data/opt/stationd/lib64/ld-linux-aarch64.so.1";
const HOSTAPD_LIBS: &str = "/data/opt/stationd/hostapd:/data/opt/stationd/lib64";
const HOSTAPD: &str = "/data/opt/stationd/hostapd/hostapd";
const HOSTAPD_CONF: &str = "/tmp/stationd-hostapd.conf";
const HOSTAPD_PID: &str = "/tmp/stationd-hostapd.pid";
/// As S40wifi starts it.
const WPA_SUPPLICANT: &str = "/usr/sbin/wpa_supplicant";
const WPA_PID: &str = "/var/run/wpa_supplicant.pid";
const SECRET_FIELDS: [&str; 4] = ["psk", "sae_password", "password", "wep_key0"];
const PRIORITY_RANGE: std::ops::RangeInclusive<i32> = -100_000..=100_000;
/// A WPA passphrase: 8 to 63 printable ASCII characters.
const PASSPHRASE: std::ops::RangeInclusive<usize> = 8..=63;
const SSID_MAX: usize = 32;

/// What the speaker reaches wpa_supplicant and the shell through.
pub trait System: Send + Sync + 'static {
    /// One control socket request and its reply.
    fn request(&self, cmd: &str) -> impl Future<Output = anyhow::Result<String>> + Send;
    /// Asks for a scan and waits until it ends, at most [`SCAN_WAIT`].
    fn scan(&self) -> impl Future<Output = anyhow::Result<()>> + Send;
    /// Runs a command and logs it; its output if it succeeded.
    fn run(&self, argv: &[&str]) -> impl Future<Output = Option<String>> + Send;
    /// Writes a file only root may read.
    fn write_private(&self, path: &str, text: &str) -> anyhow::Result<()>;
}

/// The speaker's own wpa_supplicant and shell.
pub struct Speaker;

impl System for Speaker {
    async fn request(&self, cmd: &str) -> anyhow::Result<String> {
        socket::request(cmd)
            .await
            .with_context(|| format!("wpa_supplicant {}", redact(cmd)))
    }

    async fn scan(&self) -> anyhow::Result<()> {
        socket::scan(SCAN_WAIT).await.context("wpa_supplicant SCAN")
    }

    async fn run(&self, argv: &[&str]) -> Option<String> {
        let line = argv.join(" ");
        match tokio::process::Command::new(argv[0])
            .args(&argv[1..])
            .output()
            .await
        {
            Ok(out) if out.status.success() => {
                log(format_args!("wifi: {line}"));
                Some(String::from_utf8_lossy(&out.stdout).into_owned())
            }
            Ok(out) => {
                let said = String::from_utf8_lossy(&out.stdout);
                let said = said.lines().last().unwrap_or_default();
                log(format_args!("wifi: {line}: {}: {said}", out.status));
                None
            }
            Err(err) => {
                log(format_args!("wifi: {line}: {err}"));
                None
            }
        }
    }

    fn write_private(&self, path: &str, text: &str) -> anyhow::Result<()> {
        use std::io::Write;
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options.open(path).with_context(|| path.to_owned())?;
        file.write_all(text.as_bytes())
            .with_context(|| path.to_owned())
    }
}

#[cfg(unix)]
mod socket {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    use anyhow::Context;
    use tokio::net::UnixDatagram;

    const TIMEOUT: Duration = Duration::from_secs(10);
    /// SCAN_RESULTS of a crowded block of flats.
    const REPLY_MAX: usize = 64 * 1024;

    struct Bound(std::path::PathBuf);

    impl Drop for Bound {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    /// A socket of its own: wpa_supplicant answers to the address the
    /// request came from.
    fn open() -> anyhow::Result<(UnixDatagram, Bound)> {
        static N: AtomicU64 = AtomicU64::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("stationd-wpa-{}-{n}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let sock = UnixDatagram::bind(&path)?;
        let bound = Bound(path);
        sock.connect(super::CTRL)?;
        Ok((sock, bound))
    }

    async fn recv(sock: &UnixDatagram, wait: Duration) -> anyhow::Result<String> {
        let mut reply = vec![0; REPLY_MAX];
        let n = tokio::time::timeout(wait, sock.recv(&mut reply))
            .await
            .context("no reply")??;
        reply.truncate(n);
        Ok(String::from_utf8_lossy(&reply).into_owned())
    }

    pub async fn request(cmd: &str) -> anyhow::Result<String> {
        let (sock, _bound) = open()?;
        sock.send(cmd.as_bytes()).await?;
        recv(&sock, TIMEOUT).await
    }

    /// SCAN on an attached socket, then its events until the results are
    /// in or `wait` is up; FAIL-BUSY is a scan already under way, as good.
    pub async fn scan(wait: Duration) -> anyhow::Result<()> {
        let (sock, _bound) = open()?;
        sock.send(b"ATTACH").await?;
        let reply = recv(&sock, TIMEOUT).await?;
        anyhow::ensure!(reply.trim() == "OK", "ATTACH: {}", reply.trim());
        sock.send(b"SCAN").await?;
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            let Ok(said) = recv(&sock, left).await else {
                break;
            };
            if super::scan_ended(&said)? {
                break;
            }
        }
        let _ = sock.send(b"DETACH").await;
        Ok(())
    }
}

#[cfg(not(unix))]
mod socket {
    pub async fn request(_: &str) -> anyhow::Result<String> {
        anyhow::bail!("no wpa_supplicant here")
    }

    pub async fn scan(_: std::time::Duration) -> anyhow::Result<()> {
        anyhow::bail!("no wpa_supplicant here")
    }
}

/// Whether a message on an attached socket ends the scan asked for; a
/// refused SCAN is an error.
#[cfg_attr(not(unix), allow(dead_code))]
fn scan_ended(said: &str) -> anyhow::Result<bool> {
    let said = said.trim();
    if said.starts_with("FAIL") && said != "FAIL-BUSY" {
        bail!("SCAN: {said}");
    }
    Ok(said.contains("CTRL-EVENT-SCAN-RESULTS") || said.contains("CTRL-EVENT-SCAN-FAILED"))
}

/// `cmd` fit for the log: a password set is shown as `***`.
pub fn redact(cmd: &str) -> String {
    let words: Vec<&str> = cmd.splitn(4, ' ').collect();
    match words.as_slice() {
        ["SET_NETWORK", id, field, _] if SECRET_FIELDS.contains(field) => {
            format!("SET_NETWORK {id} {field} ***")
        }
        _ => cmd.to_owned(),
    }
}

/// wpa_supplicant's `STATUS`.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Status {
    pub state: String,
    pub mode: String,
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
                "mode" => status.mode = value.to_owned(),
                "ssid" => status.ssid = Some(unescape(value)),
                "id" => status.id = value.parse().ok(),
                "ip_address" => status.ip = Some(value.to_owned()),
                "freq" => status.freq = value.parse().ok(),
                _ => {}
            }
        }
        status
    }

    /// Joined to a network as a client.
    pub fn associated(&self) -> bool {
        self.state == "COMPLETED" && self.mode != "AP"
    }

    /// Joined with an address: what a switch waits for.
    pub fn connected(&self) -> bool {
        self.associated() && self.ip.is_some()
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
pub fn parse_scan(text: &str) -> Vec<Seen> {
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

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// A change asked for in the panel or on the setup page.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Change {
    /// Adds a network, or changes the one `id`; without `id` a network of
    /// the same name is changed rather than added twice. A password left
    /// out stays as it was; an empty one on a new network makes it open.
    Save {
        #[serde(default)]
        id: Option<u32>,
        ssid: String,
        #[serde(default)]
        password: Option<String>,
        #[serde(default)]
        priority: Option<i32>,
        /// Switch to it now, and take it all back if that fails.
        #[serde(default)]
        connect: bool,
    },
    Remove {
        id: u32,
    },
    Connect {
        id: u32,
    },
}

impl Change {
    /// Refuses what wpa_supplicant would refuse, or what would break the
    /// line a request is.
    pub fn check(&self) -> Result<(), String> {
        let Self::Save {
            ssid,
            password,
            priority,
            ..
        } = self
        else {
            return Ok(());
        };
        if ssid.is_empty() || ssid.len() > SSID_MAX {
            return Err(format!("имя сети — от 1 до {SSID_MAX} байт"));
        }
        if let Some(p) = password
            && !p.is_empty()
            && !(PASSPHRASE.contains(&p.len()) && p.bytes().all(|b| (0x20..0x7f).contains(&b)))
        {
            return Err("пароль — от 8 до 63 латинских букв, цифр и знаков".into());
        }
        if priority.is_some_and(|p| !PRIORITY_RANGE.contains(&p)) {
            return Err("приоритет вне пределов".into());
        }
        Ok(())
    }

    /// The network's name, for messages.
    pub fn ssid(&self) -> Option<&str> {
        match self {
            Self::Save { ssid, .. } => Some(ssid),
            _ => None,
        }
    }
}

/// What a change must be tried for before it is saved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trial {
    /// Nothing to wait for: saved at once.
    None,
    /// Any known network.
    Any,
    Network(u32),
}

/// The setup network the speaker starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ap {
    pub ssid: String,
    pub password: String,
    /// With its prefix, as `ip addr add` takes it.
    pub address: String,
}

/// wpa_supplicant and what goes with a switch: dhcpcd and the address.
pub struct Supplicant<S> {
    pub system: S,
    /// The networks a trial disabled with SELECT_NETWORK, to be enabled
    /// again before the config is saved.
    selected_away: Mutex<BTreeSet<u32>>,
}

impl<S: System> Supplicant<S> {
    pub fn new(system: S) -> Self {
        Self {
            system,
            selected_away: Mutex::default(),
        }
    }

    async fn ok(&self, cmd: &str) -> anyhow::Result<()> {
        let reply = self.system.request(cmd).await?;
        if reply.trim() != "OK" {
            bail!("{}: {}", redact(cmd), reply.trim());
        }
        Ok(())
    }

    pub async fn status(&self) -> anyhow::Result<Status> {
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

    pub async fn networks(&self) -> anyhow::Result<Vec<Network>> {
        let mut networks = parse_networks(&self.system.request("LIST_NETWORKS").await?);
        for n in &mut networks {
            let reply = self
                .system
                .request(&format!("GET_NETWORK {} priority", n.id))
                .await?;
            n.priority = reply.trim().parse().unwrap_or(0);
            let reply = self
                .system
                .request(&format!("GET_NETWORK {} key_mgmt", n.id))
                .await?;
            n.secured = reply.trim() != "NONE";
        }
        Ok(networks)
    }

    /// Scans [`SCANS`] times and merges what was heard.
    pub async fn scan(&self) -> anyhow::Result<Vec<Seen>> {
        let mut heard = String::new();
        for _ in 0..SCANS {
            self.system.scan().await?;
            heard += &self.system.request("SCAN_RESULTS").await?;
            heard.push('\n');
        }
        Ok(parse_scan(&heard))
    }

    async fn set(&self, id: u32, field: &str, value: &str) -> anyhow::Result<()> {
        self.ok(&format!("SET_NETWORK {id} {field} {value}")).await
    }

    async fn set_password(&self, id: u32, password: &str) -> anyhow::Result<()> {
        if password.is_empty() {
            return self.set(id, "key_mgmt", "NONE").await;
        }
        // As the stock setup saved them: WPA2 and WPA3 alike.
        self.set(id, "psk", &format!("\"{password}\"")).await?;
        self.set(id, "key_mgmt", "WPA-PSK SAE").await?;
        self.set(id, "ieee80211w", "1").await
    }

    /// Makes `change` in wpa_supplicant's memory and says what to wait for.
    pub async fn apply(&self, change: &Change) -> anyhow::Result<Trial> {
        change.check().map_err(anyhow::Error::msg)?;
        let networks = self.networks().await?;
        let current = networks.iter().find(|n| n.current).map(|n| n.id);
        match change {
            Change::Save {
                id,
                ssid,
                password,
                priority,
                connect,
            } => {
                let same = id.or_else(|| {
                    networks
                        .iter()
                        .find(|n| n.ssid == *ssid && n.bssid.is_none())
                        .map(|n| n.id)
                });
                let id = match same {
                    Some(id) => {
                        if !networks.iter().any(|n| n.id == id) {
                            bail!("нет сети {id}");
                        }
                        id
                    }
                    None => {
                        let reply = self.system.request("ADD_NETWORK").await?;
                        let id = reply.trim().parse().context("ADD_NETWORK")?;
                        self.set_password(id, password.as_deref().unwrap_or(""))
                            .await?;
                        id
                    }
                };
                self.set(id, "ssid", &hex(ssid.as_bytes())).await?;
                if same.is_some()
                    && let Some(password) = password
                {
                    self.set_password(id, password).await?;
                }
                // A new network goes first unless told otherwise.
                let top = networks.iter().map(|n| n.priority).max().unwrap_or(0);
                let priority = priority.or(same.is_none().then_some(top.saturating_add(1)));
                if let Some(priority) = priority {
                    self.set(id, "priority", &priority.to_string()).await?;
                }
                self.ok(&format!("ENABLE_NETWORK {id} no-connect")).await?;
                if *connect {
                    self.select(id, &networks).await?;
                    return Ok(Trial::Network(id));
                }
                Ok(Trial::None)
            }
            Change::Remove { id } => {
                self.ok(&format!("REMOVE_NETWORK {id}")).await?;
                Ok(if current == Some(*id) {
                    Trial::Any
                } else {
                    Trial::None
                })
            }
            Change::Connect { id } => {
                self.select(*id, &networks).await?;
                Ok(Trial::Network(*id))
            }
        }
    }

    async fn select(&self, id: u32, networks: &[Network]) -> anyhow::Result<()> {
        self.ok(&format!("SELECT_NETWORK {id}")).await?;
        let mut away = self
            .selected_away
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        away.extend(
            networks
                .iter()
                .filter(|n| n.id != id && !n.disabled)
                .map(|n| n.id),
        );
        Ok(())
    }

    /// Saves what wpa_supplicant holds, after a copy of the file as it was.
    pub async fn keep(&self) -> anyhow::Result<()> {
        let away = std::mem::take(
            &mut *self
                .selected_away
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        for id in away {
            // Removed since: nothing to enable.
            let _ = self.ok(&format!("ENABLE_NETWORK {id} no-connect")).await;
        }
        if let Some(path) = CONFIGS.iter().map(Path::new).find(|p| p.exists()) {
            let backup = path.with_file_name(format!(
                "{}{BACKUP}",
                path.file_name().unwrap_or_default().to_string_lossy()
            ));
            std::fs::copy(path, &backup).with_context(|| format!("{}", backup.display()))?;
        }
        self.ok("SAVE_CONFIG").await
    }

    /// Throws away what was not saved, the setup network with it.
    pub async fn revert(&self) -> anyhow::Result<()> {
        self.selected_away
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
        self.ok("RECONFIGURE").await
    }

    /// Turns wlan0 into the setup network at `ap.address`: wpa_supplicant
    /// stops and hostapd takes the interface. [`Supplicant::ap_down`]
    /// undoes it all.
    pub async fn ap_up(&self, ap: &Ap) -> anyhow::Result<()> {
        if self.system.run(&["test", "-x", HOSTAPD]).await.is_none() {
            bail!("нет {HOSTAPD}: поставьте его deploy/fetch-hostapd.sh");
        }
        let started = self.start_ap(ap).await;
        if started.is_err() {
            self.ap_down().await;
        }
        started
    }

    async fn start_ap(&self, ap: &Ap) -> anyhow::Result<()> {
        // It would ask for an address on the network the speaker now is.
        self.system.run(&["/etc/init.d/S41dhcpcd", "stop"]).await;
        self.system.write_private(HOSTAPD_CONF, &hostapd_conf(ap))?;
        self.ok("TERMINATE").await?;
        self.system
            .run(&["ip", "addr", "flush", "dev", IFACE])
            .await;
        // -B returns once the interface is set up, or fails.
        let started = self
            .system
            .run(&[
                LOADER,
                "--library-path",
                HOSTAPD_LIBS,
                HOSTAPD,
                "-B",
                "-P",
                HOSTAPD_PID,
                HOSTAPD_CONF,
            ])
            .await;
        if started.is_none() {
            bail!("hostapd не запустился ({HOSTAPD})");
        }
        self.system
            .run(&["ip", "addr", "add", &ap.address, "dev", IFACE])
            .await;
        let info = self.system.run(&["iw", "dev", IFACE, "info"]).await;
        if !info.is_some_and(|i| i.lines().any(|l| l.trim() == "type AP")) {
            bail!("wlan0 не стал точкой доступа");
        }
        Ok(())
    }

    /// Whether hostapd of [`Supplicant::ap_up`] still runs: a stationd
    /// that stopped with the setup network up leaves it so.
    pub async fn ap_left(&self) -> bool {
        self.system
            .run(&["start-stop-daemon", "-K", "-t", "-p", HOSTAPD_PID])
            .await
            .is_some()
    }

    /// Back to a client of the saved networks.
    pub async fn ap_down(&self) {
        self.system
            .run(&["start-stop-daemon", "-K", "-p", HOSTAPD_PID])
            .await;
        self.system
            .run(&["ip", "addr", "flush", "dev", IFACE])
            .await;
        let config = CONFIGS
            .iter()
            .find(|p| Path::new(p).parent().is_some_and(Path::exists))
            .unwrap_or(&CONFIGS[1]);
        let config = format!("-c{config}");
        if self.status().await.is_err() {
            self.system
                .run(&[
                    "start-stop-daemon",
                    "-S",
                    "-x",
                    WPA_SUPPLICANT,
                    "--",
                    "-sd",
                    "-B",
                    "-Dnl80211",
                    "-iwlan0",
                    &config,
                    "-P",
                    WPA_PID,
                ])
                .await;
        } else if let Err(err) = self.revert().await {
            log(format_args!("wifi: {err:#}"));
        }
        self.selected_away
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
        let deadline = tokio::time::Instant::now() + WPA_WAIT;
        while self.status().await.is_err() && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(WPA_POLL).await;
        }
        self.system.run(&["/etc/init.d/S41dhcpcd", "start"]).await;
    }

    /// Networks known.
    pub async fn known(&self) -> usize {
        self.system
            .request("LIST_NETWORKS")
            .await
            .map_or(0, |r| parse_networks(&r).len())
    }
}

/// WPA2 on channel 6, allowed everywhere.
fn hostapd_conf(ap: &Ap) -> String {
    format!(
        "interface={IFACE}\ndriver=nl80211\nssid={}\nhw_mode=g\nchannel=6\n\
         wpa=2\nwpa_key_mgmt=WPA-PSK\nrsn_pairwise=CCMP\nwpa_passphrase={}\n",
        ap.ssid, ap.password
    )
}

#[cfg(test)]
pub mod fake {
    //! A wpa_supplicant in memory: what it saved, what it holds, and which
    //! networks are on the air with which password.

    use std::collections::BTreeMap;
    use std::sync::Mutex;

    use super::System;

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
        pub next: u32,
        pub current: Option<u32>,
        /// Name and quoted password of each network on the air.
        pub air: Vec<(String, String)>,
        /// Name and dBm of what each next scan hears in place of `air`.
        pub scans: std::collections::VecDeque<Vec<(String, i32)>>,
        /// The scan heard so far, once `scans` was taken from.
        pub heard: Option<Vec<(String, i32)>>,
        pub requests: Vec<String>,
        pub runs: Vec<String>,
        /// wpa_supplicant was told to TERMINATE and not started again.
        pub stopped: bool,
        pub hostapd: bool,
    }

    impl State {
        fn joins(&self, net: &Net) -> bool {
            net.get("mode") == "2"
                || self
                    .air
                    .iter()
                    .any(|(ssid, psk)| *ssid == net.ssid() && *psk == net.get("psk"))
        }

        /// wpa_supplicant's pick: the current network while it still
        /// works, else the enabled one of the highest priority on the air.
        fn settle(&mut self) {
            if let Some(id) = self.current
                && self
                    .held
                    .get(&id)
                    .is_some_and(|n| !n.disabled && self.joins(n))
            {
                return;
            }
            self.current = self
                .held
                .iter()
                .filter(|(_, n)| !n.disabled && self.joins(n))
                .max_by_key(|(_, n)| n.priority())
                .map(|(id, _)| *id);
        }

        fn run(&mut self, argv: &[&str]) -> Option<String> {
            self.runs.push(argv.join(" "));
            match argv {
                [_, "--library-path", ..] => self.hostapd = self.stopped,
                ["iw", ..] => return self.hostapd.then(|| "\ttype AP\n".to_owned()),
                ["start-stop-daemon", "-K", "-t", ..] => return self.hostapd.then(String::new),
                ["start-stop-daemon", "-K", ..] => self.hostapd = false,
                ["start-stop-daemon", "-S", ..] => {
                    self.stopped = false;
                    self.reply("RECONFIGURE");
                }
                _ => {}
            }
            Some(String::new())
        }

        fn reply(&mut self, cmd: &str) -> String {
            let words: Vec<&str> = cmd.splitn(4, ' ').collect();
            let id = |i: usize| words.get(i).and_then(|w| w.parse::<u32>().ok());
            let ok = |done: bool| if done { "OK" } else { "FAIL" }.to_owned();
            if words[0] == "STATUS" {
                self.settle();
            }
            match words[0] {
                "STATUS" => match self.current.and_then(|id| Some((id, self.held.get(&id)?))) {
                    Some((id, net)) if net.get("mode") == "2" => {
                        format!(
                            "wpa_state=COMPLETED\nmode=AP\nid={id}\nssid={}\n",
                            net.ssid()
                        )
                    }
                    Some((id, net)) => format!(
                        "wpa_state=COMPLETED\nmode=station\nid={id}\nssid={}\nip_address=192.168.1.5\n",
                        net.ssid()
                    ),
                    None => "wpa_state=SCANNING\n".to_owned(),
                },
                "LIST_NETWORKS" => {
                    let mut out = "network id / ssid / bssid / flags\n".to_owned();
                    for (id, n) in &self.held {
                        let mut flags = String::new();
                        if self.current == Some(*id) {
                            flags.push_str("[CURRENT]");
                        }
                        if n.disabled {
                            flags.push_str("[DISABLED]");
                        }
                        out.push_str(&format!("{id}\t{}\tany\t{flags}\n", n.ssid()));
                    }
                    out
                }
                "GET_NETWORK" => self
                    .held
                    .get(&id(1).unwrap_or(u32::MAX))
                    .map_or("FAIL".into(), |n| n.get(words[2]).to_owned()),
                "ADD_NETWORK" => {
                    let id = self.next;
                    self.next += 1;
                    self.held.insert(
                        id,
                        Net {
                            disabled: true,
                            ..Net::default()
                        },
                    );
                    id.to_string()
                }
                "SET_NETWORK" => {
                    let set = self.held.get_mut(&id(1).unwrap_or(u32::MAX)).map(|n| {
                        n.fields.insert(words[2].into(), words[3].into());
                    });
                    ok(set.is_some())
                }
                "ENABLE_NETWORK" => {
                    let done = self
                        .held
                        .get_mut(&id(1).unwrap_or(u32::MAX))
                        .map(|n| n.disabled = false);
                    self.settle();
                    ok(done.is_some())
                }
                "SELECT_NETWORK" => {
                    let id = id(1).unwrap_or(u32::MAX);
                    if !self.held.contains_key(&id) {
                        return ok(false);
                    }
                    for (other, n) in &mut self.held {
                        n.disabled = *other != id;
                    }
                    self.current = None;
                    self.settle();
                    ok(true)
                }
                "REMOVE_NETWORK" => {
                    let done = self.held.remove(&id(1).unwrap_or(u32::MAX));
                    self.settle();
                    ok(done.is_some())
                }
                "SAVE_CONFIG" => {
                    self.saved = self.held.clone();
                    ok(true)
                }
                "RECONFIGURE" => {
                    self.held = self.saved.clone();
                    self.next = self.held.keys().max().map_or(0, |m| m + 1);
                    self.current = None;
                    self.settle();
                    ok(true)
                }
                "SCAN" => {
                    if let Some(next) = self.scans.pop_front() {
                        self.heard = Some(next);
                    }
                    ok(true)
                }
                "SCAN_RESULTS" => {
                    let heard = self.heard.clone().unwrap_or_else(|| {
                        self.air
                            .iter()
                            .map(|(ssid, _)| (ssid.clone(), -50))
                            .collect()
                    });
                    let mut out = "bssid / frequency / signal level / flags / ssid\n".to_owned();
                    for (ssid, dbm) in heard {
                        out.push_str(&format!(
                            "00:11:22:33:44:55\t2412\t{dbm}\t[WPA2-PSK-CCMP]\t{ssid}\n"
                        ));
                    }
                    out
                }
                "SIGNAL_POLL" => "RSSI=-50\n".to_owned(),
                "TERMINATE" => {
                    self.stopped = true;
                    self.current = None;
                    ok(true)
                }
                _ => "UNKNOWN COMMAND".to_owned(),
            }
        }
    }

    /// Starts with `known` saved, each with its password, and `air`.
    pub fn wpa(known: &[(&str, &str)], air: &[(&str, &str)]) -> Mutex<State> {
        let mut state = State::default();
        for (id, (ssid, psk)) in known.iter().enumerate() {
            let mut net = Net::default();
            net.fields
                .insert("ssid".into(), super::hex(ssid.as_bytes()));
            net.fields.insert("psk".into(), format!("\"{psk}\""));
            state.saved.insert(id as u32, net);
        }
        state.air = air
            .iter()
            .map(|(s, p)| ((*s).to_owned(), format!("\"{p}\"")))
            .collect();
        state.held = state.saved.clone();
        state.next = known.len() as u32;
        state.settle();
        Mutex::new(state)
    }

    impl System for std::sync::Arc<Mutex<State>> {
        async fn request(&self, cmd: &str) -> anyhow::Result<String> {
            let mut state = self.lock().unwrap();
            state.requests.push(super::redact(cmd));
            anyhow::ensure!(!state.stopped, "no wpa_supplicant");
            Ok(state.reply(cmd))
        }

        async fn scan(&self) -> anyhow::Result<()> {
            self.request("SCAN").await.map(drop)
        }

        async fn run(&self, argv: &[&str]) -> Option<String> {
            self.lock().unwrap().run(argv)
        }

        fn write_private(&self, path: &str, _: &str) -> anyhow::Result<()> {
            self.lock().unwrap().runs.push(format!("write {path}"));
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;

    fn wpa(known: &[(&str, &str)], air: &[(&str, &str)]) -> Supplicant<Arc<Mutex<fake::State>>> {
        Supplicant::new(Arc::new(fake::wpa(known, air)))
    }

    #[test]
    fn passwords_never_reach_the_log() {
        assert_eq!(
            redact("SET_NETWORK 3 psk \"secret one\""),
            "SET_NETWORK 3 psk ***"
        );
        assert_eq!(
            redact("SET_NETWORK 3 sae_password x"),
            "SET_NETWORK 3 sae_password ***"
        );
        assert_eq!(redact("SET_NETWORK 3 ssid 6162"), "SET_NETWORK 3 ssid 6162");
        assert_eq!(redact("STATUS"), "STATUS");
    }

    #[test]
    fn reads_status_networks_and_scans() {
        let status = Status::parse(
            "bssid=02:00:00:00:00:01\nfreq=2447\nssid=Home\nid=0\nmode=station\n\
             wpa_state=COMPLETED\nip_address=192.168.1.191\n",
        );
        assert!(status.connected());
        assert_eq!((status.id, status.freq), (Some(0), Some(2447)));
        assert!(!Status::parse("wpa_state=COMPLETED\nmode=AP\n").associated());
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

    #[tokio::test]
    async fn a_scan_merges_what_each_round_heard() {
        let wpa = wpa(&[], &[]);
        wpa.system.lock().unwrap().scans = [
            vec![("A".to_owned(), -70)],
            vec![("B".to_owned(), -60), ("A".to_owned(), -50)],
            vec![],
        ]
        .into();
        let seen = wpa.scan().await.unwrap();
        let got: Vec<(&str, i32)> = seen.iter().map(|s| (s.ssid.as_str(), s.signal)).collect();
        assert_eq!(got, [("A", -50), ("B", -60)]);
        let state = wpa.system.lock().unwrap();
        assert_eq!(
            state.requests.iter().filter(|r| *r == "SCAN").count(),
            SCANS
        );
    }

    #[test]
    fn a_scan_ends_with_its_results_and_fails_when_refused() {
        assert!(!scan_ended("OK\n").unwrap());
        assert!(!scan_ended("FAIL-BUSY\n").unwrap());
        assert!(!scan_ended("<3>CTRL-EVENT-SCAN-STARTED ").unwrap());
        assert!(scan_ended("<2>CTRL-EVENT-SCAN-RESULTS ").unwrap());
        assert!(scan_ended("<3>CTRL-EVENT-SCAN-FAILED ret=-16").unwrap());
        assert!(scan_ended("FAIL\n").is_err());
    }

    #[test]
    fn quality_is_linear_between_the_ends() {
        assert_eq!(
            [-120, -100, -75, -67, -50, -30].map(quality),
            [0, 0, 50, 66, 100, 100]
        );
    }

    #[test]
    fn refuses_what_would_break_a_request() {
        let save = |ssid: &str, password: Option<&str>| Change::Save {
            id: None,
            ssid: ssid.into(),
            password: password.map(String::from),
            priority: None,
            connect: false,
        };
        assert!(save("Дом", Some("12345678")).check().is_ok());
        assert!(save("Дом", Some("")).check().is_ok());
        assert!(save("Дом", Some("1234567")).check().is_err());
        assert!(save("Дом", Some("12345678\nSAVE_CONFIG")).check().is_err());
        assert!(save("", None).check().is_err());
        assert!(save(&"x".repeat(33), None).check().is_err());
    }

    #[tokio::test]
    async fn a_new_network_goes_first_and_is_saved_with_the_rest_enabled() {
        let wpa = wpa(
            &[("Old", "oldpass1")],
            &[("Old", "oldpass1"), ("New", "newpass1")],
        );
        let trial = wpa
            .apply(&Change::Save {
                id: None,
                ssid: "New".into(),
                password: Some("newpass1".into()),
                priority: None,
                connect: true,
            })
            .await
            .unwrap();
        assert_eq!(trial, Trial::Network(1));
        assert_eq!(wpa.status().await.unwrap().id, Some(1));
        wpa.keep().await.unwrap();
        let state = wpa.system.lock().unwrap();
        assert!(
            state.saved.values().all(|n| !n.disabled),
            "the old one enabled again"
        );
        assert_eq!(state.saved[&1].fields["priority"], "1");
        assert_eq!(state.saved[&1].fields["key_mgmt"], "WPA-PSK SAE");
        assert!(state.requests.iter().all(|r| !r.contains("newpass1")));
    }

    #[tokio::test]
    async fn the_same_name_is_changed_not_added() {
        let wpa = wpa(&[("Home", "oldpass1")], &[("Home", "newpass1")]);
        let change = Change::Save {
            id: None,
            ssid: "Home".into(),
            password: Some("newpass1".into()),
            priority: None,
            connect: true,
        };
        assert_eq!(wpa.apply(&change).await.unwrap(), Trial::Network(0));
        assert!(wpa.status().await.unwrap().connected());
        assert_eq!(wpa.networks().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn removing_the_current_network_is_tried_and_reverted() {
        let wpa = wpa(
            &[("A", "password"), ("B", "password")],
            &[("A", "password")],
        );
        assert_eq!(
            wpa.apply(&Change::Remove { id: 0 }).await.unwrap(),
            Trial::Any
        );
        assert!(!wpa.status().await.unwrap().associated());
        wpa.revert().await.unwrap();
        assert_eq!(wpa.status().await.unwrap().id, Some(0));
        assert_eq!(
            wpa.apply(&Change::Remove { id: 1 }).await.unwrap(),
            Trial::None
        );
    }

    #[tokio::test]
    async fn the_setup_network_stops_wpa_supplicant_and_brings_it_back() {
        let wpa = wpa(&[("A", "password")], &[("A", "password")]);
        let ap = Ap {
            ssid: "Station-setup-42E2".into(),
            password: "12345678".into(),
            address: "10.42.0.1/24".into(),
        };
        assert!(!wpa.ap_left().await);
        wpa.ap_up(&ap).await.unwrap();
        assert!(wpa.status().await.is_err(), "wpa_supplicant stopped");
        assert!(wpa.ap_left().await);
        wpa.ap_down().await;
        assert!(wpa.status().await.unwrap().connected());
        let state = wpa.system.lock().unwrap();
        assert!(!state.requests.iter().any(|r| r.contains("SAVE_CONFIG")));
        let runs: Vec<&str> = state
            .runs
            .iter()
            .map(|r| r.split(' ').next().unwrap())
            .collect();
        assert_eq!(
            runs,
            [
                "start-stop-daemon",
                "test",
                "/etc/init.d/S41dhcpcd",
                "write",
                "ip",
                LOADER,
                "ip",
                "iw",
                "start-stop-daemon",
                "start-stop-daemon",
                "ip",
                "start-stop-daemon",
                "/etc/init.d/S41dhcpcd",
            ]
        );
        assert!(state.runs[4].ends_with("flush dev wlan0"));
        assert!(state.runs[5].contains("-B -P /tmp/stationd-hostapd.pid"));
        assert!(state.runs[11].contains("-S -x /usr/sbin/wpa_supplicant"));
    }

    #[test]
    fn the_hostapd_config_is_wpa2_on_channel_6() {
        let conf = hostapd_conf(&Ap {
            ssid: "Station-setup-42E2".into(),
            password: "12345678".into(),
            address: String::new(),
        });
        for line in [
            "interface=wlan0",
            "ssid=Station-setup-42E2",
            "channel=6",
            "wpa=2",
            "wpa_passphrase=12345678",
        ] {
            assert!(conf.lines().any(|l| l == line), "{line} in {conf}");
        }
    }
}
