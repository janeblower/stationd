//! The speaker's buttons, read where maind read them: the touch keys on
//! `event3` (awinic_sar) and the microphone switch on `event2` (gpio-keys).

use std::fs::File;
use std::io::{self, Read};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use crate::journal::log;

pub const KEYS: &str = "/dev/input/event3";
pub const MUTE: &str = "/dev/input/event2";

const EV_KEY: u16 = 1;
const EV_SW: u16 = 5;
const KEY_MUTE: u16 = 113;
const KEY_VOLUMEDOWN: u16 = 114;
const KEY_VOLUMEUP: u16 = 115;
const KEY_VOICECOMMAND: u16 = 582;
const SW_MUTE_DEVICE: u16 = 14;
const PRESSED: i32 = 1;
const RELEASED: i32 = 0;
/// A held volume key repeats after this, then every [`REPEAT_EVERY`];
/// maind's own timings are not in its config.
pub const REPEAT_DELAY: Duration = Duration::from_millis(400);
pub const REPEAT_EVERY: Duration = Duration::from_millis(150);
/// Enough to go from silent to loudest; a lost release stops there.
const REPEATS: usize = 10;
/// `struct input_event` on aarch64: a 16-byte timeval, type, code, value.
const EVENT_SIZE: usize = 24;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Press {
    VolumeUp,
    VolumeDown,
    Action,
    /// The microphone button; the switch, when it reports, says the state.
    MuteKey,
    MuteSwitch(bool),
    /// A volume key let go.
    VolumeReleased,
    ActionReleased,
    /// The microphones' state read at start: see [`MicMute::muted`].
    MuteRead,
}

/// The press in one `input_event`, if it is one of ours.
pub fn press(event: &[u8; EVENT_SIZE]) -> Option<Press> {
    let kind = u16::from_ne_bytes([event[16], event[17]]);
    let code = u16::from_ne_bytes([event[18], event[19]]);
    let value = i32::from_ne_bytes([event[20], event[21], event[22], event[23]]);
    match (kind, code) {
        (EV_SW, SW_MUTE_DEVICE) => Some(Press::MuteSwitch(value != 0)),
        (EV_KEY, KEY_VOLUMEUP | KEY_VOLUMEDOWN) if value == RELEASED => Some(Press::VolumeReleased),
        (EV_KEY, KEY_VOICECOMMAND) if value == RELEASED => Some(Press::ActionReleased),
        (EV_KEY, _) if value != PRESSED => None,
        (EV_KEY, KEY_VOLUMEUP) => Some(Press::VolumeUp),
        (EV_KEY, KEY_VOLUMEDOWN) => Some(Press::VolumeDown),
        (EV_KEY, KEY_VOICECOMMAND) => Some(Press::Action),
        (EV_KEY, KEY_MUTE) => Some(Press::MuteKey),
        _ => None,
    }
}

/// Whether the microphones are off, by the mute button.
#[derive(Default)]
pub struct MicMute {
    muted: AtomicBool,
    /// Once the switch has spoken, a key press no longer toggles.
    switch: AtomicBool,
}

impl MicMute {
    pub fn muted(&self) -> bool {
        self.muted.load(Ordering::Relaxed)
    }

    /// Follows a mute press; returns the state if it changed.
    pub fn follow(&self, press: Press) -> Option<bool> {
        let now = match press {
            Press::MuteSwitch(on) => {
                self.switch.store(true, Ordering::Relaxed);
                on
            }
            Press::MuteKey if !self.switch.load(Ordering::Relaxed) => !self.muted(),
            _ => return None,
        };
        (self.muted.swap(now, Ordering::Relaxed) != now).then_some(now)
    }

    /// The switch's state at start, read from the device. It does not stop
    /// the key from toggling: a switch that never moves reads off too.
    pub fn read_switch(&self, device: &File) {
        match switch_on(device) {
            Ok(on) => self.muted.store(on, Ordering::Relaxed),
            Err(err) => log(format_args!("buttons: mute switch: {err}")),
        }
    }
}

#[cfg(target_os = "linux")]
fn switch_on(device: &File) -> io::Result<bool> {
    use std::os::fd::AsRawFd;
    const BYTES: usize = 8;
    // EVIOCGSW(len) = _IOC(_IOC_READ, 'E', 0x1b, len).
    const EVIOCGSW: u64 = (2 << 30) | ((BYTES as u64) << 16) | ((b'E' as u64) << 8) | 0x1b;
    let mut bits = [0u8; BYTES];
    // SAFETY: the fd is open for the call and `bits` holds the `BYTES` the
    // request says the kernel may write.
    let r = unsafe { libc::ioctl(device.as_raw_fd(), EVIOCGSW as _, bits.as_mut_ptr()) };
    if r < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(bits[usize::from(SW_MUTE_DEVICE / 8)] & (1 << (SW_MUTE_DEVICE % 8)) != 0)
}

#[cfg(not(target_os = "linux"))]
fn switch_on(_: &File) -> io::Result<bool> {
    Err(io::Error::from(io::ErrorKind::Unsupported))
}

/// Does `act` at once and, until `held` moves on (the key is let go), again
/// after `delay` and every `every`.
pub fn repeat(
    held: &Arc<AtomicU64>,
    delay: Duration,
    every: Duration,
    act: impl Fn() + Send + 'static,
) {
    let press = held.fetch_add(1, Ordering::SeqCst) + 1;
    let held = held.clone();
    let spawned = std::thread::Builder::new()
        .name("buttons repeat".into())
        .spawn(move || {
            act();
            std::thread::sleep(delay);
            for _ in 0..REPEATS {
                if held.load(Ordering::SeqCst) != press {
                    return;
                }
                act();
                std::thread::sleep(every);
            }
        });
    if let Err(err) = spawned {
        log(format_args!("buttons: {err}"));
    }
}

/// Does `act` once `after` has passed, unless `held` moved on (the key was
/// let go) by then.
pub fn after_hold(held: &Arc<AtomicU64>, after: Duration, act: impl FnOnce() + Send + 'static) {
    let press = held.fetch_add(1, Ordering::SeqCst) + 1;
    let held = held.clone();
    let spawned = std::thread::Builder::new()
        .name("buttons hold".into())
        .spawn(move || {
            std::thread::sleep(after);
            if held.load(Ordering::SeqCst) == press {
                act();
            }
        });
    if let Err(err) = spawned {
        log(format_args!("buttons: {err}"));
    }
}

/// Hands each press on `device` to `on_press` until the device fails.
pub fn read(mut device: File, mut on_press: impl FnMut(Press)) -> io::Result<()> {
    let mut event = [0u8; EVENT_SIZE];
    loop {
        device.read_exact(&mut event)?;
        if let Some(p) = press(&event) {
            on_press(p);
        }
    }
}

/// Reads `path` on a thread of its own for good.
pub fn follow(
    path: &'static str,
    on_press: impl FnMut(Press) + Send + 'static,
    mute: Option<Arc<MicMute>>,
) {
    let spawned = std::thread::Builder::new()
        .name(format!("buttons {path}"))
        .spawn(move || {
            let mut on_press = on_press;
            let device = match File::open(path) {
                Ok(device) => device,
                Err(err) => return log(format_args!("buttons {path}: {err}")),
            };
            if let Some(mute) = mute {
                mute.read_switch(&device);
                on_press(Press::MuteRead);
            }
            if let Err(err) = read(device, on_press) {
                log(format_args!("buttons {path}: {err}"));
            }
        });
    if let Err(err) = spawned {
        log(format_args!("buttons {path}: {err}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(kind: u16, code: u16, value: i32) -> [u8; EVENT_SIZE] {
        let mut e = [0u8; EVENT_SIZE];
        e[16..18].copy_from_slice(&kind.to_ne_bytes());
        e[18..20].copy_from_slice(&code.to_ne_bytes());
        e[20..24].copy_from_slice(&value.to_ne_bytes());
        e
    }

    #[test]
    fn reads_presses_not_releases() {
        assert_eq!(press(&event(EV_KEY, 115, 1)), Some(Press::VolumeUp));
        assert_eq!(press(&event(EV_KEY, 114, 1)), Some(Press::VolumeDown));
        assert_eq!(press(&event(EV_KEY, 582, 1)), Some(Press::Action));
        assert_eq!(press(&event(EV_KEY, 113, 1)), Some(Press::MuteKey));
        assert_eq!(press(&event(EV_KEY, 115, 0)), Some(Press::VolumeReleased));
        assert_eq!(press(&event(EV_KEY, 582, 0)), Some(Press::ActionReleased));
        assert_eq!(press(&event(EV_KEY, 115, 2)), None);
        assert_eq!(press(&event(EV_SW, 14, 1)), Some(Press::MuteSwitch(true)));
        assert_eq!(press(&event(EV_SW, 14, 0)), Some(Press::MuteSwitch(false)));
        assert_eq!(press(&event(0, 0, 0)), None);
    }

    #[test]
    fn a_held_key_repeats_until_let_go() {
        let held = Arc::new(AtomicU64::new(0));
        let count = Arc::new(AtomicU64::new(0));
        let counted = count.clone();
        let ms = Duration::from_millis;
        repeat(&held, ms(40), ms(10), move || {
            counted.fetch_add(1, Ordering::SeqCst);
        });
        std::thread::sleep(ms(20));
        assert_eq!(count.load(Ordering::SeqCst), 1, "once, then a pause");
        std::thread::sleep(ms(60));
        held.fetch_add(1, Ordering::SeqCst);
        let after = count.load(Ordering::SeqCst);
        assert!(after >= 3, "repeated: {after}");
        std::thread::sleep(ms(40));
        assert!(
            count.load(Ordering::SeqCst) <= after + 1,
            "stops when let go"
        );
    }

    #[test]
    fn a_hold_acts_only_if_not_let_go() {
        let held = Arc::new(AtomicU64::new(0));
        let ms = Duration::from_millis;
        let (tx, rx) = std::sync::mpsc::channel();
        let short = tx.clone();
        after_hold(&held, ms(30), move || short.send("short").unwrap());
        held.fetch_add(1, Ordering::SeqCst);
        after_hold(&held, ms(30), move || tx.send("long").unwrap());
        assert_eq!(rx.recv_timeout(ms(500)), Ok("long"));
        assert!(
            rx.recv_timeout(ms(60)).is_err(),
            "the short press did nothing"
        );
    }

    #[test]
    fn the_key_toggles_until_the_switch_reports() {
        let mute = MicMute::default();
        assert_eq!(mute.follow(Press::MuteKey), Some(true));
        assert_eq!(mute.follow(Press::MuteKey), Some(false));
        assert_eq!(mute.follow(Press::MuteKey), Some(true));
        assert_eq!(mute.follow(Press::MuteSwitch(true)), None);
        assert_eq!(mute.follow(Press::MuteKey), None);
        assert_eq!(mute.follow(Press::MuteSwitch(false)), Some(false));
        assert!(!mute.muted());
        assert_eq!(mute.follow(Press::VolumeUp), None);
    }

    #[test]
    fn reads_events_off_a_stream() {
        let mut bytes = Vec::new();
        bytes.extend(event(EV_KEY, 115, 1));
        bytes.extend(event(EV_KEY, 115, 0));
        bytes.extend(event(EV_KEY, 582, 1));
        let path = std::env::temp_dir().join(format!("stationd-ev-{}", uuid::Uuid::new_v4()));
        std::fs::write(&path, bytes).unwrap();
        let mut seen = Vec::new();
        let end = read(File::open(&path).unwrap(), |p| seen.push(p)).unwrap_err();
        assert_eq!(end.kind(), io::ErrorKind::UnexpectedEof);
        assert_eq!(
            seen,
            [Press::VolumeUp, Press::VolumeReleased, Press::Action]
        );
        let _ = std::fs::remove_file(path);
    }
}
