//! Wi-Fi changes and the setup network. Every change goes through one
//! task: one that moves the speaker to another network is tried first and
//! taken back if the speaker gets no address there in [`Timing::trial`].
//! When no known network is joined for [`Timing::lost`], or the action
//! button is held, wlan0 becomes the network `Station-setup-XXXX` with its
//! own DHCP, DNS and a page to pick a network on (see [`portal`]); now and
//! then the known networks are tried again while nobody uses it.

pub mod dhcp;
pub mod dns;
pub mod portal;

use std::net::Ipv4Addr;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Serialize;
use serde_json::json;
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;

use super::wpa::{Ap, Change, Seen, Supplicant, System, Trial};
use stationd_helpers::journal::log;

pub const AP_IP: Ipv4Addr = Ipv4Addr::new(10, 42, 0, 1);
const AP_PREFIX: u8 = 24;
const AP_PREFIX_SSID: &str = "Station-setup-";
const PASSWORD_FILE: &str = "wifi-setup";
const PASSWORD_DIGITS: usize = 8;
/// A trial's status is read this often.
const TRIAL_POLL: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, Copy)]
pub struct Timing {
    /// Without a known network this long the setup network comes up;
    /// zero leaves that to the button.
    pub lost: Duration,
    /// The known networks are tried this often while the setup network
    /// is up and nobody used it for as long.
    pub retry: Duration,
    /// How long a switch may take.
    pub trial: Duration,
    pub poll: Duration,
}

impl Timing {
    pub fn new(lost: Duration) -> Self {
        Self {
            lost,
            retry: Duration::from_secs(300),
            trial: Duration::from_secs(60),
            poll: Duration::from_secs(5),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    #[default]
    Client,
    /// A switch is being tried: hands off wlan0.
    Trying,
    /// The setup network is up.
    Setup,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct State {
    pub mode: Mode,
    /// How the last change went.
    pub note: Option<String>,
    /// Heard just before the setup network came up, for its page.
    pub seen: Vec<Seen>,
    /// Of the setup network, while it is up: for the clock and the voice.
    #[serde(skip)]
    pub password: Option<String>,
}

#[derive(Debug)]
pub enum Ask {
    Change(Change),
    /// The setup network up, or down to try the known networks.
    Toggle,
}

/// Without a known network this long, the setup network comes up.
const LOST: Duration = Duration::from_secs(3 * 60);

/// When the setup network was last used: its page or its DHCP.
#[derive(Default)]
pub struct Activity(Mutex<Option<Instant>>);

impl Activity {
    pub fn touch(&self) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
    }

    fn within(&self, span: Duration) -> bool {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some_and(|at| at.elapsed() < span)
    }
}

/// The task that owns every Wi-Fi change.
pub struct Machine<S> {
    pub wpa: Arc<Supplicant<S>>,
    pub ap: Ap,
    pub timing: Timing,
    pub state: watch::Sender<State>,
    pub activity: Arc<Activity>,
}

impl<S: System> Machine<S> {
    fn set(&self, mode: Mode, note: Option<String>) {
        self.state.send_modify(|s| {
            s.mode = mode;
            s.password = (mode == Mode::Setup).then(|| self.ap.password.clone());
            if note.is_some() {
                s.note = note;
            }
        });
    }

    pub async fn run(self, mut asks: mpsc::UnboundedReceiver<Ask>) {
        // A stationd that stopped with the setup network up left it so.
        if self.wpa.ap_left().await {
            log(format_args!("wifi: setup network left up, taking it down"));
            self.wpa.ap_down().await;
        }
        let mut lost_since: Option<Instant> = None;
        loop {
            let ask = tokio::select! {
                ask = asks.recv() => match ask {
                    Some(ask) => Some(ask),
                    None => return,
                },
                () = tokio::time::sleep(self.timing.poll) => None,
            };
            match ask {
                Some(Ask::Toggle) => {
                    log(format_args!("wifi: setup network asked for"));
                    if !self.setup(&mut asks).await {
                        return;
                    }
                    lost_since = None;
                    continue;
                }
                Some(Ask::Change(change)) => {
                    self.change(change).await;
                    lost_since = None;
                    continue;
                }
                None => {}
            }
            match self.wpa.status().await {
                Ok(s) if s.associated() => lost_since = None,
                Ok(_) => {
                    let since = *lost_since.get_or_insert_with(Instant::now);
                    if !self.timing.lost.is_zero() && since.elapsed() >= self.timing.lost {
                        log(format_args!(
                            "wifi: no known network for {} s",
                            self.timing.lost.as_secs()
                        ));
                        if !self.setup(&mut asks).await {
                            return;
                        }
                        lost_since = None;
                    }
                }
                // No wpa_supplicant: nothing a setup network could fix.
                Err(_) => lost_since = None,
            }
        }
    }

    /// A change made as a client of some network.
    async fn change(&self, change: Change) {
        self.set(Mode::Trying, None);
        let note = match self.wpa.apply(&change).await {
            Ok(Trial::None) => match self.wpa.keep().await {
                Ok(()) => "Сохранено".to_owned(),
                Err(err) => {
                    let _ = self.wpa.revert().await;
                    format!("Не сохранено: {err:#}")
                }
            },
            Ok(trial) => self.settle(&change, trial).await,
            Err(err) => {
                let _ = self.wpa.revert().await;
                format!("Не сделано: {err:#}")
            }
        };
        log(format_args!("wifi: {note}"));
        self.set(Mode::Client, Some(note));
    }

    /// Waits out `trial`, then keeps the change or takes it all back.
    async fn settle(&self, change: &Change, trial: Trial) -> String {
        let to = change
            .ssid()
            .map_or_else(|| "сети".to_owned(), |s| format!("«{s}»"));
        if !self.connected(trial).await {
            if let Err(err) = self.wpa.revert().await {
                log(format_args!("wifi: {err:#}"));
            }
            return format!(
                "Не удалось подключиться к {to} за {} с: прежние сети возвращены",
                self.timing.trial.as_secs()
            );
        }
        match self.wpa.keep().await {
            Ok(()) => format!("Подключено к {to}"),
            Err(err) => format!("Подключено к {to}, но не сохранено: {err:#}"),
        }
    }

    /// Whether the speaker gets an address in time, on the network of `trial`.
    async fn connected(&self, trial: Trial) -> bool {
        let deadline = Instant::now() + self.timing.trial;
        loop {
            if let Ok(s) = self.wpa.status().await
                && s.connected()
                && match trial {
                    Trial::Network(id) => s.id == Some(id),
                    Trial::Any | Trial::None => true,
                }
            {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(TRIAL_POLL).await;
        }
    }

    /// The setup network until a network is joined; false when the asks
    /// are gone.
    async fn setup(&self, asks: &mut mpsc::UnboundedReceiver<Ask>) -> bool {
        let seen = self.wpa.scan().await.unwrap_or_default();
        self.state.send_modify(|s| s.seen = seen);
        // wpa_supplicant is not there to ask while the setup network is up.
        let mut known = self.wpa.known().await;
        loop {
            if let Err(err) = self.wpa.ap_up(&self.ap).await {
                log(format_args!("wifi: setup network: {err:#}"));
                self.set(
                    Mode::Client,
                    Some(format!("Точка настройки не поднялась: {err:#}")),
                );
                return true;
            }
            log(format_args!("wifi: setup network {} up", self.ap.ssid));
            self.set(Mode::Setup, None);
            let mut retry = Instant::now() + self.timing.retry;
            let next = loop {
                tokio::select! {
                    ask = asks.recv() => match ask {
                        None => {
                            self.wpa.ap_down().await;
                            return false;
                        }
                        Some(Ask::Toggle) => break None,
                        Some(Ask::Change(change)) => break Some(change),
                    },
                    () = tokio::time::sleep_until(retry) => {
                        if self.activity.within(self.timing.retry) || known == 0 {
                            retry = Instant::now() + self.timing.retry;
                            continue;
                        }
                        break None;
                    }
                }
            };
            self.set(Mode::Trying, None);
            self.wpa.ap_down().await;
            let (joined, note) = match next {
                None => {
                    let joined = self.connected(Trial::Any).await;
                    (
                        joined,
                        (!joined).then(|| "Известные сети недоступны".to_owned()),
                    )
                }
                Some(change) => match self.wpa.apply(&change).await {
                    Ok(trial) => {
                        let trial = if trial == Trial::None {
                            Trial::Any
                        } else {
                            trial
                        };
                        let note = self.settle(&change, trial).await;
                        (note.starts_with("Подключено"), Some(note))
                    }
                    Err(err) => {
                        let _ = self.wpa.revert().await;
                        (false, Some(format!("Не сделано: {err:#}")))
                    }
                },
            };
            if let Some(note) = &note {
                log(format_args!("wifi: {note}"));
            }
            known = self.wpa.known().await;
            if joined {
                log(format_args!("wifi: setup network down, joined"));
                self.set(Mode::Client, note);
                return true;
            }
            self.set(Mode::Trying, note);
        }
    }
}

/// The handle the panel, the setup page and the buttons use.
pub struct Wifi {
    asks: mpsc::UnboundedSender<Ask>,
    pub state: watch::Receiver<State>,
    pub wpa: Arc<Supplicant<super::wpa::Speaker>>,
    pub ap: Ap,
    pub activity: Arc<Activity>,
}

impl Wifi {
    /// Starts everything that keeps wlan0 connected. `dir` is stationd's own,
    /// with the setup network's password under `keys/`.
    pub fn start(dir: &Path, country: &str) -> Arc<Self> {
        let wifi = Self::start_with(&dir.join("keys"), LOST);
        wifi.set_country(country);
        tokio::spawn(crate::wifi::watch(wifi.state()));
        wifi
    }

    pub fn state(&self) -> watch::Receiver<State> {
        self.state.clone()
    }

    /// Networks heard now; only a client can scan.
    pub async fn scan(&self) -> anyhow::Result<Vec<Seen>> {
        if self.mode() != Mode::Client {
            anyhow::bail!("Wi-Fi сейчас занят");
        }
        self.wpa.scan().await
    }

    pub fn set_country(&self, country: &str) {
        tokio::spawn(crate::wifi::set_country(country.to_owned()));
    }

    /// Takes the setup network down before the process ends.
    pub async fn shutdown(&self) {
        if self.mode() == Mode::Setup {
            self.wpa.ap_down().await;
        }
    }

    /// Starts the task on the speaker's wpa_supplicant; the setup
    /// network's password is kept in `keys_dir`.
    pub fn start_with(keys_dir: &Path, lost: Duration) -> Arc<Self> {
        let ap = Ap {
            ssid: format!("{AP_PREFIX_SSID}{}", mac_tail()),
            password: password(&keys_dir.join(PASSWORD_FILE)),
            address: format!("{AP_IP}/{AP_PREFIX}"),
        };
        let wpa = Arc::new(Supplicant::new(super::wpa::Speaker));
        let (state_tx, state) = watch::channel(State::default());
        let (asks, rx) = mpsc::unbounded_channel();
        let activity = Arc::new(Activity::default());
        let machine = Machine {
            wpa: wpa.clone(),
            ap: ap.clone(),
            timing: Timing::new(lost),
            state: state_tx,
            activity: activity.clone(),
        };
        tokio::spawn(machine.run(rx));
        let wifi = Arc::new(Self {
            asks,
            state,
            wpa,
            ap,
            activity,
        });
        tokio::spawn(serve_setup(wifi.clone()));
        wifi
    }

    pub fn ask(&self, ask: Ask) -> Result<(), String> {
        self.asks
            .send(ask)
            .map_err(|_| "Wi-Fi task stopped".to_owned())
    }

    pub fn mode(&self) -> Mode {
        self.state.borrow().mode
    }

    /// What the panel shows: never a password of a network.
    pub async fn view(&self) -> serde_json::Value {
        let state = self.state.borrow().clone();
        let client = state.mode == Mode::Client;
        let status = self.wpa.status().await.ok();
        let signal = if client {
            self.wpa.signal().await
        } else {
            None
        };
        let networks = self.wpa.networks().await.unwrap_or_default();
        let networks: Vec<_> = networks
            .into_iter()
            .filter(|n| n.ssid != self.ap.ssid)
            .collect();
        json!({
            "state": state,
            "status": status,
            "signal": signal,
            "quality": signal.map(crate::wpa::quality),
            "networks": networks,
            "setup": { "ssid": self.ap.ssid, "password": self.ap.password, "address": AP_IP.to_string() },
        })
    }
}

/// The setup network's DHCP, DNS and page, while it is up.
async fn serve_setup(wifi: Arc<Wifi>) {
    let mut state = wifi.state.clone();
    loop {
        if state.wait_for(|s| s.mode == Mode::Setup).await.is_err() {
            return;
        }
        let tasks = [
            tokio::spawn(dhcp::serve(AP_IP, wifi.activity.clone())),
            tokio::spawn(dns::serve(AP_IP)),
            tokio::spawn(portal::serve(wifi.clone())),
        ];
        let gone = state.wait_for(|s| s.mode != Mode::Setup).await.is_err();
        for task in tasks {
            task.abort();
        }
        if gone {
            return;
        }
    }
}

/// The last four hex digits of wlan0's address, as on the stock speaker.
fn mac_tail() -> String {
    std::fs::read_to_string("/sys/class/net/wlan0/address")
        .ok()
        .map(|mac| mac.trim().replace(':', "").to_uppercase())
        .and_then(|mac| mac.get(mac.len().saturating_sub(4)..).map(str::to_owned))
        .filter(|tail| tail.len() == 4)
        .unwrap_or_else(|| "0000".to_owned())
}

/// The setup network's password: digits, so the clock can show it; made
/// once and kept in `path`.
fn password(path: &Path) -> String {
    if let Ok(kept) = std::fs::read_to_string(path) {
        let kept = kept.trim();
        if kept.len() == PASSWORD_DIGITS && kept.bytes().all(|b| b.is_ascii_digit()) {
            return kept.to_owned();
        }
    }
    let mut bytes = [0u8; PASSWORD_DIGITS];
    let random = ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut bytes);
    if random.is_err() {
        log(format_args!("wifi: no randomness for the setup password"));
    }
    // 256 % 10 = 6: the bias towards 0–5 is too small to matter here.
    let made: String = bytes.iter().map(|b| char::from(b'0' + b % 10)).collect();
    let saved = path
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| std::fs::write(path, format!("{made}\n")));
    if let Err(err) = saved {
        log(format_args!("wifi: {}: {err}", path.display()));
    }
    made
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::super::wpa::fake;
    use super::*;

    type Fake = Arc<Mutex<fake::State>>;

    struct Rig {
        asks: mpsc::UnboundedSender<Ask>,
        state: watch::Receiver<State>,
        wpa: Fake,
        activity: Arc<Activity>,
    }

    fn rig(known: &[(&str, &str)], air: &[(&str, &str)]) -> Rig {
        let wpa: Fake = Arc::new(fake::wpa(known, air));
        let (tx, state) = watch::channel(State::default());
        let (asks, rx) = mpsc::unbounded_channel();
        let activity = Arc::new(Activity::default());
        let machine = Machine {
            wpa: Arc::new(Supplicant::new(wpa.clone())),
            ap: Ap {
                ssid: "Station-setup-42E2".into(),
                password: "12345678".into(),
                address: "10.42.0.1/24".into(),
            },
            timing: Timing::new(Duration::from_secs(180)),
            state: tx,
            activity: activity.clone(),
        };
        tokio::spawn(machine.run(rx));
        Rig {
            asks,
            state,
            wpa,
            activity,
        }
    }

    impl Rig {
        async fn wait(&mut self, mode: Mode) -> State {
            tokio::time::timeout(
                Duration::from_secs(3600),
                self.state.wait_for(|s| s.mode == mode),
            )
            .await
            .expect("mode in time")
            .unwrap()
            .clone()
        }

        fn air(&self, air: &[(&str, &str)]) {
            self.wpa.lock().unwrap().air = air
                .iter()
                .map(|(s, p)| ((*s).to_owned(), format!("\"{p}\"")))
                .collect();
        }

        fn current(&self) -> Option<String> {
            let wpa = self.wpa.lock().unwrap();
            let net = wpa.held.get(&wpa.current?)?;
            Some(net.fields["ssid"].clone())
        }

        fn saved(&self) -> usize {
            self.wpa.lock().unwrap().saved.len()
        }
    }

    fn save(ssid: &str, password: &str) -> Ask {
        Ask::Change(Change::Save {
            id: None,
            ssid: ssid.into(),
            password: Some(password.into()),
            priority: None,
            connect: true,
        })
    }

    #[tokio::test(start_paused = true)]
    async fn a_lost_network_brings_up_setup_and_a_new_one_ends_it() {
        let mut rig = rig(&[("Home", "homepass")], &[]);
        let started = Instant::now();
        let state = rig.wait(Mode::Setup).await;
        assert!(started.elapsed() >= Duration::from_secs(180));
        assert_eq!(state.seen, []);
        // A wrong password: the speaker comes back as the setup network.
        rig.air(&[("Flat", "flatpass")]);
        rig.asks.send(save("Flat", "wrongpass")).unwrap();
        rig.wait(Mode::Trying).await;
        let state = rig.wait(Mode::Setup).await;
        assert!(state.note.unwrap().starts_with("Не удалось"));
        assert_eq!(rig.saved(), 1, "nothing saved");
        rig.asks.send(save("Flat", "flatpass")).unwrap();
        let state = rig.wait(Mode::Client).await;
        assert_eq!(state.note.as_deref(), Some("Подключено к «Flat»"));
        assert_eq!(rig.saved(), 2);
        assert_eq!(rig.current().as_deref(), Some("466c6174"));
        let wpa = rig.wpa.lock().unwrap();
        assert!(
            wpa.saved.values().all(|n| !n.fields.contains_key("mode")),
            "no setup network saved"
        );
        assert!(
            wpa.requests
                .iter()
                .all(|r| !r.contains("flatpass") && !r.contains("wrongpass"))
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_failed_switch_is_taken_back() {
        let mut rig = rig(&[("Home", "homepass")], &[("Home", "homepass")]);
        rig.asks.send(save("Other", "otherpass")).unwrap();
        rig.wait(Mode::Trying).await;
        let state = rig.wait(Mode::Client).await;
        assert!(state.note.unwrap().contains("прежние сети возвращены"));
        assert_eq!(rig.current().as_deref(), Some("486f6d65"), "back on Home");
        assert_eq!(rig.saved(), 1);
        assert!(
            !rig.wpa
                .lock()
                .unwrap()
                .requests
                .iter()
                .any(|r| r == "SAVE_CONFIG"),
            "the file is untouched"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn the_button_toggles_setup_and_the_known_networks_are_retried() {
        let mut rig = rig(&[("Home", "homepass")], &[("Home", "homepass")]);
        rig.asks.send(Ask::Toggle).unwrap();
        rig.wait(Mode::Setup).await;
        rig.asks.send(Ask::Toggle).unwrap();
        rig.wait(Mode::Client).await;
        assert_eq!(rig.current().as_deref(), Some("486f6d65"));

        rig.air(&[]);
        rig.wait(Mode::Setup).await;
        let up = Instant::now();
        // In use: no retry that would drop the phone.
        tokio::time::sleep(Duration::from_secs(200)).await;
        rig.activity.touch();
        rig.air(&[("Home", "homepass")]);
        rig.wait(Mode::Client).await;
        assert!(
            up.elapsed() >= Duration::from_secs(600),
            "{:?}",
            up.elapsed()
        );
    }
}
