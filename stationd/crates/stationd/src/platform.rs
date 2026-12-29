//! What ties the speaker's hardware together at start.

use std::sync::Arc;
use std::time::Duration;

use stationd_core::legacy::{Sounding, Speaker};
use stationd_helpers::journal::log;
use stationd_hw::legacy::buttons::MicMute;
use stationd_hw::legacy::platform::{Keys, follow_buttons, keep_monotonic_time};
use stationd_hw::legacy::ring::{Hold, Ring, Show};
use stationd_hw::legacy::time_sync;
use stationd_player::legacy::volume::Volume;
use stationd_wifi::{setup, wifi};
use tokio::sync::mpsc;

const CONGESTION: &str = "/proc/sys/net/ipv4/tcp_congestion_control";
/// How often the ring is checked to still show the setup network.
const SETUP_SHOW_EVERY: Duration = Duration::from_secs(5);

/// Starts everything. The buttons are [`follow_buttons`], the clock is
/// [`stationd_hw::legacy::clock::run`]. Holding the action button asks `wifi`
/// for the setup network, shown on `ring` and told by `announce` once.
#[allow(clippy::too_many_arguments)]
pub fn start(
    volume: Arc<Volume>,
    mute: Arc<MicMute>,
    speaker: Arc<dyn Speaker>,
    sounding: Arc<Sounding>,
    listen: mpsc::UnboundedSender<()>,
    ring: Arc<Ring>,
    network: Arc<setup::Wifi>,
    announce: impl Fn() + Send + 'static,
) {
    match volume.restore() {
        Ok((level, muted)) => log(format_args!(
            "volume {level}{}",
            if muted { ", muted" } else { "" }
        )),
        Err(err) => log(format_args!("volume: {err:#}")),
    }
    if let Err(err) = std::fs::write(CONGESTION, "bbr") {
        log(format_args!("{CONGESTION}: {err}"));
    }
    tokio::spawn(wifi::watch(network.state.clone()));
    tokio::spawn(show_setup(network.state.clone(), ring.clone(), announce));
    tokio::spawn(time_sync::sync_on_boot());
    tokio::spawn(keep_monotonic_time());
    let stepped = volume.clone();
    let keys = Keys {
        step_volume: Arc::new(move |delta| match stepped.step(delta) {
            Ok(level) => log(format_args!("buttons: volume {level}")),
            Err(err) => log(format_args!("buttons: volume: {err:#}")),
        }),
        set_volume: Box::new(move |level| {
            if let Err(err) = volume.set(level) {
                log(format_args!("buttons: volume: {err:#}"));
            }
        }),
        setup: Arc::new(move || {
            if let Err(err) = network.ask(setup::Ask::Toggle) {
                log(format_args!("buttons: {err}"));
            }
        }),
    };
    follow_buttons(keys, mute, speaker, sounding, listen, ring);
}

/// The setup network and a switch on the ring, taken back whenever
/// something else drew over it and let go; `announce` once each time the
/// setup network comes up from a client.
async fn show_setup(
    mut state: tokio::sync::watch::Receiver<setup::State>,
    ring: Arc<Ring>,
    announce: impl Fn(),
) {
    let shown = ring.shown();
    let mut hold: Option<(Show, Hold)> = None;
    let mut announced = false;
    loop {
        let mode = state.borrow_and_update().mode;
        let want = match mode {
            setup::Mode::Client => None,
            setup::Mode::Trying => Some(Show::Connecting),
            setup::Mode::Setup => Some(Show::Setup),
        };
        if mode == setup::Mode::Client {
            announced = false;
        }
        if mode == setup::Mode::Setup && !std::mem::replace(&mut announced, true) {
            announce();
        }
        match want {
            None => hold = None,
            Some(show) => {
                let stale = hold.as_ref().is_none_or(|(held, _)| *held != show)
                    || shown.borrow().1 == Show::Off;
                if stale {
                    hold = Some((show, ring.show(show)));
                }
            }
        }
        tokio::select! {
            changed = state.changed() => if changed.is_err() { return },
            () = tokio::time::sleep(SETUP_SHOW_EVERY) => {}
        }
    }
}
