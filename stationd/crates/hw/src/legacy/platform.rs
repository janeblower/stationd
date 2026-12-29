//! The buttons, the child lock and the clock file.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use stationd_core::legacy::device::{QUASAR_DATA, volume_now};
use stationd_core::legacy::{By, Command, Sounding, Speaker, profile};
use stationd_helpers::journal::log;
use tokio::sync::mpsc;

use super::buttons::{self, MicMute};
use super::ring::{Flash, Ring};

/// Read by onboot.sh's set_monotonic_time.sh: the clock never starts
/// behind it.
const MONOTONIC_TIME: &str = "/data/quasar/data/monotonic_time";
/// Child-lock flag from `quasar.cfg` (`builtin_buttons_capability.flag_path_override`).
pub const BUTTONS_BLOCKED_FILE: &str = "/data/quasar/data/button_click_prohibited";
static BUTTONS_BLOCKED: AtomicBool = AtomicBool::new(false);

/// Returns whether touch buttons (`VolumeUp`/`VolumeDown`/short `Action`) are blocked (child lock).
pub fn buttons_blocked() -> bool {
    BUTTONS_BLOCKED.load(Ordering::Relaxed)
}

/// Sets touch button child-lock state and persists it to [`BUTTONS_BLOCKED_FILE`].
pub fn set_buttons_blocked(blocked: bool) {
    BUTTONS_BLOCKED.store(blocked, Ordering::Relaxed);
    let val = if blocked { "1" } else { "0" };
    if let Err(err) = std::fs::write(BUTTONS_BLOCKED_FILE, val) {
        log(format_args!("buttons_blocked persist: {err}"));
    }
}

fn load_buttons_blocked() {
    if let Ok(text) = std::fs::read_to_string(BUTTONS_BLOCKED_FILE) {
        let blocked = matches!(text.trim(), "1" | "true" | "yes");
        BUTTONS_BLOCKED.store(blocked, Ordering::Relaxed);
        if blocked {
            log(format_args!("buttons: child lock active"));
        }
    }
}
const MONOTONIC_EVERY: Duration = Duration::from_secs(3600);
const VOLUME_STEP: i8 = 1;
/// The action button held this long brings up the Wi-Fi setup network,
/// or takes it down, as on the stock speaker.
const SETUP_HOLD: Duration = Duration::from_secs(5);

/// What the buttons do to the volume and Wi-Fi, which are not this crate's.
pub struct Keys {
    pub step_volume: Arc<dyn Fn(i8) + Send + Sync>,
    pub set_volume: Box<dyn Fn(u8) + Send>,
    /// The action button was held: the setup network goes up or down.
    pub setup: Arc<dyn Fn() + Send + Sync>,
}

/// Follows the buttons. `sounding.playing` says the player plays: the action button
/// stops it, and otherwise asks for a phrase on `listen`, as the stock
/// speaker does. The microphone button shows on `ring`.
pub fn follow_buttons(
    keys: Keys,
    mute: Arc<MicMute>,
    speaker: Arc<dyn Speaker>,
    sounding: Arc<Sounding>,
    listen: mpsc::UnboundedSender<()>,
    ring: Arc<Ring>,
) {
    let Keys {
        step_volume: step,
        set_volume,
        setup,
    } = keys;
    load_buttons_blocked();
    let spec = profile::active();
    let keys_dev = buttons::keys_device(spec.default_keys_dev);
    let mute_dev = buttons::mute_device(spec.default_mute_dev);
    log(format_args!(
        "platform: {} (keys {keys_dev}, mute {mute_dev})",
        spec.device_type
    ));
    let muted = mute.clone();
    let mute_speaker = speaker.clone();
    let is_lite = spec.model == profile::ResolvedModel::YandexMicro;
    let stop_on_mute = is_lite;
    let held = Arc::new(AtomicU64::new(0));
    let action_held = Arc::new(AtomicU64::new(0));
    let mut limiter = buttons::ClickLimiter::default();
    let mut pad = buttons::Pad::default();
    let mut level_before = None;
    buttons::follow(
        keys_dev,
        move |press| {
            let now = std::time::Instant::now();
            if matches!(
                press,
                buttons::Press::VolumeUp | buttons::Press::VolumeDown | buttons::Press::Action
            ) {
                if !limiter.allow_press(now) {
                    log(format_args!("buttons: dropped burst/bounce {press:?}"));
                    return;
                }
                if is_lite && pad.suppressed(now) {
                    return;
                }
                let playing = sounding.playing.load(Ordering::Relaxed);
                if is_lite
                    && playing
                    && let Some(gesture) = pad.observe(press, now)
                {
                    held.fetch_add(1, Ordering::SeqCst);
                    action_held.fetch_add(1, Ordering::SeqCst);
                    if buttons_blocked() {
                        return;
                    }
                    let switch = match gesture {
                        buttons::Gesture::SwipeRight | buttons::Gesture::ActionDoubleClick => {
                            Command::Next
                        }
                        buttons::Gesture::SwipeLeft => Command::Previous,
                    };
                    log(format_args!("buttons: gesture {gesture:?}"));
                    // A swipe begins on a volume key, which has moved the level.
                    if gesture != buttons::Gesture::ActionDoubleClick
                        && let Some(level) = level_before.take()
                    {
                        set_volume(level);
                    }
                    let _ = speaker.run(switch, By::Button);
                    return;
                }
            }
            match press {
                buttons::Press::VolumeUp | buttons::Press::VolumeDown => {
                    if buttons_blocked() {
                        log(format_args!("buttons: volume ignored (blocked)"));
                        return;
                    }
                    let delta = if press == buttons::Press::VolumeUp {
                        VOLUME_STEP
                    } else {
                        -VOLUME_STEP
                    };
                    if is_lite {
                        level_before = volume_now(Path::new(QUASAR_DATA)).ok().map(|(l, _)| l);
                    }
                    let step = step.clone();
                    let (delay, every) = (buttons::REPEAT_DELAY, buttons::REPEAT_EVERY);
                    buttons::repeat(&held, delay, every, move || step(delta));
                }
                buttons::Press::VolumeReleased => {
                    held.fetch_add(1, Ordering::SeqCst);
                }
                buttons::Press::ActionReleased => {
                    action_held.fetch_add(1, Ordering::SeqCst);
                }
                buttons::Press::Action => {
                    let held = setup.clone();
                    buttons::after_hold(&action_held, SETUP_HOLD, move || {
                        log(format_args!("buttons: action held"));
                        held();
                    });
                    if buttons_blocked() {
                        log(format_args!("buttons: action ignored (blocked)"));
                        return;
                    }
                    // Closed only when stationd is going down.
                    if !muted.muted()
                        && !sounding.playing.load(Ordering::Relaxed)
                        && listen.send(()).is_ok()
                    {
                        return;
                    }
                    let playing = sounding.playing.load(Ordering::Relaxed);
                    let speaker = speaker.clone();
                    let stop = move || {
                        let _ = speaker.run(Command::Stop, By::Button);
                        if playing {
                            let _ = speaker.run(Command::StopPlayer, By::Button);
                        }
                    };
                    if is_lite && playing {
                        pad.tapped(stop);
                    } else {
                        stop();
                    }
                }
                _ => {}
            }
        },
        None,
    );
    let follower = mute.clone();
    buttons::follow(
        mute_dev,
        move |press| {
            if press == buttons::Press::MuteRead {
                return ring.mute(follower.muted());
            }
            if let Some(muted) = follower.follow(press) {
                log(format_args!(
                    "microphones {}",
                    if muted { "off" } else { "on" }
                ));
                if muted && stop_on_mute {
                    let _ = mute_speaker.run(Command::Stop, By::Button);
                }
                ring.flash(if muted { Flash::Mute } else { Flash::Unmute });
                ring.mute(muted);
            }
        },
        Some(mute),
    );
}

/// Keeps [`MONOTONIC_TIME`] behind the clock.
pub async fn keep_monotonic_time() {
    loop {
        // On flash: a stalled write must not hold a runtime worker.
        let saved =
            tokio::task::spawn_blocking(|| save_time(Path::new(MONOTONIC_TIME), SystemTime::now()))
                .await;
        if let Ok(Err(err)) = saved {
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
