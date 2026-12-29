//! The speaker's buttons, read where maind read them: the touch keys on
//! `event3` (awinic_sar) and the microphone switch on `event2` (gpio-keys).

use std::collections::VecDeque;
use std::fs::File;
use std::io::{self, Read};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use stationd_helpers::journal::log;

pub const KEYS: &str = "/dev/input/event3";
pub const MUTE: &str = "/dev/input/event2";

/// Input device driver names for touch keys (Station Lite & Station Midi).
const KEYS_DRIVERS: &[&str] = &["sar0_pad0", "aw9610x_sar", "awinic_sar"];
/// Input device driver names for the mute button / switch.
const MUTE_DRIVERS: &[&str] = &["gpio-keys-filter", "gpio-keys"];

/// Finds `/dev/input/eventN` whose `/sys/class/input/eventN/device/name`
/// matches one of `drivers`; returns `fallback` if none is found.
pub fn discover_in(sys_input: &Path, drivers: &[&str], fallback: &str) -> String {
    let Ok(entries) = std::fs::read_dir(sys_input) else {
        return fallback.to_owned();
    };
    let mut events: Vec<String> = entries
        .filter_map(|e| e.ok())
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|name| {
            name.strip_prefix("event")
                .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        })
        .collect();
    events.sort_by_key(|name| {
        name.strip_prefix("event")
            .and_then(|n| n.parse::<u32>().ok())
            .unwrap_or(u32::MAX)
    });
    for driver in drivers {
        for event in &events {
            let name_path = sys_input.join(event).join("device/name");
            if let Ok(actual) = std::fs::read_to_string(&name_path)
                && actual.trim() == *driver
            {
                return format!("/dev/input/{event}");
            }
        }
    }
    fallback.to_owned()
}

/// Discovers the touch keys input device path for the active speaker.
pub fn keys_device(fallback: &str) -> String {
    discover_in(Path::new("/sys/class/input"), KEYS_DRIVERS, fallback)
}

/// Discovers the mute button / switch input device path for the active speaker.
pub fn mute_device(fallback: &str) -> String {
    discover_in(Path::new("/sys/class/input"), MUTE_DRIVERS, fallback)
}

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
    press_with_mute_mode(
        event,
        stationd_core::legacy::profile::active().mute_key_is_state,
    )
}

/// Like [`press`], with explicit `mute_key_is_state` for testing both hardware modes:
/// - `false` (Station Midi): `KEY_MUTE` press toggles mute unless `SW_MUTE_DEVICE` spoke.
/// - `true` (Station Lite `btn_mute_state`): `KEY_MUTE` value 1 = muted, value 0 = unmuted.
pub fn press_with_mute_mode(event: &[u8; EVENT_SIZE], mute_key_is_state: bool) -> Option<Press> {
    let kind = u16::from_ne_bytes([event[16], event[17]]);
    let code = u16::from_ne_bytes([event[18], event[19]]);
    let value = i32::from_ne_bytes([event[20], event[21], event[22], event[23]]);
    match (kind, code) {
        (EV_SW, SW_MUTE_DEVICE) => Some(Press::MuteSwitch(value != 0)),
        (EV_KEY, KEY_MUTE) if mute_key_is_state && (value == PRESSED || value == RELEASED) => {
            Some(Press::MuteSwitch(value == PRESSED))
        }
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
        if stationd_core::legacy::profile::active().mute_key_is_state {
            match key_mute_on(device) {
                Ok(on) => {
                    self.muted.store(on, Ordering::Relaxed);
                    self.switch.store(true, Ordering::Relaxed);
                }
                Err(err) => log(format_args!("buttons: mute key state: {err}")),
            }
            return;
        }
        match switch_on(device) {
            Ok(on) => self.muted.store(on, Ordering::Relaxed),
            Err(err) => log(format_args!("buttons: mute switch: {err}")),
        }
    }
}

#[cfg(target_os = "linux")]
fn key_mute_on(device: &File) -> io::Result<bool> {
    use std::os::fd::AsRawFd;
    const BYTES: usize = 96;
    // EVIOCGKEY(len) = _IOC(_IOC_READ, 'E', 0x18, len).
    const EVIOCGKEY: u64 = (2 << 30) | ((BYTES as u64) << 16) | ((b'E' as u64) << 8) | 0x18;
    let mut bits = [0u8; BYTES];
    // SAFETY: the fd is open and `bits` has `BYTES` capacity.
    let r = unsafe { libc::ioctl(device.as_raw_fd(), EVIOCGKEY as _, bits.as_mut_ptr()) };
    if r < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(bits[usize::from(KEY_MUTE / 8)] & (1 << (KEY_MUTE % 8)) != 0)
}

#[cfg(not(target_os = "linux"))]
fn key_mute_on(_: &File) -> io::Result<bool> {
    Err(io::Error::from(io::ErrorKind::Unsupported))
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
    path: impl Into<String>,
    on_press: impl FnMut(Press) + Send + 'static,
    mute: Option<Arc<MicMute>>,
) {
    let path = path.into();
    let thread_name = format!("buttons {path}");
    let spawned = std::thread::Builder::new()
        .name(thread_name)
        .spawn(move || {
            let mut on_press = on_press;
            let device = match File::open(&path) {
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
        log(format_args!("buttons: {err}"));
    }
}

/// Stock `maind` `ButtonsClickLimiter` (`buttons_click_limiter.cpp`):
/// suppresses capacitive touch floods (`numEventsThreshold = 10` per
/// `slidingWindowPeriodMs = 1000`) and bounce clicks (`minDelayBetweenClicksMs`).
#[derive(Debug, Clone)]
pub struct ClickLimiter {
    window: Duration,
    max_events: usize,
    min_delay: Duration,
    recent: VecDeque<Instant>,
    last_accepted: Option<Instant>,
}

impl Default for ClickLimiter {
    fn default() -> Self {
        Self {
            window: Duration::from_millis(1000),
            max_events: 10,
            min_delay: Duration::from_millis(50),
            recent: VecDeque::with_capacity(16),
            last_accepted: None,
        }
    }
}

impl ClickLimiter {
    pub fn with_limits(window: Duration, max_events: usize, min_delay: Duration) -> Self {
        Self {
            window,
            max_events: max_events.max(1),
            min_delay,
            recent: VecDeque::with_capacity(max_events + 2),
            last_accepted: None,
        }
    }

    /// Returns `true` when a press at `now` is allowed; `false` when dropped
    /// as a burst flood or inter-click bounce.
    pub fn allow_press(&mut self, now: Instant) -> bool {
        while let Some(&oldest) = self.recent.front() {
            if now.saturating_duration_since(oldest) >= self.window {
                self.recent.pop_front();
            } else {
                break;
            }
        }
        self.recent.push_back(now);
        if self.recent.len() > self.max_events {
            return false;
        }
        if let Some(prev) = self.last_accepted
            && now.saturating_duration_since(prev) < self.min_delay
        {
            return false;
        }
        self.last_accepted = Some(now);
        true
    }
}

/// High-level capacitive touch gestures ported from `maind`'s `SwipeManager`
/// (`quasar.cfg` `maind.buttonsSettings`):
/// - `buttonNextPressTimeout = 250 ms`
/// - `ignoreActionsAfterSwipeThreshold = 300 ms`
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gesture {
    /// Swipe Vol− → Action → Vol+ across the top panel (next track).
    SwipeRight,
    /// Swipe Vol+ → Action → Vol− across the top panel (previous track).
    SwipeLeft,
    /// Two taps on Action within `next_press_timeout` (skip / next track).
    ActionDoubleClick,
}

/// Recognizes capacitive touch swipes and double-clicks across Station Lite's
/// 3-button linear pad (`VolumeDown`, `Action`, `VolumeUp`).
#[derive(Debug, Clone)]
pub struct TouchGestures {
    next_press_timeout: Duration,
    ignore_after_swipe: Duration,
    history: VecDeque<(Press, Instant)>,
    last_action: Option<Instant>,
    suppress_until: Option<Instant>,
}

impl Default for TouchGestures {
    fn default() -> Self {
        Self {
            next_press_timeout: Duration::from_millis(250),
            ignore_after_swipe: Duration::from_millis(300),
            history: VecDeque::with_capacity(4),
            last_action: None,
            suppress_until: None,
        }
    }
}

impl TouchGestures {
    /// Whether normal single-button actions should be suppressed because a
    /// swipe just completed (`ignoreActionsAfterSwipeThreshold`).
    pub fn suppressed(&self, now: Instant) -> bool {
        self.suppress_until.is_some_and(|until| now < until)
    }

    /// Feeds a button press at `now` and returns a recognized [`Gesture`], if any.
    pub fn observe(&mut self, press: Press, now: Instant) -> Option<Gesture> {
        if !matches!(press, Press::VolumeDown | Press::Action | Press::VolumeUp) {
            return None;
        }
        if let Some(&(_, last_t)) = self.history.back()
            && now.saturating_duration_since(last_t) > self.next_press_timeout
        {
            self.history.clear();
        }
        if self.history.len() == 3 {
            self.history.pop_front();
        }
        self.history.push_back((press, now));

        if self.history.len() == 3 {
            let seq = [self.history[0].0, self.history[1].0, self.history[2].0];
            if seq == [Press::VolumeDown, Press::Action, Press::VolumeUp] {
                self.history.clear();
                self.last_action = None;
                self.suppress_until = Some(now + self.ignore_after_swipe);
                return Some(Gesture::SwipeRight);
            }
            if seq == [Press::VolumeUp, Press::Action, Press::VolumeDown] {
                self.history.clear();
                self.last_action = None;
                self.suppress_until = Some(now + self.ignore_after_swipe);
                return Some(Gesture::SwipeLeft);
            }
        }

        if press == Press::Action {
            if let Some(prev) = self.last_action
                && now.saturating_duration_since(prev) <= self.next_press_timeout
            {
                self.last_action = None;
                self.history.clear();
                return Some(Gesture::ActionDoubleClick);
            }
            self.last_action = Some(now);
        } else {
            self.last_action = None;
        }
        None
    }
}

/// Longer than a gesture waits for its next touch.
const TAP_WAIT: Duration = Duration::from_millis(300);

/// The touch pad while something plays, when a touch may be a part of a
/// gesture: a tap on Action takes effect only once no gesture came of it.
#[derive(Default)]
pub struct Pad {
    gestures: TouchGestures,
    tap: Arc<AtomicU64>,
}

impl Pad {
    pub fn suppressed(&self, now: Instant) -> bool {
        self.gestures.suppressed(now)
    }

    /// The gesture `press` completes, which calls the pending tap off.
    pub fn observe(&mut self, press: Press, now: Instant) -> Option<Gesture> {
        let gesture = self.gestures.observe(press, now)?;
        self.tap.fetch_add(1, Ordering::SeqCst);
        Some(gesture)
    }

    pub fn tapped(&self, act: impl FnOnce() + Send + 'static) {
        after_hold(&self.tap, TAP_WAIT, act);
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
        assert_eq!(
            press_with_mute_mode(&event(EV_KEY, 113, 1), true),
            Some(Press::MuteSwitch(true))
        );
        assert_eq!(
            press_with_mute_mode(&event(EV_KEY, 113, 0), true),
            Some(Press::MuteSwitch(false))
        );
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

    #[test]
    fn discovers_station_lite_and_midi_input_devices_by_driver_name() {
        let dir = std::env::temp_dir().join(format!("stationd-input-{}", uuid::Uuid::new_v4()));
        // Station Lite layout: event0 = gpio-keys-filter, event1 = sar0_pad0
        let ev0 = dir.join("event0/device");
        let ev1 = dir.join("event1/device");
        std::fs::create_dir_all(&ev0).unwrap();
        std::fs::create_dir_all(&ev1).unwrap();
        std::fs::write(ev0.join("name"), "gpio-keys-filter\n").unwrap();
        std::fs::write(ev1.join("name"), "sar0_pad0\n").unwrap();
        assert_eq!(discover_in(&dir, MUTE_DRIVERS, MUTE), "/dev/input/event0");
        assert_eq!(discover_in(&dir, KEYS_DRIVERS, KEYS), "/dev/input/event1");
        std::fs::remove_dir_all(&dir).unwrap();

        // Station Midi layout: event2 = gpio-keys, event3 = awinic_sar
        let ev2 = dir.join("event2/device");
        let ev3 = dir.join("event3/device");
        std::fs::create_dir_all(&ev2).unwrap();
        std::fs::create_dir_all(&ev3).unwrap();
        std::fs::write(ev2.join("name"), "gpio-keys\n").unwrap();
        std::fs::write(ev3.join("name"), "awinic_sar\n").unwrap();
        assert_eq!(
            discover_in(&dir, MUTE_DRIVERS, "/dev/input/event0"),
            "/dev/input/event2"
        );
        assert_eq!(
            discover_in(&dir, KEYS_DRIVERS, "/dev/input/event1"),
            "/dev/input/event3"
        );
        std::fs::remove_dir_all(&dir).unwrap();

        // Fallback when sysfs is missing
        assert_eq!(
            discover_in(&dir, MUTE_DRIVERS, "/dev/input/event0"),
            "/dev/input/event0"
        );
    }

    #[test]
    fn click_limiter_drops_floods_and_bounces() {
        let mut lim =
            ClickLimiter::with_limits(Duration::from_millis(1000), 3, Duration::from_millis(50));
        let t0 = Instant::now();
        assert!(lim.allow_press(t0));
        assert!(!lim.allow_press(t0 + Duration::from_millis(20)));
        assert!(lim.allow_press(t0 + Duration::from_millis(100)));
        assert!(!lim.allow_press(t0 + Duration::from_millis(200)));
        assert!(lim.allow_press(t0 + Duration::from_millis(1500)));
    }

    #[test]
    fn touch_gestures_detect_swipes_double_click_and_post_swipe_guard() {
        let mut g = TouchGestures::default();
        let t0 = Instant::now();
        assert_eq!(g.observe(Press::VolumeDown, t0), None);
        assert_eq!(
            g.observe(Press::Action, t0 + Duration::from_millis(80)),
            None
        );
        assert_eq!(
            g.observe(Press::VolumeUp, t0 + Duration::from_millis(160)),
            Some(Gesture::SwipeRight)
        );
        assert!(g.suppressed(t0 + Duration::from_millis(250)));
        assert!(!g.suppressed(t0 + Duration::from_millis(500)));

        let t1 = t0 + Duration::from_millis(600);
        assert_eq!(g.observe(Press::VolumeUp, t1), None);
        assert_eq!(
            g.observe(Press::Action, t1 + Duration::from_millis(70)),
            None
        );
        assert_eq!(
            g.observe(Press::VolumeDown, t1 + Duration::from_millis(140)),
            Some(Gesture::SwipeLeft)
        );

        let t2 = t1 + Duration::from_millis(600);
        assert_eq!(g.observe(Press::Action, t2), None);
        assert_eq!(
            g.observe(Press::Action, t2 + Duration::from_millis(180)),
            Some(Gesture::ActionDoubleClick)
        );
    }

    #[test]
    fn a_tap_waits_for_the_gesture_it_may_begin() {
        let stops = Arc::new(AtomicU64::new(0));
        let touch = |pad: &mut Pad, press, at| {
            let gesture = pad.observe(press, at);
            if gesture.is_none() && press == Press::Action {
                let stops = stops.clone();
                pad.tapped(move || {
                    stops.fetch_add(1, Ordering::SeqCst);
                });
            }
            gesture
        };
        let mut pad = Pad::default();
        let t = Instant::now();
        let after = |ms| t + Duration::from_millis(ms);
        assert_eq!(touch(&mut pad, Press::VolumeDown, t), None);
        assert_eq!(touch(&mut pad, Press::Action, after(80)), None);
        let swipe = touch(&mut pad, Press::VolumeUp, after(160));
        assert_eq!(swipe, Some(Gesture::SwipeRight));
        assert_eq!(touch(&mut pad, Press::Action, after(900)), None);
        let twice = touch(&mut pad, Press::Action, after(1000));
        assert_eq!(twice, Some(Gesture::ActionDoubleClick));
        std::thread::sleep(TAP_WAIT * 2);
        assert_eq!(stops.load(Ordering::SeqCst), 0, "a gesture stops nothing");

        assert_eq!(touch(&mut pad, Press::Action, after(5000)), None);
        std::thread::sleep(TAP_WAIT * 2);
        assert_eq!(stops.load(Ordering::SeqCst), 1);
    }
}
