//! Wi-Fi recovery as maind's WifiWatcher and InternetWatcher did it:
//! wpa_supplicant and dhcpcd keep the link up by themselves, but a stuck
//! driver or lease needs a push. Each step waits [`STEP_GAP`] for its
//! effect; after the last one the ladder starts over, never rebooting.
//! While [`super::setup`] switches networks or runs the setup network,
//! wlan0 is left to it.

use std::time::{Duration, Instant};

use tokio::net::TcpStream;
use tokio::process::Command;
use tokio::sync::watch;

use super::setup::{Mode, State};

use stationd_helpers::journal::log;

const CHECK_EVERY: Duration = Duration::from_secs(10);
/// maind's `noInternet`.
const OFFLINE_FOR: Duration = Duration::from_secs(120);
/// maind's `wifiReseter` runs no more often.
const STEP_GAP: Duration = Duration::from_secs(120);
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
/// By address: DNS may be what is broken.
const PROBES: [&str; 3] = ["1.1.1.1:443", "8.8.8.8:443", "9.9.9.9:443"];
const FLAGS: &str = "/sys/class/net/wlan0/flags";
const LINK_UP: [&str; 5] = ["ip", "link", "set", "wlan0", "up"];

const STEPS: [&[&[&str]]; 3] = [
    &[&["wpa_cli", "-i", "wlan0", "reconfigure"]],
    &[
        &["ip", "link", "set", "wlan0", "down"],
        &["ip", "link", "set", "wlan0", "up"],
    ],
    &[
        &["/etc/init.d/S41dhcpcd", "stop"],
        &["/etc/init.d/S41dhcpcd", "start"],
    ],
];

/// Which step is next, and when it may run.
#[derive(Default)]
pub struct Ladder {
    offline_since: Option<Instant>,
    last_step: Option<Instant>,
    next: usize,
}

impl Ladder {
    /// The step to run now, if any.
    pub fn tick(&mut self, online: bool, now: Instant) -> Option<usize> {
        if online {
            *self = Self::default();
            return None;
        }
        let since = *self.offline_since.get_or_insert(now);
        let waited = self
            .last_step
            .map_or(now - since >= OFFLINE_FOR, |at| now - at >= STEP_GAP);
        if !waited {
            return None;
        }
        let step = self.next;
        self.next = (step + 1) % STEPS.len();
        self.last_step = Some(now);
        Some(step)
    }
}

async fn online() -> bool {
    for addr in PROBES {
        if let Ok(Ok(_)) = tokio::time::timeout(PROBE_TIMEOUT, TcpStream::connect(addr)).await {
            return true;
        }
    }
    false
}

/// Whether `/sys/class/net/*/flags` lacks IFF_UP: nothing but `ip link
/// set up` helps then, and the ladder would reach it only minutes later.
fn admin_down(flags: &str) -> bool {
    let hex = flags.trim().trim_start_matches("0x");
    u32::from_str_radix(hex, 16).is_ok_and(|flags| flags & 1 == 0)
}

async fn run(argv: &[&str]) {
    let line = argv.join(" ");
    match Command::new(argv[0]).args(&argv[1..]).status().await {
        Ok(status) if status.success() => log(format_args!("wifi: {line}")),
        Ok(status) => log(format_args!("wifi: {line}: {status}")),
        Err(err) => log(format_args!("wifi: {line}: {err}")),
    }
}

async fn run_step(step: usize) {
    for argv in STEPS[step] {
        run(argv).await;
    }
}

/// Sets the Wi-Fi region. The kernel looked for its regulatory.db at boot,
/// before `/data/firmware` (its firmware path) was mounted: it is loaded
/// again first.
pub async fn set_country(country: String) {
    run(&["iw", "reg", "reload"]).await;
    run(&["iw", "reg", "set", &country]).await;
    let got = match Command::new("iw").args(["reg", "get"]).output().await {
        Ok(out) => String::from_utf8_lossy(&out.stdout).into_owned(),
        Err(err) => err.to_string(),
    };
    if region(&got) != Some(country.as_str()) {
        log(format_args!(
            "wifi: region {country} not taken, still {}",
            region(&got).unwrap_or("unknown")
        ));
    }
}

/// The global region in `iw reg get`.
fn region(reg: &str) -> Option<&str> {
    reg.lines()
        .find_map(|l| l.strip_prefix("country "))
        .and_then(|l| l.split(':').next())
}

/// Watches the connection for good.
pub async fn watch(setup: watch::Receiver<State>) {
    let mut ladder = Ladder::default();
    let mut was_online = true;
    loop {
        if setup.borrow().mode != Mode::Client {
            ladder = Ladder::default();
            tokio::time::sleep(CHECK_EVERY).await;
            continue;
        }
        if tokio::fs::read_to_string(FLAGS)
            .await
            .is_ok_and(|flags| admin_down(&flags))
        {
            run(&LINK_UP).await;
        }
        let online = online().await;
        if online != was_online {
            log(format_args!(
                "wifi: {}",
                if online { "online" } else { "offline" }
            ));
            was_online = online;
        }
        if let Some(step) = ladder.tick(online, Instant::now()) {
            run_step(step).await;
        }
        tokio::time::sleep(CHECK_EVERY).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_region_is_read_from_iw() {
        let world = "global\ncountry 00: DFS-UNSET\n\t(2402 - 2472 @ 40), (6, 20), (N/A)\n";
        assert_eq!(region(world), Some("00"));
        assert_eq!(region("global\ncountry RU: DFS-UNSET\n"), Some("RU"));
        assert_eq!(region("command failed"), None);
    }

    #[test]
    fn a_downed_link_is_seen_from_its_flags() {
        assert!(!admin_down("0x1043\n"));
        assert!(admin_down("0x1002\n"));
        assert!(!admin_down("garbage"));
    }

    #[test]
    fn climbs_the_ladder_while_offline_and_starts_over_online() {
        let t0 = Instant::now();
        let at = |s| t0 + Duration::from_secs(s);
        let mut ladder = Ladder::default();
        assert_eq!(ladder.tick(false, t0), None);
        assert_eq!(ladder.tick(false, at(119)), None);
        assert_eq!(ladder.tick(false, at(120)), Some(0));
        assert_eq!(ladder.tick(false, at(200)), None);
        assert_eq!(ladder.tick(false, at(240)), Some(1));
        assert_eq!(ladder.tick(false, at(360)), Some(2));
        assert_eq!(
            ladder.tick(false, at(480)),
            Some(0),
            "no reboot, over again"
        );
        assert_eq!(ladder.tick(true, at(500)), None);
        assert_eq!(ladder.tick(false, at(510)), None);
        assert_eq!(ladder.tick(false, at(630)), Some(0));
    }
}
