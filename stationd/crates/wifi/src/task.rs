//! The task that owns wlan0. As a client it repairs the layer that failed
//! (see [`crate::health`]); a change that moves the speaker to another
//! network is tried and taken back if the speaker gets no address there.
//! Without a known network for long, or when asked, wlan0 becomes the
//! setup network with a page to pick a network on.

use std::path::Path;
use std::time::Duration;

use anyhow::Result;
use serde::Serialize;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::{Instant, MissedTickBehavior};

use stationd_helpers::journal::log;

use crate::ap::Ap;
use crate::change::{Change, Trial};
use crate::health::{Health, Ladder, Repair};
use crate::region;
use crate::system::{IFACE, System};
use crate::wpa::{Network, Seen, Status, Supplicant, WIFI_SCRIPT};

const TICK: Duration = Duration::from_secs(10);
/// How long a switch may take.
const TRIAL: Duration = Duration::from_secs(60);
const TRIAL_POLL: Duration = Duration::from_secs(1);
/// Without a known network this long the setup network comes up,
const LOST: Duration = Duration::from_secs(3 * 60);
/// and this long if its network was here: a router that reboots comes back.
const LOST_NEAR: Duration = Duration::from_secs(10 * 60);
/// The setup network makes way for the known ones after this long without
/// a person on its page,
const AP_IDLE: Duration = Duration::from_secs(5 * 60);
/// and after this long in any case.
const AP_LONGEST: Duration = Duration::from_secs(15 * 60);
/// The region is set on a connection, to see that it allows its channel;
/// without one this long it is set all the same.
const REGION_WAIT: Duration = Duration::from_secs(60);
const HOPELESS: Duration = Duration::from_secs(30 * 60);
/// So much time lies between two reboots of ours.
const REBOOT_UPTIME_S: f64 = 6.0 * 3600.0;
/// There while wpa_supplicant holds what is not in its file: a stationd
/// that finds it was killed in the middle of a trial.
const UNSAVED: &str = "/tmp/stationd-wifi-trial";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    #[default]
    Client,
    /// A switch is being tried.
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

pub enum Job {
    Ask(Ask),
    Scan(oneshot::Sender<Result<Vec<Seen>>>),
    Country(String),
    /// A person has the setup page open.
    PageUsed,
}

pub type Jobs = mpsc::UnboundedReceiver<Job>;

/// Why the setup network ends.
enum Next {
    Known,
    Change(Change),
}

pub struct Machine<S> {
    wpa: Supplicant<S>,
    ap: Ap,
    state: watch::Sender<State>,
    /// Files that are there while a new release is being tried.
    trial_boot: [String; 2],
    country: String,
    region_due: bool,
    ladder: Ladder,
    /// Since when no network with an address is joined.
    lost: Option<Instant>,
    /// A known network was joined or heard.
    near: bool,
    /// Whether to raise the setup network without being asked.
    ap_works: bool,
}

impl<S: System> Machine<S> {
    /// `dir` is stationd's own.
    pub fn new(system: S, ap: Ap, state: watch::Sender<State>, dir: &Path, country: &str) -> Self {
        Self {
            wpa: Supplicant { system },
            ap,
            state,
            trial_boot: ["trial", "trial.booted"].map(|f| dir.join(f).display().to_string()),
            country: country.to_owned(),
            region_due: true,
            ladder: Ladder::new(Instant::now()),
            lost: None,
            near: false,
            ap_works: true,
        }
    }

    /// Works until `quit`, which may come at any moment, and leaves wlan0 a
    /// client of the saved networks; answers `quit` then.
    pub async fn run(mut self, mut jobs: Jobs, quit: oneshot::Receiver<oneshot::Sender<()>>) {
        let done = tokio::select! {
            quit = quit => quit.ok(),
            () = self.work(&mut jobs) => None,
        };
        self.clean_up().await;
        if let Some(done) = done {
            let _ = done.send(());
        }
    }

    async fn work(&mut self, jobs: &mut Jobs) {
        self.clean_up().await;
        let mut ticks = tokio::time::interval(TICK);
        ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                Some(job) = jobs.recv() => self.job(job, jobs).await,
                _ = ticks.tick() => self.tick(jobs).await,
            }
        }
    }

    /// Undoes what this stationd, or one killed before it, left half done.
    async fn clean_up(&self) {
        let trial = self.wpa.system.read(UNSAVED).is_some();
        let busy = self.state.borrow().mode != Mode::Client;
        if self.wpa.hostapd().is_some() || busy && !trial {
            log(format_args!("wifi: taking the setup network down"));
            self.wpa.restore().await;
        } else if trial {
            log(format_args!("wifi: back to the saved networks"));
            self.revert().await;
        }
        self.wpa.system.remove(UNSAVED);
        self.set(Mode::Client, None);
    }

    fn set(&self, mode: Mode, note: Option<String>) {
        if let Some(note) = &note {
            log(format_args!("wifi: {note}"));
        }
        self.state.send_modify(|s| {
            s.mode = mode;
            s.password = (mode == Mode::Setup).then(|| self.ap.password.clone());
            if note.is_some() {
                s.note = note;
            }
        });
    }

    async fn job(&mut self, job: Job, jobs: &mut Jobs) {
        match job {
            Job::Ask(Ask::Toggle) if self.release_on_trial() => {
                let note = "Точка настройки недоступна, пока проверяется новая версия";
                self.set(Mode::Client, Some(note.to_owned()));
            }
            Job::Ask(Ask::Toggle) => self.setup(jobs).await,
            Job::Ask(Ask::Change(change)) => {
                self.set(Mode::Trying, None);
                let (Ok(note) | Err(note)) = self.change(&change).await;
                self.set(Mode::Client, Some(note));
                self.lost = None;
            }
            Job::Scan(reply) => {
                let _ = reply.send(self.wpa.scan().await);
            }
            Job::Country(country) => {
                self.country = country;
                self.region_due = true;
            }
            Job::PageUsed => {}
        }
    }

    /// The dead-man of the trial boot decides then, and it needs wlan0 as
    /// the boot left it.
    fn release_on_trial(&self) -> bool {
        let there = |path: &String| self.wpa.system.read(path).is_some();
        self.trial_boot.iter().all(there)
    }

    async fn tick(&mut self, jobs: &mut Jobs) {
        if self.release_on_trial() {
            return;
        }
        if self.wpa.link_down() {
            let up = ["ip", "link", "set", IFACE, "up"];
            self.wpa.system.act(&up).await;
        }
        let status = self.wpa.status().await.ok();
        let health = self.wpa.health(status.as_ref()).await;
        if health != self.ladder.health {
            log(format_args!("wifi: {}", health.name()));
        }
        let now = Instant::now();
        let repair = self.ladder.step(health, now);
        self.lost = match health {
            Health::Up | Health::GatewayDead => None,
            _ => self.lost.or(Some(now)),
        };
        if health == Health::Up {
            self.near = true;
            self.ap_works = true;
        }
        self.set_region(status.as_ref()).await;
        if self.wants_ap(health).await {
            log(format_args!("wifi: no known network for long"));
            self.setup(jobs).await;
        } else if health == Health::NoSupplicant && self.hopeless() {
            self.wpa.system.act(&["reboot"]).await;
        } else if let Some(repair) = repair {
            self.repair(repair).await;
        }
    }

    fn lost_for(&self, long: Duration) -> bool {
        self.lost.is_some_and(|since| since.elapsed() >= long)
    }

    async fn set_region(&mut self, status: Option<&Status>) {
        let freq = status.and_then(|s| s.freq);
        if self.region_due && (freq.is_some() || self.lost_for(REGION_WAIT)) {
            region::set(&self.wpa.system, &self.country, freq).await;
            self.region_due = false;
        }
    }

    async fn wants_ap(&mut self, health: Health) -> bool {
        let lost = matches!(health, Health::Searching | Health::NoAddress);
        if !lost || !self.ap_works || !self.lost_for(LOST) {
            return false;
        }
        self.near = self.near || self.known_heard().await;
        !self.near || self.lost_for(LOST_NEAR)
    }

    async fn known_heard(&self) -> bool {
        let (Ok(networks), Ok(seen)) = (self.wpa.networks().await, self.wpa.scan().await) else {
            return false;
        };
        networks
            .iter()
            .any(|n| seen.iter().any(|s| s.ssid == n.ssid))
    }

    fn hopeless(&self) -> bool {
        let system = &self.wpa.system;
        let uptime = system.text("/proc/uptime").and_then(|text| {
            let seconds: f64 = text.split_whitespace().next()?.parse().ok()?;
            Some(seconds)
        });
        self.lost_for(HOPELESS)
            && uptime.is_some_and(|s| s >= REBOOT_UPTIME_S)
            // Not on somebody's computer.
            && system.read(WIFI_SCRIPT).is_some()
    }

    async fn repair(&mut self, repair: Repair) {
        match repair {
            Repair::Restore => {
                self.wpa.restore().await;
                self.region_due = true;
            }
            Repair::Reconfigure => self.revert().await,
            Repair::Reassociate => {
                log(format_args!("wifi: joining the network anew"));
                if let Err(err) = self.wpa.ok("REASSOCIATE").await {
                    log(format_args!("wifi: {err:#}"));
                }
            }
            Repair::RestartDhcp => self.wpa.restart_dhcp().await,
            Repair::BounceLink => {
                // One program: a stationd that ends in between must not
                // leave the link down.
                let bounce = format!("ip link set {IFACE} down; sleep 1; ip link set {IFACE} up");
                self.wpa.system.act(&["setsid", "sh", "-c", &bounce]).await;
            }
        }
    }

    async fn revert(&self) {
        if let Err(err) = self.wpa.revert().await {
            log(format_args!("wifi: {err:#}"));
        }
    }

    /// Makes a change, tried first if it moves the speaker; the note says
    /// how it went. On an error the saved networks are back.
    async fn change(&self, change: &Change) -> Result<String, String> {
        let networks = self.wpa.networks().await;
        let networks = networks.map_err(|err| format!("Не сделано: {err:#}"))?;
        let target = change
            .target(&networks)
            .map_err(|err| format!("Не сделано: {err}"))?;
        if let Err(err) = self.wpa.system.write(UNSAVED, b"").await {
            log(format_args!("wifi: {err:#}"));
        }
        let result = self.change_target(change, target, &networks).await;
        if result.is_err() {
            self.revert().await;
        }
        self.wpa.system.remove(UNSAVED);
        result
    }

    async fn change_target(
        &self,
        change: &Change,
        target: Option<&Network>,
        networks: &[Network],
    ) -> Result<String, String> {
        let trial = self.wpa.apply(change, target, networks).await;
        let trial = trial.map_err(|err| format!("Не сделано: {err:#}"))?;
        let to = match change {
            Change::Save { ssid, .. } => format!("«{ssid}»"),
            _ => match (trial, target) {
                (Trial::Network(_), Some(n)) => format!("«{}»", n.ssid),
                _ => "другой сети".to_owned(),
            },
        };
        if trial != Trial::None && !self.connects(trial).await {
            return Err(format!(
                "Не удалось подключиться к {to} за {} с: прежние сети возвращены",
                TRIAL.as_secs()
            ));
        }
        if matches!(trial, Trial::Network(_)) {
            self.wpa.enable(networks).await;
        }
        match self.wpa.save().await {
            Ok(()) if trial == Trial::None => Ok("Сохранено".to_owned()),
            Ok(()) => Ok(format!("Подключено к {to}")),
            Err(err) if trial == Trial::None => Err(format!("Не сохранено: {err:#}")),
            Err(err) => Ok(format!("Подключено к {to}, но не сохранено: {err:#}")),
        }
    }

    /// Whether the speaker gets an address in time, on the network of `trial`.
    async fn connects(&self, trial: Trial) -> bool {
        let deadline = Instant::now() + TRIAL;
        while Instant::now() < deadline {
            if let Ok(s) = self.wpa.status().await
                && s.connected()
                && !matches!(trial, Trial::Network(id) if s.id != Some(id))
            {
                return true;
            }
            tokio::time::sleep(TRIAL_POLL).await;
        }
        false
    }

    /// The setup network until a network is joined.
    async fn setup(&mut self, jobs: &mut Jobs) {
        self.set(Mode::Trying, None);
        let seen = self.wpa.scan().await.unwrap_or_default();
        self.state.send_modify(|s| s.seen = seen);
        loop {
            // wpa_supplicant is not there to ask while the setup network is up.
            let known = self.wpa.networks().await.map_or(true, |n| !n.is_empty());
            if let Err(err) = self.wpa.raise(&self.ap).await {
                self.ap_works = false;
                let note = format!("Точка настройки не поднялась: {err:#}");
                self.set(Mode::Client, Some(note));
                break;
            }
            log(format_args!("wifi: setup network {} up", self.ap.ssid));
            self.set(Mode::Setup, None);
            let next = self.wait_in_ap(jobs, known).await;
            self.set(Mode::Trying, None);
            self.wpa.restore().await;
            match self.leave_ap(next).await {
                Ok(note) => {
                    log(format_args!("wifi: joined, setup network down"));
                    self.set(Mode::Client, note);
                    break;
                }
                Err(note) => self.set(Mode::Trying, Some(note)),
            }
        }
        self.lost = None;
        self.region_due = true;
    }

    async fn wait_in_ap(&mut self, jobs: &mut Jobs, known: bool) -> Next {
        let up = Instant::now();
        let mut used = up;
        loop {
            let over = (used + AP_IDLE).min(up + AP_LONGEST);
            tokio::select! {
                Some(job) = jobs.recv() => match job {
                    Job::Ask(Ask::Toggle) => return Next::Known,
                    Job::Ask(Ask::Change(change)) => return Next::Change(change),
                    Job::Scan(reply) => {
                        let _ = reply.send(Err(anyhow::anyhow!("Wi-Fi сейчас занят")));
                    }
                    Job::Country(country) => self.country = country,
                    Job::PageUsed => used = Instant::now(),
                },
                () = tokio::time::sleep_until(over), if known => return Next::Known,
            }
        }
    }

    /// Joins a network once wlan0 is a client again.
    async fn leave_ap(&self, next: Next) -> Result<Option<String>, String> {
        let note = match next {
            Next::Change(change) => Some(self.change(&change).await?),
            Next::Known => None,
        };
        if self.connects(Trial::Any).await {
            return Ok(note);
        }
        Err(note.unwrap_or_else(|| "Известные сети недоступны".to_owned()))
    }
}

#[cfg(test)]
mod tests;
