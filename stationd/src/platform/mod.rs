//! `platform.own`: what `maind --platformd` did that the speaker needs
//! without maind. Wi-Fi recovery, the volume at start, the buttons, the
//! segment clock, the clock file and the TCP congestion control; and the
//! player of `maind --mediad`.

use std::future::Future;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tokio::sync::mpsc;

use crate::device::{audio_stop_directive, stop_directive};
use crate::journal::log;
use crate::maind::Spot;
use crate::playback;
use crate::ring::{Flash, Ring};
use crate::schedule::Schedule;
use crate::voice::Sounding;

pub mod buttons;
pub mod clock;
mod hls;
pub mod player;
pub mod volume;
pub mod wifi;

pub use buttons::MicMute;
pub use player::Player;
pub use volume::Volume;

/// Read by onboot.sh's set_monotonic_time.sh: the clock never starts
/// behind it.
const MONOTONIC_TIME: &str = "/data/quasar/data/monotonic_time";
const MONOTONIC_EVERY: Duration = Duration::from_secs(3600);
const CONGESTION: &str = "/proc/sys/net/ipv4/tcp_congestion_control";
const VOLUME_STEP: i8 = 1;

/// Starts everything. `sounding.playing` says the player plays: the action button
/// stops it, and otherwise asks for a phrase on `listen`, as the stock
/// speaker does. The buttons show on `ring` and sound as maind's do.
pub fn start(
    volume: Arc<Volume>,
    mute: Arc<MicMute>,
    schedule: Arc<Schedule>,
    sounding: Arc<Sounding>,
    listen: mpsc::UnboundedSender<()>,
    tz: jiff::tz::TimeZone,
    ring: Arc<Ring>,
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
    let muted = mute.clone();
    tokio::spawn(clock::run(tz));
    let stepper = Stepper {
        volume,
        ring: ring.clone(),
        rt: tokio::runtime::Handle::current(),
        chiming: Arc::default(),
    };
    let held = Arc::new(AtomicU64::new(0));
    buttons::follow(
        buttons::KEYS,
        move |press| match press {
            buttons::Press::VolumeUp | buttons::Press::VolumeDown => {
                let delta = if press == buttons::Press::VolumeUp {
                    VOLUME_STEP
                } else {
                    -VOLUME_STEP
                };
                let stepper = stepper.clone();
                let (delay, every) = (buttons::REPEAT_DELAY, buttons::REPEAT_EVERY);
                buttons::repeat(&held, delay, every, move || stepper.step(delta));
            }
            buttons::Press::VolumeReleased => {
                held.fetch_add(1, Ordering::SeqCst);
            }
            buttons::Press::Action => {
                // Closed only when stationd is going down.
                if !muted.muted()
                    && !sounding.playing.load(Ordering::Relaxed)
                    && listen.send(()).is_ok()
                {
                    return;
                }
                let mut stop = vec![stop_directive()];
                if sounding.playing.load(Ordering::Relaxed) {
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
                ring.flash(if muted { Flash::Mute } else { Flash::Unmute });
            }
        },
        Some(mute),
    );
}

/// A volume button's step, shown on the ring and heard at the new volume.
#[derive(Clone)]
struct Stepper {
    volume: Arc<Volume>,
    ring: Arc<Ring>,
    rt: tokio::runtime::Handle,
    /// A held button does not pile its sounds up.
    chiming: Arc<AtomicBool>,
}

impl Stepper {
    fn step(&self, delta: i8) {
        let level = match self.volume.step(delta) {
            Ok(level) => level,
            Err(err) => return log(format_args!("buttons: volume: {err:#}")),
        };
        log(format_args!("buttons: volume {level}"));
        self.ring.flash(Flash::Volume(level));
        if self.chiming.swap(true, Ordering::SeqCst) {
            return;
        }
        let chiming = self.chiming.clone();
        self.rt.spawn(async move {
            playback::play_stock(playback::VOLUME).await;
            chiming.store(false, Ordering::SeqCst);
        });
    }
}

/// `spots` without the ones heard while the microphones are off, nor
/// those whose word `hear` does not find in their audio.
pub fn gate<F, Fut>(
    mut spots: mpsc::UnboundedReceiver<Spot>,
    mute: Arc<MicMute>,
    hear: F,
) -> mpsc::UnboundedReceiver<Spot>
where
    F: Fn(Vec<i16>) -> Fut + Send + 'static,
    Fut: Future<Output = Result<String, String>> + Send,
{
    let (tx, rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Some(mut spot) = spots.recv().await {
            if mute.muted() {
                log(format_args!("wake word ignored: microphones off"));
                continue;
            }
            if let Some((word, pcm)) = spot.confirm.take() {
                match hear(pcm).await {
                    Ok(text) if crate::wake::confirms(&text, &word) => {
                        log(format_args!("wake: «{word}» confirmed: [{text}]"));
                    }
                    Ok(text) => {
                        log(format_args!("wake: «{word}» not confirmed: [{text}]"));
                        continue;
                    }
                    Err(err) => {
                        log(format_args!("wake: «{word}» not confirmed: {err}"));
                        continue;
                    }
                }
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

    fn spot(confirm: Option<&str>) -> Spot {
        Spot {
            phrase: Box::pin(async { Err("none".to_owned()) }),
            audio: mpsc::unbounded_channel().1,
            confirm: confirm.map(|w| (w.to_owned(), vec![0; 4])),
            button: false,
        }
    }

    #[tokio::test]
    async fn the_gate_passes_confirmed_words_and_open_microphones() {
        let mute = Arc::new(MicMute::default());
        let (tx, rx) = mpsc::unbounded_channel();
        let mut out = gate(rx, mute.clone(), |pcm: Vec<i16>| async move {
            assert_eq!(pcm.len(), 4);
            Ok::<_, String>("джарвис".to_owned())
        });
        tx.send(spot(Some("яндекс"))).unwrap();
        tx.send(spot(Some("джарвис"))).unwrap();
        tx.send(spot(None)).unwrap();
        for _ in 0..2 {
            assert!(out.recv().await.unwrap().confirm.is_none());
        }
        mute.follow(buttons::Press::MuteKey);
        tx.send(spot(None)).unwrap();
        drop(tx);
        assert!(out.recv().await.is_none());
    }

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
