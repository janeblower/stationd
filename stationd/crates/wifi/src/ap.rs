//! The setup network. The speaker's wpa_supplicant is built without AP
//! mode and the driver runs one interface at a time, so it is hostapd from
//! Debian (deploy/fetch-hostapd.sh) on wlan0 while wpa_supplicant is
//! stopped.

use std::net::Ipv4Addr;

use anyhow::{Result, bail, ensure};

use crate::system::{IFACE, System};
use crate::wpa::{DHCP_SCRIPT, POLL, Supplicant};

pub const AP_IP: Ipv4Addr = Ipv4Addr::new(10, 42, 0, 1);
const PREFIX: u8 = 24;
/// hostapd runs on the glibc of fetch-lib64.sh.
const HOSTAPD: [&str; 4] = [
    "/data/opt/stationd/lib64/ld-linux-aarch64.so.1",
    "--library-path",
    "/data/opt/stationd/hostapd:/data/opt/stationd/lib64",
    "/data/opt/stationd/hostapd/hostapd",
];
const CONF: &str = "/tmp/stationd-hostapd.conf";
/// `service stop` ends a hostapd left behind by it.
pub const PID: &str = "/tmp/stationd-hostapd.pid";
/// How often a program told to end is looked for, [`POLL`] apart.
const END_POLLS: usize = 10;

#[derive(Debug, Clone)]
pub struct Ap {
    pub ssid: String,
    pub password: String,
}

impl Ap {
    /// WPA2 on channel 6, allowed everywhere.
    fn conf(&self) -> String {
        format!(
            "interface={IFACE}\ndriver=nl80211\nssid={}\nhw_mode=g\nchannel=6\n\
             wpa=2\nwpa_key_mgmt=WPA-PSK\nrsn_pairwise=CCMP\nwpa_passphrase={}\n",
            self.ssid, self.password
        )
    }
}

impl<S: System> Supplicant<S> {
    /// Turns wlan0 into the setup network. wlan0 is not touched if hostapd
    /// cannot run at all, and is a client again if it fails later.
    pub async fn raise(&self, ap: &Ap) -> Result<()> {
        // It prints its version and fails.
        let said = self.system.run(&[&HOSTAPD[..], &["-v"]].concat()).await;
        if !said.text.contains("hostapd v") {
            let last = said.text.lines().last().unwrap_or_default();
            bail!("hostapd не работает: {last}");
        }
        let raised = self.take_wlan0(ap).await;
        if raised.is_err() {
            self.restore().await;
        }
        raised
    }

    async fn take_wlan0(&self, ap: &Ap) -> Result<()> {
        if self.running().await {
            self.ok("TERMINATE").await?;
            ensure!(
                self.ended(|| self.running()).await,
                "wpa_supplicant не остановился"
            );
        }
        // It would ask for an address on the network the speaker now is.
        let system = &self.system;
        system.act(&["setsid", DHCP_SCRIPT, "stop"]).await;
        system.act(&["ip", "addr", "flush", "dev", IFACE]).await;
        system.write(CONF, ap.conf().as_bytes()).await?;
        // -B returns once the interface is set up, or fails.
        let start = [&HOSTAPD[..], &["-B", "-P", PID, CONF]].concat();
        ensure!(system.act(&start).await, "hostapd не запустился");
        let address = format!("{AP_IP}/{PREFIX}");
        let addressed = system
            .act(&["ip", "addr", "add", &address, "dev", IFACE])
            .await;
        ensure!(addressed, "wlan0 не получил адрес");
        let info = system.run(&["iw", "dev", IFACE, "info"]).await.text;
        ensure!(
            info.lines().any(|l| l.trim() == "type AP"),
            "wlan0 не стал точкой доступа"
        );
        Ok(())
    }

    /// The process id of our hostapd while it runs.
    pub fn hostapd(&self) -> Option<String> {
        let pid = self.system.text(PID)?.trim().to_owned();
        let argv = self.system.text(&format!("/proc/{pid}/cmdline"))?;
        argv.contains("hostapd").then_some(pid)
    }

    /// wlan0 as the boot leaves it: no hostapd, a client of the saved
    /// networks.
    pub async fn restore(&self) {
        let system = &self.system;
        if let Some(pid) = self.hostapd() {
            system.act(&["kill", &pid]).await;
            if !self.ended(|| async { self.hostapd().is_some() }).await {
                system.act(&["kill", "-9", &pid]).await;
            }
        }
        system.remove(PID);
        system.remove(CONF);
        system.act(&["ip", "addr", "flush", "dev", IFACE]).await;
        self.start().await;
    }

    /// Waits until `there` no longer holds: whoever takes wlan0 next must
    /// not meet the last owner on its way out.
    async fn ended<F: Future<Output = bool>>(&self, there: impl Fn() -> F) -> bool {
        for _ in 0..END_POLLS {
            if !there().await {
                return true;
            }
            tokio::time::sleep(POLL).await;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use stationd_helpers::lock;

    use super::*;
    use crate::fake;

    fn ap() -> Ap {
        Ap {
            ssid: "Station-setup-42E2".into(),
            password: "12345678".into(),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn the_setup_network_stops_wpa_supplicant_and_brings_it_back() {
        let wpa = fake::wpa(&[("A", "password")], &[("A", "password")]);
        assert_eq!(wpa.hostapd(), None);
        wpa.raise(&ap()).await.unwrap();
        assert!(wpa.status().await.is_err(), "wpa_supplicant stopped");
        assert!(wpa.hostapd().is_some());
        wpa.restore().await;
        assert!(wpa.status().await.unwrap().connected());
        assert_eq!(wpa.hostapd(), None);
        let state = lock(&wpa.system);
        assert_eq!(state.asked("SAVE_CONFIG"), 0);
        assert_eq!(
            state.runs,
            [
                "setsid /etc/init.d/S41dhcpcd stop",
                "ip addr flush dev wlan0",
                "hostapd -B -P /tmp/stationd-hostapd.pid /tmp/stationd-hostapd.conf",
                "ip addr add 10.42.0.1/24 dev wlan0",
                "kill 77",
                "ip addr flush dev wlan0",
                "setsid /etc/init.d/S40wifi restart",
                "setsid /etc/init.d/S41dhcpcd restart",
            ]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn without_a_working_hostapd_wlan0_is_not_touched() {
        let wpa = fake::wpa(&[("A", "password")], &[("A", "password")]);
        lock(&wpa.system).hostapd_works = false;
        assert!(wpa.raise(&ap()).await.is_err());
        let state = lock(&wpa.system);
        assert_eq!((state.runs.len(), state.asked("TERMINATE")), (0, 0));
    }

    #[tokio::test(start_paused = true)]
    async fn an_ap_that_does_not_come_up_leaves_a_client() {
        let wpa = fake::wpa(&[("A", "password")], &[("A", "password")]);
        lock(&wpa.system).no_ap_mode = true;
        assert!(wpa.raise(&ap()).await.is_err());
        assert!(wpa.status().await.unwrap().connected());
        assert_eq!(wpa.hostapd(), None);
    }

    #[test]
    fn the_hostapd_config_is_wpa2_on_channel_6() {
        let conf = ap().conf();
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
