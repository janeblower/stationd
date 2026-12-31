//! The speaker's buttons: the touch pad and the switch of the microphones.

use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::Instant;

use stationd_core::{Profile, Sounding};
use stationd_helpers::journal::log;
use tokio::sync::{mpsc, watch};

use crate::pad::{Pad, Touch};

const SYS_INPUT: &str = "/sys/class/input";
/// The stock firmware keeps the child lock here too.
const BLOCKED_FILE: &str = "/data/quasar/data/button_click_prohibited";

const EV_KEY: u16 = 1;
const EV_SW: u16 = 5;
const KEY_MUTE: u16 = 113;
const KEY_VOLUMEDOWN: u16 = 114;
const KEY_VOLUMEUP: u16 = 115;
const KEY_VOICECOMMAND: u16 = 582;
const SW_MUTE_DEVICE: u16 = 14;
const PRESSED: i32 = 1;
const RELEASED: i32 = 0;
/// `struct input_event` on aarch64: a 16-byte timeval, type, code, value.
const EVENT_SIZE: usize = 24;

/// What a person did with the buttons.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Act {
    Volume(i8),
    /// A swipe began on a volume key: back to the level before it.
    VolumeBack,
    Action,
    Next,
    Previous,
    /// The action button held for the setup network.
    SetupHeld,
    MicOff(bool),
}

pub struct Buttons {
    blocked: Arc<AtomicBool>,
    mic_off: watch::Sender<bool>,
    /// Without any buttons too, the receiver must not see the end.
    _acts: mpsc::UnboundedSender<Act>,
}

impl Buttons {
    /// Off a speaker nothing is ever pressed.
    pub fn start(
        p: &'static Profile,
        s: watch::Receiver<Sounding>,
    ) -> (Self, mpsc::UnboundedReceiver<Act>) {
        let (acts, pressed) = mpsc::unbounded_channel();
        let blocked = std::fs::read_to_string(BLOCKED_FILE)
            .is_ok_and(|text| matches!(text.trim(), "1" | "true" | "yes"));
        let buttons = Self {
            blocked: Arc::new(blocked.into()),
            mic_off: watch::Sender::new(false),
            _acts: acts.clone(),
        };
        let devices = find(Path::new(SYS_INPUT));
        log(format_args!("buttons: {devices:?}, blocked: {blocked}"));
        let state_key = p.buttons.mute_is_state;
        let (tx, presses) = channel();
        for path in devices {
            match File::open(&path) {
                Ok(device) => {
                    if mics_off(&device, state_key) {
                        buttons.mic_off.send_replace(true);
                    }
                    let presses = tx.clone();
                    let name = path.display().to_string();
                    thread(move || {
                        let end = read(device, state_key, &presses);
                        log(format_args!("buttons: {name}: {end:?}"));
                    });
                }
                Err(err) => log(format_args!("buttons: {}: {err}", path.display())),
            }
        }
        let follower = Follower {
            pad: Pad::new(p.buttons.gestures),
            switch: false,
            blocked: buttons.blocked.clone(),
            mic_off: buttons.mic_off.clone(),
            acts,
        };
        thread(move || follower.run(&presses, &s));
        (buttons, pressed)
    }

    /// Whether the microphones are switched off.
    pub fn mic_off(&self) -> watch::Receiver<bool> {
        self.mic_off.subscribe()
    }

    /// The child lock: no button acts but the microphones' own. It outlives a
    /// restart.
    pub fn block(&self, on: bool) {
        self.blocked.store(on, Ordering::Relaxed);
        let bytes = if on { b"1" } else { b"0" };
        if let Err(err) = stationd_helpers::fs::write_atomic(Path::new(BLOCKED_FILE), bytes, false)
        {
            log(format_args!("buttons: {BLOCKED_FILE}: {err}"));
        }
    }
}

fn thread(run: impl FnOnce() + Send + 'static) {
    let spawned = std::thread::Builder::new()
        .name("buttons".into())
        .spawn(run);
    if let Err(err) = spawned {
        log(format_args!("buttons: {err}"));
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Press {
    Pad(Touch),
    /// The microphones' button; the switch, when it reports, says the state.
    MuteKey,
    MuteSwitch(bool),
}

struct Follower {
    pad: Pad,
    /// Once the switch has spoken, the key no longer toggles.
    switch: bool,
    blocked: Arc<AtomicBool>,
    mic_off: watch::Sender<bool>,
    acts: mpsc::UnboundedSender<Act>,
}

impl Follower {
    fn run(mut self, presses: &Receiver<Press>, sounding: &watch::Receiver<Sounding>) {
        loop {
            let press = match self.pad.due() {
                Some(at) => presses.recv_timeout(at.saturating_duration_since(Instant::now())),
                None => presses.recv().map_err(RecvTimeoutError::from),
            };
            if press == Err(RecvTimeoutError::Disconnected) {
                return;
            }
            self.step(press.ok(), sounding.borrow().playing, Instant::now());
        }
    }

    fn step(&mut self, press: Option<Press>, playing: bool, now: Instant) {
        let mut acts = self.pad.tick(now);
        match press {
            Some(Press::Pad(touch)) => acts.extend(self.pad.event(touch, playing, now)),
            Some(mute) => self.mute(mute),
            None => {}
        }
        if self.blocked.load(Ordering::Relaxed) {
            return;
        }
        for act in acts {
            let _ = self.acts.send(act);
        }
    }

    fn mute(&mut self, press: Press) {
        let was = *self.mic_off.borrow();
        let off = match press {
            Press::MuteSwitch(off) => {
                self.switch = true;
                off
            }
            _ if self.switch => return,
            _ => !was,
        };
        if off != was {
            log(format_args!(
                "microphones {}",
                if off { "off" } else { "on" }
            ));
            self.mic_off.send_replace(off);
            let _ = self.acts.send(Act::MicOff(off));
        }
    }
}

/// Hands over each press on `device` until the device fails.
fn read(mut device: impl Read, state_key: bool, presses: &Sender<Press>) -> io::Result<()> {
    let mut event = [0; EVENT_SIZE];
    loop {
        device.read_exact(&mut event)?;
        if let Some(press) = press(&event, state_key)
            && presses.send(press).is_err()
        {
            return Ok(());
        }
    }
}

/// The press in one `input_event`, if it is one of ours. With `state_key` the
/// mute key tells the state of the switch: pressed is off.
fn press(event: &[u8; EVENT_SIZE], state_key: bool) -> Option<Press> {
    let [.., t0, t1, c0, c1, v0, v1, v2, v3] = *event;
    let kind = u16::from_ne_bytes([t0, t1]);
    let code = u16::from_ne_bytes([c0, c1]);
    let value = i32::from_ne_bytes([v0, v1, v2, v3]);
    Some(match (kind, code, value) {
        (EV_SW, SW_MUTE_DEVICE, _) => Press::MuteSwitch(value != 0),
        (EV_KEY, KEY_MUTE, PRESSED | RELEASED) if state_key => Press::MuteSwitch(value == PRESSED),
        (EV_KEY, KEY_MUTE, PRESSED) => Press::MuteKey,
        (EV_KEY, KEY_VOLUMEUP, PRESSED) => Press::Pad(Touch::Volume(1)),
        (EV_KEY, KEY_VOLUMEDOWN, PRESSED) => Press::Pad(Touch::Volume(-1)),
        (EV_KEY, KEY_VOLUMEUP | KEY_VOLUMEDOWN, RELEASED) => Press::Pad(Touch::VolumeReleased),
        (EV_KEY, KEY_VOICECOMMAND, PRESSED) => Press::Pad(Touch::Action),
        (EV_KEY, KEY_VOICECOMMAND, RELEASED) => Press::Pad(Touch::ActionReleased),
        _ => return None,
    })
}

/// The devices of the pad and of the microphones' switch, by the events they
/// can send: their names differ between the models.
fn find(sys_input: &Path) -> Vec<PathBuf> {
    let numbers = std::fs::read_dir(sys_input).into_iter().flatten().flatten();
    let mut numbers: Vec<u32> = numbers
        .filter_map(|entry| {
            entry
                .file_name()
                .to_str()?
                .strip_prefix("event")?
                .parse()
                .ok()
        })
        .collect();
    numbers.sort_unstable();
    let with = |kind: &str, bit: u16| {
        numbers.iter().find(|n| {
            let path = sys_input.join(format!("event{n}/device/capabilities/{kind}"));
            std::fs::read_to_string(path).is_ok_and(|bits| has_bit(&bits, bit))
        })
    };
    let pad = with("key", KEY_VOICECOMMAND);
    let mute = with("sw", SW_MUTE_DEVICE).or_else(|| with("key", KEY_MUTE));
    let mut found: Vec<&u32> = pad.into_iter().chain(mute).collect();
    found.dedup();
    found
        .into_iter()
        .map(|n| format!("/dev/input/event{n}").into())
        .collect()
}

/// Reads a bitmap of sysfs: hexadecimal words as long as the reader's, the
/// highest first, without leading zeros.
fn has_bit(bits: &str, bit: u16) -> bool {
    let (word, bit) = (u32::from(bit) / usize::BITS, u32::from(bit) % usize::BITS);
    bits.split_whitespace()
        .rev()
        .nth(word as usize)
        .and_then(|word| usize::from_str_radix(word, 16).ok())
        .is_some_and(|word| word >> bit & 1 == 1)
}

/// Whether `device` says the microphones are off, at the start. It does not
/// stop the key from toggling: a switch that never moves says nothing too.
#[cfg(target_os = "linux")]
fn mics_off(device: &File, state_key: bool) -> bool {
    use std::os::fd::AsRawFd;
    const BYTES: usize = 96;
    /// `EVIOCGKEY` and `EVIOCGSW`.
    const KEYS: u64 = 0x18;
    const SWITCHES: u64 = 0x1b;
    let (request, bit) = if state_key {
        (KEYS, KEY_MUTE)
    } else {
        (SWITCHES, SW_MUTE_DEVICE)
    };
    let request = (2 << 30) | ((BYTES as u64) << 16) | (u64::from(b'E') << 8) | request;
    let mut bits = [0u8; BYTES];
    // SAFETY: the fd is open for the call and `bits` holds the `BYTES` the
    // request says the kernel may write.
    let r = unsafe { libc::ioctl(device.as_raw_fd(), request as _, bits.as_mut_ptr()) };
    if r < 0 {
        let err = io::Error::last_os_error();
        log(format_args!("buttons: the state of the switch: {err}"));
        return false;
    }
    bits[usize::from(bit / 8)] >> (bit % 8) & 1 == 1
}

#[cfg(not(target_os = "linux"))]
fn mics_off(_: &File, _: bool) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use stationd_helpers::testing::temp_dir;

    use super::*;

    fn event(kind: u16, code: u16, value: i32) -> [u8; EVENT_SIZE] {
        let mut e = [0; EVENT_SIZE];
        e[16..18].copy_from_slice(&kind.to_ne_bytes());
        e[18..20].copy_from_slice(&code.to_ne_bytes());
        e[20..].copy_from_slice(&value.to_ne_bytes());
        e
    }

    #[test]
    fn presses_and_releases_are_read_off_a_stream() {
        let stream = [
            event(EV_KEY, KEY_VOLUMEUP, 1),
            event(EV_KEY, KEY_VOLUMEUP, 2),
            event(EV_KEY, KEY_VOLUMEUP, 0),
            event(0, 0, 0),
            event(EV_KEY, KEY_VOICECOMMAND, 1),
            event(EV_KEY, KEY_VOICECOMMAND, 0),
            event(EV_KEY, KEY_MUTE, 1),
            event(EV_KEY, KEY_MUTE, 0),
            event(EV_SW, SW_MUTE_DEVICE, 1),
        ];
        let read = |state_key| {
            let (tx, rx) = channel();
            let end = read(stream.as_flattened(), state_key, &tx).unwrap_err();
            assert_eq!(end.kind(), io::ErrorKind::UnexpectedEof);
            rx.try_iter().collect::<Vec<_>>()
        };
        let pad = [
            Press::Pad(Touch::Volume(1)),
            Press::Pad(Touch::VolumeReleased),
            Press::Pad(Touch::Action),
            Press::Pad(Touch::ActionReleased),
        ];
        let toggle = read(false);
        assert_eq!(toggle[..4], pad);
        assert_eq!(toggle[4..], [Press::MuteKey, Press::MuteSwitch(true)]);
        let [on, off] = [false, true].map(Press::MuteSwitch);
        assert_eq!(read(true)[4..], [off, on, off]);
    }

    #[test]
    fn devices_are_found_by_what_they_can_send() {
        let dir = temp_dir("input");
        let device = |n: u32, name: &str, key: &str, sw: &str| {
            let device = dir.join(format!("event{n}/device"));
            std::fs::create_dir_all(device.join("capabilities")).unwrap();
            std::fs::write(device.join("name"), name).unwrap();
            std::fs::write(device.join("capabilities/key"), key).unwrap();
            std::fs::write(device.join("capabilities/sw"), sw).unwrap();
        };
        let key = |bits: &[u16]| {
            let mut words = [0u64; 10];
            for bit in bits {
                words[9 - usize::from(bit / 64)] |= 1 << (bit % 64);
            }
            words.map(|w| format!("{w:x}")).join(" ")
        };
        let paths = |numbers: &[u32]| {
            let path = |n| PathBuf::from(format!("/dev/input/event{n}"));
            numbers.iter().map(path).collect::<Vec<_>>()
        };
        let pad = key(&[KEY_VOLUMEDOWN, KEY_VOLUMEUP, KEY_VOICECOMMAND]);
        device(1, "vad_keypad", &key(&[116, 256]), "0");
        device(10, "pad", &pad, "0");
        device(3, "keys", &key(&[KEY_MUTE]), "0");
        assert_eq!(find(&dir), paths(&[10, 3]));
        device(12, "mute", &key(&[KEY_MUTE]), "4000");
        assert_eq!(find(&dir), paths(&[10, 12]), "a switch before a key");
        device(0, "all", &key(&[KEY_MUTE, KEY_VOICECOMMAND]), "4000");
        assert_eq!(find(&dir), paths(&[0]));
        assert_eq!(find(&dir.join("none")), paths(&[]));
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn follower() -> (Follower, mpsc::UnboundedReceiver<Act>) {
        let (acts, done) = mpsc::unbounded_channel();
        let follower = Follower {
            pad: Pad::new(false),
            switch: false,
            blocked: Arc::default(),
            mic_off: watch::Sender::new(false),
            acts,
        };
        (follower, done)
    }

    fn drain(done: &mut mpsc::UnboundedReceiver<Act>) -> Vec<Act> {
        std::iter::from_fn(|| done.try_recv().ok()).collect()
    }

    #[test]
    fn the_mute_key_toggles_until_the_switch_reports() {
        let (mut follower, mut done) = follower();
        let mut after = |press| {
            follower.step(Some(press), false, Instant::now());
            let acts = drain(&mut done);
            (*follower.mic_off.borrow(), acts)
        };
        assert_eq!(after(Press::MuteKey), (true, vec![Act::MicOff(true)]));
        assert_eq!(after(Press::MuteKey), (false, vec![Act::MicOff(false)]));
        let off = after(Press::MuteSwitch(true));
        assert_eq!(off, (true, vec![Act::MicOff(true)]));
        assert_eq!(after(Press::MuteKey), (true, vec![]));
        assert_eq!(after(Press::MuteSwitch(true)), (true, vec![]));
        assert!(!after(Press::MuteSwitch(false)).0);
    }

    #[test]
    fn the_child_lock_leaves_only_the_microphones() {
        let (mut follower, mut done) = follower();
        follower.blocked.store(true, Ordering::Relaxed);
        let now = Instant::now();
        follower.step(Some(Press::Pad(Touch::Action)), false, now);
        follower.step(None, false, now + std::time::Duration::from_secs(6));
        follower.step(Some(Press::MuteKey), false, now);
        assert_eq!(drain(&mut done), [Act::MicOff(true)]);
    }
}
