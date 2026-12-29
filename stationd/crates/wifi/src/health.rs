//! Which layer of the connection failed, and what to do about it when.
//! Only that layer is touched. The internet is no layer: with it gone the
//! speaker is still on the local network, and nothing here could mend it.

use std::net::Ipv4Addr;
use std::time::Duration;

use tokio::time::Instant;

use crate::system::{IFACE, System};
use crate::wpa::{Status, Supplicant};

const DNS_PORT: u16 = 53;
/// Good for this long, the trouble is over; a shorter spell does not make
/// the pauses between repairs short again.
const SETTLED: Duration = Duration::from_secs(10 * 60);
const LONGEST_PAUSE: Duration = Duration::from_secs(30 * 60);
/// No wpa_supplicant: there is no connection left to lose.
const DEAD_FOR: Duration = Duration::from_secs(20);
const DEAD_AGAIN: Duration = Duration::from_secs(2 * 60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Health {
    NoSupplicant,
    /// Not joined to any network.
    Searching,
    NoAddress,
    GatewayDead,
    Up,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Repair {
    Restore,
    Reconfigure,
    Reassociate,
    RestartDhcp,
    BounceLink,
}

impl Health {
    pub fn name(self) -> &'static str {
        match self {
            Self::NoSupplicant => "wpa_supplicant does not run",
            Self::Searching => "not joined to a network",
            Self::NoAddress => "no address",
            Self::GatewayDead => "the gateway does not answer",
            Self::Up => "connected",
        }
    }

    fn repairs(self) -> &'static [Repair] {
        use Repair::{BounceLink, Reassociate, Reconfigure, RestartDhcp, Restore};
        match self {
            Self::NoSupplicant => &[Restore],
            Self::Searching => &[Reconfigure, BounceLink, Restore],
            Self::NoAddress => &[RestartDhcp, BounceLink],
            Self::GatewayDead => &[Reassociate, RestartDhcp, BounceLink],
            Self::Up => &[],
        }
    }

    /// How long to wait before the repair after `done` others.
    fn pause(self, done: u32, again: bool) -> Duration {
        let first = match self {
            Self::NoSupplicant if again => return DEAD_AGAIN,
            Self::NoSupplicant => return DEAD_FOR,
            // wpa_supplicant looks for the networks by itself.
            Self::Searching => Duration::from_secs(10 * 60),
            _ => Duration::from_secs(2 * 60),
        };
        (first * 2u32.pow(done.min(4))).min(LONGEST_PAUSE)
    }
}

/// The repairs so far, further and further apart.
pub struct Ladder {
    pub health: Health,
    since: Instant,
    last: Option<Instant>,
    done: u32,
}

impl Ladder {
    pub fn new(now: Instant) -> Self {
        Self {
            health: Health::Up,
            since: now,
            last: None,
            done: 0,
        }
    }

    /// The repair to make now, if any.
    pub fn step(&mut self, health: Health, now: Instant) -> Option<Repair> {
        if health != self.health {
            self.health = health;
            self.since = now;
        }
        let repairs = health.repairs();
        if repairs.is_empty() {
            if now - self.since >= SETTLED {
                self.done = 0;
            }
            return None;
        }
        let last = self.last.filter(|at| *at >= self.since);
        let pause = health.pause(self.done, last.is_some());
        if now - last.unwrap_or(self.since) < pause {
            return None;
        }
        let repair = repairs[self.done as usize % repairs.len()];
        self.done += 1;
        self.last = Some(now);
        Some(repair)
    }
}

impl<S: System> Supplicant<S> {
    /// `status` is wpa_supplicant's, none if it did not answer.
    pub async fn health(&self, status: Option<&Status>) -> Health {
        match status {
            // A busy one is no reason to drop a connection that works.
            None if self.running().await && self.gateway_alive().await => Health::Up,
            None => Health::NoSupplicant,
            Some(s) if !s.associated() => Health::Searching,
            Some(s) if !s.connected() => Health::NoAddress,
            Some(_) if !self.gateway_alive().await => Health::GatewayDead,
            Some(_) => Health::Up,
        }
    }

    async fn gateway_alive(&self) -> bool {
        let routes = self.system.text("/proc/net/route").unwrap_or_default();
        let Some(gateway) = gateway(&routes) else {
            return false;
        };
        // Asked first: that makes the kernel find out who has the address.
        self.system.answers((gateway, DNS_PORT).into()).await
            || in_arp(
                &self.system.text("/proc/net/arp").unwrap_or_default(),
                gateway,
            )
    }

    /// Whether wlan0 lacks IFF_UP: nothing but `ip link set up` helps then.
    pub fn link_down(&self) -> bool {
        let flags = self.system.text(&format!("/sys/class/net/{IFACE}/flags"));
        flags.is_some_and(|f| admin_down(&f))
    }
}

fn admin_down(flags: &str) -> bool {
    let hex = flags.trim().trim_start_matches("0x");
    u32::from_str_radix(hex, 16).is_ok_and(|flags| flags & 1 == 0)
}

/// The default gateway of wlan0 in `/proc/net/route`, whose addresses are
/// the number in memory printed in hex.
fn gateway(routes: &str) -> Option<Ipv4Addr> {
    routes.lines().find_map(|line| {
        let cols: Vec<&str> = line.split_whitespace().collect();
        let [iface, "00000000", gateway, _, _, _, _, "00000000", ..] = cols[..] else {
            return None;
        };
        let gateway = u32::from_str_radix(gateway, 16).ok()?;
        (iface == IFACE && gateway != 0).then(|| Ipv4Addr::from(gateway.to_ne_bytes()))
    })
}

/// Whether `/proc/net/arp` has a complete entry of `ip`.
fn in_arp(arp: &str, ip: Ipv4Addr) -> bool {
    const COMPLETE: u32 = 2;
    arp.lines().any(|line| {
        let cols: Vec<&str> = line.split_whitespace().collect();
        let [address, _, flags, .., iface] = cols[..] else {
            return false;
        };
        let flags = u32::from_str_radix(flags.trim_start_matches("0x"), 16).unwrap_or(0);
        address.parse() == Ok(ip) && flags & COMPLETE != 0 && iface == IFACE
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const GATEWAY: Ipv4Addr = Ipv4Addr::new(192, 168, 100, 1);

    #[test]
    fn the_gateway_is_read_from_the_routes_and_looked_for_in_arp() {
        let routes = "Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT\n\
             lo\t00000000\t0100007F\t0003\t0\t0\t0\t00000000\t0\t0\t0\n\
             wlan0\t0064A8C0\t00000000\t0001\t0\t0\t303\t00FFFFFF\t0\t0\t0\n\
             wlan0\t00000000\t0164A8C0\t0003\t0\t0\t303\t00000000\t0\t0\t0\n";
        assert_eq!(gateway(routes), Some(GATEWAY));
        assert_eq!(gateway("Iface\tDestination\n"), None);
        let arp = |flags| {
            format!(
                "IP address       HW type     Flags       HW address            Mask     Device\n\
                 192.168.100.1    0x1         {flags}         02:00:00:00:00:01     *        wlan0\n"
            )
        };
        assert!(in_arp(&arp("0x2"), GATEWAY));
        assert!(!in_arp(&arp("0x0"), GATEWAY), "nobody has it");
        assert!(!in_arp(&arp("0x2"), Ipv4Addr::new(192, 168, 100, 2)));
    }

    #[test]
    fn a_downed_link_is_seen_from_its_flags() {
        assert!(!admin_down("0x1043\n"));
        assert!(admin_down("0x1002\n"));
        assert!(!admin_down("garbage"));
    }

    fn repairs(minutes: u64, health: impl Fn(u64) -> Health) -> Vec<(u64, Repair)> {
        let t0 = Instant::now();
        let mut ladder = Ladder::new(t0);
        (0..minutes * 6)
            .filter_map(|tick| {
                let s = tick * 10;
                let repair = ladder.step(health(s), t0 + Duration::from_secs(s))?;
                Some((s, repair))
            })
            .collect()
    }

    #[tokio::test]
    async fn repairs_of_a_dead_gateway_come_ever_later() {
        use Repair::{BounceLink, Reassociate, RestartDhcp};
        assert_eq!(
            repairs(95, |_| Health::GatewayDead),
            [
                (120, Reassociate),
                (120 + 240, RestartDhcp),
                (360 + 480, BounceLink),
                (840 + 960, Reassociate),
                (1800 + 1800, RestartDhcp),
                (3600 + 1800, BounceLink),
            ]
        );
    }

    #[tokio::test]
    async fn a_moment_of_connection_does_not_start_the_ladder_over() {
        let flapping = |s| {
            if s % 300 < 270 {
                Health::GatewayDead
            } else {
                Health::Up
            }
        };
        assert_eq!(repairs(60, flapping).len(), 2, "2 min, 4 min, then 8");
    }

    #[tokio::test]
    async fn a_router_that_reboots_is_waited_for() {
        assert_eq!(repairs(10, |_| Health::Searching), []);
        assert_eq!(repairs(60, |_| Health::Up), []);
    }

    #[tokio::test]
    async fn a_dead_supplicant_is_restarted_soon() {
        assert_eq!(
            repairs(3, |_| Health::NoSupplicant),
            [(20, Repair::Restore), (140, Repair::Restore)]
        );
    }
}
