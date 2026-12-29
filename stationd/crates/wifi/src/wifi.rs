//! The handle the panel, the buttons and the setup page use.

use std::path::Path;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinSet;

use stationd_helpers::fs::write_atomic;
use stationd_helpers::journal::log;
use stationd_helpers::lock;

use crate::ap::{AP_IP, Ap};
use crate::system::Speaker;
use crate::task::{Ask, Job, Machine, Mode, State};
use crate::wpa::{Seen, Supplicant, quality};
use crate::{dhcp, dns, portal};

const SSID_PREFIX: &str = "Station-setup-";
const PASSWORD_FILE: &str = "keys/wifi-setup";
const PASSWORD_DIGITS: usize = 8;

pub struct Wifi {
    jobs: mpsc::UnboundedSender<Job>,
    state: watch::Receiver<State>,
    quit: Mutex<Option<oneshot::Sender<oneshot::Sender<()>>>>,
    ap: Ap,
}

impl Wifi {
    /// Starts everything that keeps wlan0 connected. `dir` is stationd's own,
    /// with the setup network's password under `keys/`.
    pub fn start(dir: &Path, country: &str) -> Arc<Self> {
        let ap = Ap {
            ssid: format!("{SSID_PREFIX}{}", mac_tail()),
            password: password(&dir.join(PASSWORD_FILE)),
        };
        let (state_tx, state) = watch::channel(State::default());
        let (jobs, rx) = mpsc::unbounded_channel();
        let (quit, quitting) = oneshot::channel();
        let machine = Machine::new(Speaker, ap.clone(), state_tx, dir, country);
        tokio::spawn(machine.run(rx, quitting));
        tokio::spawn(serve_setup(state.clone(), jobs.clone()));
        Arc::new(Self {
            jobs,
            state,
            quit: Mutex::new(Some(quit)),
            ap,
        })
    }

    pub fn state(&self) -> watch::Receiver<State> {
        self.state.clone()
    }

    /// Networks heard now; only a client can scan.
    pub async fn scan(&self) -> Result<Vec<Seen>> {
        if self.state.borrow().mode != Mode::Client {
            bail!("Wi-Fi сейчас занят");
        }
        let (reply, heard) = oneshot::channel();
        self.job(Job::Scan(reply)).map_err(anyhow::Error::msg)?;
        heard.await.context("Wi-Fi task stopped")?
    }

    /// Asks for a switch; [`Self::state`] tells how it goes.
    pub fn ask(&self, ask: Ask) -> Result<(), String> {
        if let Ask::Change(change) = &ask {
            change.check()?;
        }
        self.job(Job::Ask(ask))
    }

    fn job(&self, job: Job) -> Result<(), String> {
        self.jobs
            .send(job)
            .map_err(|_| "Wi-Fi task stopped".to_owned())
    }

    pub fn set_country(&self, country: &str) {
        if let Err(err) = self.job(Job::Country(country.to_owned())) {
            log(format_args!("wifi: {err}"));
        }
    }

    /// Before the process ends: takes back a switch being tried and the
    /// setup network. Nothing touches wlan0 afterwards.
    pub async fn shutdown(&self) {
        let Some(quit) = lock(&self.quit).take() else {
            return;
        };
        let (done, ended) = oneshot::channel();
        if quit.send(done).is_ok() {
            let _ = ended.await;
        }
    }

    /// What the panel shows: never a password of a network.
    pub async fn view(&self) -> Value {
        let wpa = Supplicant { system: Speaker };
        let state = self.state.borrow().clone();
        let signal = wpa.signal().await;
        json!({
            "state": state,
            "status": wpa.status().await.ok(),
            "signal": signal,
            "quality": signal.map(quality),
            "networks": wpa.networks().await.unwrap_or_default(),
            "setup": {
                "ssid": self.ap.ssid,
                "password": self.ap.password,
                "address": AP_IP.to_string(),
            },
        })
    }
}

/// The setup network's DHCP, DNS and page, while it is up.
async fn serve_setup(mut state: watch::Receiver<State>, jobs: mpsc::UnboundedSender<Job>) {
    while state.wait_for(|s| s.mode == Mode::Setup).await.is_ok() {
        let mut services = JoinSet::new();
        services.spawn(dhcp::serve(AP_IP));
        services.spawn(dns::serve(AP_IP));
        services.spawn(portal::serve(state.clone(), jobs.clone()));
        let _ = state.wait_for(|s| s.mode != Mode::Setup).await;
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
    if let Err(err) = write_atomic(path, format!("{made}\n").as_bytes(), true) {
        log(format_args!("wifi: {}: {err}", path.display()));
    }
    made
}

#[cfg(test)]
mod tests {
    use stationd_helpers::testing::temp_dir;

    use super::*;

    #[test]
    fn the_password_of_the_setup_network_is_made_once() {
        let dir = temp_dir("wifi-password");
        let made = password(&dir.join(PASSWORD_FILE));
        assert!(made.len() == PASSWORD_DIGITS && made.bytes().all(|b| b.is_ascii_digit()));
        assert_eq!(password(&dir.join(PASSWORD_FILE)), made);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn a_bad_change_is_refused_and_shutdown_ends_the_task() {
        let dir = temp_dir("wifi-shutdown");
        let wifi = Wifi::start(&dir, "RU");
        let short = crate::change::save("Home", Some("short"));
        assert!(wifi.ask(Ask::Change(short)).is_err());
        assert_eq!(wifi.view().await["state"]["mode"], "client");
        wifi.shutdown().await;
        assert!(wifi.ask(Ask::Toggle).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
