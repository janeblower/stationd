//! `platform.own`: what `maind --platformd` did that the speaker needs
//! without maind. Wi-Fi recovery, the volume at start, the buttons, the
//! segment clock, the clock file and the TCP congestion control.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tokio::sync::mpsc;

use crate::device::{audio_stop_directive, stop_directive};
use crate::journal::log;
use crate::maind::Spot;
use crate::schedule::Schedule;

pub mod buttons;
pub mod clock;
pub mod volume;
pub mod wifi;

pub use buttons::MicMute;
pub use volume::Volume;

/// Read by onboot.sh's set_monotonic_time.sh: the clock never starts
/// behind it.
const MONOTONIC_TIME: &str = "/data/quasar/data/monotonic_time";
const MONOTONIC_EVERY: Duration = Duration::from_secs(3600);
const CONGESTION: &str = "/proc/sys/net/ipv4/tcp_congestion_control";
const VOLUME_STEP: i8 = 1;

/// Starts everything. `playing` says the player plays: the action button
/// stops it.
pub fn start(
    volume: Arc<Volume>,
    mute: Arc<MicMute>,
    schedule: Arc<Schedule>,
    playing: Arc<AtomicBool>,
    tz: jiff::tz::TimeZone,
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
    tokio::spawn(wifi::watch());
    tokio::spawn(keep_monotonic_time());
    tokio::spawn(clock::run(tz));
    buttons::follow(
        buttons::KEYS,
        move |press| match press {
            buttons::Press::VolumeUp => step(&volume, VOLUME_STEP),
            buttons::Press::VolumeDown => step(&volume, -VOLUME_STEP),
            buttons::Press::Action => {
                let mut stop = vec![stop_directive()];
                if playing.load(Ordering::Relaxed) {
                    stop.push(audio_stop_directive());
                }
                if let Err(err) = schedule.send(stop) {
                    log(format_args!("buttons: stop: {err:#}"));
                }
            }
            _ => {}
        },
        None,
    );
    let follower = mute.clone();
    buttons::follow(
        buttons::MUTE,
        move |press| {
            if let Some(muted) = follower.follow(press) {
                log(format_args!(
                    "microphones {}",
                    if muted { "off" } else { "on" }
                ));
            }
        },
        Some(mute),
    );
}

fn step(volume: &Volume, delta: i8) {
    match volume.step(delta) {
        Ok(level) => log(format_args!("buttons: volume {level}")),
        Err(err) => log(format_args!("buttons: volume: {err:#}")),
    }
}

/// `spots` without the ones heard while the microphones are off.
pub fn gate(
    mut spots: mpsc::UnboundedReceiver<Spot>,
    mute: Arc<MicMute>,
) -> mpsc::UnboundedReceiver<Spot> {
    let (tx, rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Some(spot) = spots.recv().await {
            if mute.muted() {
                log(format_args!("wake word ignored: microphones off"));
                continue;
            }
            if tx.send(spot).is_err() {
                return;
            }
        }
    });
    rx
}

async fn keep_monotonic_time() {
    loop {
        if let Err(err) = save_time(Path::new(MONOTONIC_TIME), SystemTime::now()) {
            log(format_args!("{MONOTONIC_TIME}: {err}"));
        }
        tokio::time::sleep(MONOTONIC_EVERY).await;
    }
}

/// Writes `now` in unix seconds unless the file is already ahead: a clock
/// that lost its time must not pull the floor down.
fn save_time(path: &Path, now: SystemTime) -> std::io::Result<()> {
    let secs = now.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let kept = std::fs::read_to_string(path)
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(0);
    if secs <= kept {
        return Ok(());
    }
    std::fs::write(path, format!("{secs}\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_time_file_only_moves_forward() {
        let path = std::env::temp_dir().join(format!("stationd-mono-{}", uuid::Uuid::new_v4()));
        let at = |s| UNIX_EPOCH + Duration::from_secs(s);
        save_time(&path, at(1_800_000_000)).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "1800000000\n");
        save_time(&path, at(100)).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "1800000000\n");
        save_time(&path, at(1_800_003_600)).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "1800003600\n");
        let _ = std::fs::remove_file(path);
    }
}
