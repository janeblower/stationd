//! The Wi-Fi region.

use std::time::Duration;

use stationd_helpers::journal::log;

use crate::system::System;

/// The kernel takes a region a moment after `iw` returned.
const TAKEN_POLLS: usize = 10;
const TAKEN_POLL: Duration = Duration::from_millis(200);
/// Half of the narrowest channel, in MHz.
const HALF_CHANNEL: u32 = 10;

/// Sets the region if it is another one. `freq` is the network joined: a
/// region without its channel would end the connection a minute later, so
/// the old one is given back.
pub async fn set(system: &impl System, country: &str, freq: Option<u32>) {
    let was = get(system).await;
    let Some(old) = region(&was).filter(|old| *old != country) else {
        return;
    };
    // The kernel looked for its regulatory.db at boot, before
    // `/data/firmware` was mounted.
    system.act(&["iw", "reg", "reload"]).await;
    system.act(&["iw", "reg", "set", country]).await;
    let mut now = get(system).await;
    for _ in 0..TAKEN_POLLS {
        if region(&now) == Some(country) {
            break;
        }
        tokio::time::sleep(TAKEN_POLL).await;
        now = get(system).await;
    }
    if region(&now) != Some(country) {
        log(format_args!(
            "wifi: region {country} not taken, still {old}"
        ));
    } else if freq.is_some_and(|f| !allows(&now, f)) {
        log(format_args!(
            "wifi: region {country} has no channel of the network joined"
        ));
        system.act(&["iw", "reg", "set", old]).await;
    }
}

async fn get(system: &impl System) -> String {
    system.run(&["iw", "reg", "get"]).await.text
}

/// The global region in `iw reg get`.
fn region(reg: &str) -> Option<&str> {
    reg.lines()
        .find_map(|l| l.strip_prefix("country "))
        .and_then(|l| l.split(':').next())
}

/// Whether the global rules, as `(5170 - 5250 @ 80), …`, cover `freq`.
fn allows(reg: &str, freq: u32) -> bool {
    let global = reg.split("\nphy#").next().unwrap_or_default();
    global.lines().any(|line| {
        let band = line.trim().strip_prefix('(').and_then(|l| {
            let (from, rest) = l.split_once(" - ")?;
            let to = rest.split_once(" @")?.0;
            Some((from.parse::<u32>().ok()?, to.parse::<u32>().ok()?))
        });
        band.is_some_and(|(from, to)| {
            (from + HALF_CHANNEL..=to.saturating_sub(HALF_CHANNEL)).contains(&freq)
        })
    })
}

#[cfg(test)]
mod tests {
    use stationd_helpers::lock;

    use super::*;
    use crate::fake;

    #[test]
    fn the_region_and_its_channels_are_read_from_iw() {
        let world = "global\ncountry 00: DFS-UNSET\n\t(2402 - 2472 @ 40), (6, 20), (N/A)\n\
                     \t(5170 - 5250 @ 80), (6, 20), (N/A), AUTO-BW\n\n\
                     phy#0\ncountry 99: DFS-UNSET\n\t(5490 - 5730 @ 160), (6, 20), (N/A)\n";
        assert_eq!(region(world), Some("00"));
        assert!(allows(world, 2437) && allows(world, 5180));
        assert!(!allows(world, 5500), "of a phy only");
        assert_eq!(region("command failed"), None);
    }

    #[tokio::test(start_paused = true)]
    async fn is_set_only_if_it_differs() {
        let wpa = fake::wpa(&[], &[]);
        set(&wpa.system, "RU", Some(2437)).await;
        assert_eq!(lock(&wpa.system).region, "RU");
        assert_eq!(lock(&wpa.system).runs.len(), 2);
        set(&wpa.system, "RU", Some(2437)).await;
        assert_eq!(lock(&wpa.system).runs.len(), 2, "nothing more");
    }

    #[tokio::test(start_paused = true)]
    async fn never_takes_the_channel_of_the_network_joined() {
        let wpa = fake::wpa(&[], &[]);
        set(&wpa.system, "RU", Some(5500)).await;
        assert_eq!(lock(&wpa.system).region, "00");
    }
}
