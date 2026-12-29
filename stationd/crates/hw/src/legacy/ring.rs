//! The light ring in `own` mode: aliced's «listening» from the wake word to
//! the end of the phrase, its «thinking» until the answer sounds. The
//! frames are the speaker's own patterns, drawn into maind's ring
//! framebuffer, which the kernel's `ledfb-ring` trigger copies to the LEDs.
//! Writing an LED's brightness instead would detach it from that trigger.
//!
//! maind's animator may draw too (a volume change, the player's
//! spectrogram): a frame stationd did not draw gives the ring to maind
//! until the hold ends, and maind's animations put the ring out themselves.
//! stationd puts back what was before only while it still shows its own.
//! What the ring showed before outlives a crash in a file, put back by the
//! next start and by `--unblock`.
//!
//! With `platform.own` the logo under the action button shows the same as
//! maind would: the patterns of the same names on its framebuffer, and red
//! while the microphones are off.

use std::collections::HashSet;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::watch;

use stationd_core::legacy::profile::{self, HardwareSpec, LedKind};
use stationd_helpers::journal::log;

pub const FB: &str = "/dev/fb0";
pub const PATTERNS: &str = "/system/vendor/quasar/ledpatterns/ring";
/// In tmpfs, like the duck: after a reboot maind draws from scratch.
pub const LEFT: &str = "/tmp/stationd-ring";
pub const LOGO_FB: &str = "/dev/fb1";
pub const LOGO_PATTERNS: &str = "/system/vendor/quasar/ledpatterns/oknix";
pub const LOGO_LEFT: &str = "/tmp/stationd-logo";
pub const MICRO_PATTERNS: &str = "/system/vendor/quasar/ledpatterns";
pub const MICRO_LED_ROOT: &str = "/sys/class/leds";
const LEDS: usize = 24;
const LOGO_LEDS: usize = 6;
const MICRO_LEDS: usize = 3;
#[cfg(test)]
const FRAME_BYTES: usize = LEDS * 3;
/// The logo while the microphones are off; the framebuffer's order.
const LOGO_MUTED: [u8; 3] = [0, 0, 0xff];
/// A frame shown this long is written twice: see [`Screen::again`].
const HELD: Duration = Duration::from_millis(100);
/// How often a frame held for good is checked to be still there.
const KEEP_EVERY: Duration = Duration::from_millis(500);
/// How long the volume stays on the ring after a change.
const VOLUME_HOLD: Duration = Duration::from_millis(1500);
const VOLUME_FADE_STEPS: u32 = 13;
const VOLUME_FADE_EVERY: Duration = Duration::from_millis(33);
/// The level that shows `volume.led`'s last frame.
const VOLUME_MAX: usize = 10;

type Frame = Vec<u8>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Show {
    Off,
    Listening,
    Thinking,
    Speaking,
    /// Alice Pro subscription LED animations (`alice_pro_*.led`).
    AliceProListening,
    AliceProThinking,
    AliceProSpeaking,
    Ringing,
    /// The setup network is up.
    Setup,
    /// Joining a Wi-Fi network.
    Connecting,
    /// Bluetooth A2DP sink states.
    BluetoothPairing,
    BluetoothConnected,
    BluetoothPlaying,
    /// Unread cloud notifications.
    NotificationAvailable,
    NotificationPassive,
}

/// Shown once over whatever is shown, then the ring goes back to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flash {
    /// `volume.led` holds a frame per volume, quiet to loud.
    Volume(u8),
    Mute,
    Unmute,
    /// The wake word heard, then no phrase.
    Cancel,
    /// Stock error flash (`error.led`).
    Error,
    /// Short stock purple flashes for media player actions on Station Lite.
    PlayerContinue,
    PlayerPause,
    PlayerNext,
    PlayerPrev,
}

/// A `.led` file: a line per frame of 24 `RRGGBB` colours and its length in
/// ms; frames after a `loop` line repeat.
#[derive(Debug, PartialEq)]
pub struct Pattern {
    frames: Vec<(Frame, Duration)>,
    looped: Option<usize>,
}

impl Pattern {
    pub fn parse(text: &str) -> Option<Self> {
        Self::parse_for(text, LEDS)
    }

    pub fn parse_for(text: &str, leds: usize) -> Option<Self> {
        let mut frames = Vec::new();
        let mut looped = None;
        let mut gamma = false;
        for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
            // Comments and hints to maind's loader, not frames.
            if line.starts_with('#')
                || line == "no_size_optimization"
                || line.starts_with("smooth ")
            {
                continue;
            }
            if line == "gammacorrection" {
                gamma = true;
                continue;
            }
            if line == "loop" {
                looped = Some(frames.len());
                continue;
            }
            let words: Vec<&str> = line.split_whitespace().collect();
            if words.first() == Some(&"rotate") {
                let (ms, colours) = words[1..].split_last()?;
                if colours.len() != leds {
                    return None;
                }
                let dur = Duration::from_millis(ms.parse().ok()?);
                let mut base = Vec::with_capacity(leds);
                for colour in colours {
                    base.push(parse_bgr(colour, gamma)?);
                }
                for shift in 0..leds {
                    let mut frame = vec![0; leds * 3];
                    for (i, pixel) in frame.as_chunks_mut::<3>().0.iter_mut().enumerate() {
                        pixel.copy_from_slice(&base[(i + leds - shift) % leds]);
                    }
                    frames.push((frame, dur));
                }
                continue;
            }
            if words.first() == Some(&"gradient") {
                // `gradient <led1> <RRGGBB> <led2> <RRGGBB> <ms>`
                if words.len() != 6 {
                    return None;
                }
                let led1: usize = words[1].parse().ok()?;
                let c1 = parse_bgr(words[2], gamma)?;
                let led2: usize = words[3].parse().ok()?;
                let c2 = parse_bgr(words[4], gamma)?;
                let dur = Duration::from_millis(words[5].parse().ok()?);
                let frame = gradient_frame(leds, led1, c1, led2, c2);
                frames.push((frame, dur));
                continue;
            }
            let (ms, colours) = words.split_last()?;
            if colours.len() != leds {
                return None;
            }
            let mut frame = vec![0; leds * 3];
            for (pixel, colour) in frame.as_chunks_mut::<3>().0.iter_mut().zip(colours) {
                pixel.copy_from_slice(&parse_bgr(colour, gamma)?);
            }
            frames.push((frame, Duration::from_millis(ms.parse().ok()?)));
        }
        let looped = looped.filter(|at| *at < frames.len());
        (!frames.is_empty()).then_some(Self { frames, looped })
    }

    fn load(dir: &Path, name: &str, leds: usize) -> Option<Self> {
        let path = dir.join(format!("{name}.led"));
        let pattern = std::fs::read_to_string(&path)
            .ok()
            .and_then(|t| Self::parse_for(&t, leds));
        if pattern.is_none() {
            log(format_args!("ring: no pattern in {}", path.display()));
        }
        pattern
    }

    /// The frame `n` steps in; past the end the loop goes round, or the
    /// last frame stays.
    fn frame(&self, n: usize) -> &(Frame, Duration) {
        let len = self.frames.len();
        let at = match self.looped {
            Some(from) if n >= len => from + (n - len) % (len - from),
            _ => n.min(len - 1),
        };
        &self.frames[at]
    }
}

/// What is shown now, with the hold that asked for it.
type Wanted = (u64, Show);
/// The latest flash, numbered so that the same one twice is seen twice.
type Flashed = (u64, Option<Flash>);

/// The ring, drawn by a task of its own.
pub struct Ring {
    wanted: watch::Sender<Wanted>,
    flashes: watch::Sender<Flashed>,
    muted: watch::Sender<bool>,
}

/// The stock patterns stationd draws; `None` where it draws nothing.
#[derive(Default)]
struct Patterns {
    listening: Option<Pattern>,
    thinking: Option<Pattern>,
    speaking: Option<Pattern>,
    alice_pro_listening: Option<Pattern>,
    alice_pro_thinking: Option<Pattern>,
    alice_pro_speaking: Option<Pattern>,
    ringing: Option<Pattern>,
    setup: Option<Pattern>,
    connecting: Option<Pattern>,
    volume: Option<Pattern>,
    mute: Option<Pattern>,
    unmute: Option<Pattern>,
    cancel: Option<Pattern>,
    error: Option<Pattern>,
    bluetooth_pairing: Option<Pattern>,
    bluetooth_connected: Option<Pattern>,
    bluetooth_playing: Option<Pattern>,
    notification_available: Option<Pattern>,
    notification_passive: Option<Pattern>,
    player_continue: Option<Pattern>,
    player_pause: Option<Pattern>,
    player_next: Option<Pattern>,
    player_prev: Option<Pattern>,
    /// Shown while the microphones are off and nothing else is.
    muted: Option<Frame>,
}

impl Patterns {
    /// Without `platform.own` maind draws all but «listening» and «thinking».
    fn load(dir: &Path, own: bool) -> Self {
        let load = |name| Pattern::load(dir, name, LEDS);
        let own_load = |name| own.then(|| load(name)).flatten();
        Self {
            listening: load("alice_listening"),
            thinking: load("alice_thinking"),
            speaking: own_load("alice_speaking"),
            alice_pro_listening: own_load("alice_pro_listening"),
            alice_pro_thinking: own_load("alice_pro_thinking"),
            alice_pro_speaking: own_load("alice_pro_speaking"),
            ringing: own_load("timer"),
            setup: own_load("configure"),
            connecting: own_load("connecting_to_network"),
            volume: own_load("volume"),
            mute: own_load("mute"),
            unmute: own_load("unmute"),
            cancel: own_load("alice_listening_out"),
            error: own_load("error"),
            bluetooth_pairing: None,
            bluetooth_connected: None,
            bluetooth_playing: None,
            notification_available: None,
            notification_passive: None,
            player_continue: None,
            player_pause: None,
            player_next: None,
            player_prev: None,
            muted: None,
        }
    }

    /// The logo's: its volume pattern is dark, and it has no mute ones.
    fn logo(dir: &Path) -> Self {
        let load = |name| Pattern::load(dir, name, LOGO_LEDS);
        Self {
            listening: load("alice_listening"),
            thinking: load("alice_thinking"),
            speaking: load("alice_speaking"),
            ringing: load("timer"),
            setup: load("configure"),
            connecting: load("connecting_to_network"),
            cancel: load("alice_listening_out"),
            muted: Some(LOGO_MUTED.repeat(LOGO_LEDS)),
            ..Self::default()
        }
    }

    /// Station Lite (`yandexmicro`): 3 RGB LEDs on AW9110.
    fn micro(dir: &Path, own: bool) -> Self {
        let load = |name| Pattern::load(dir, name, MICRO_LEDS);
        let own_load = |name| own.then(|| load(name)).flatten();
        Self {
            listening: load("alice_listening"),
            thinking: load("alice_thinking"),
            speaking: own_load("alice_speaking"),
            alice_pro_listening: own_load("alice_pro_listening"),
            alice_pro_thinking: own_load("alice_pro_thinking"),
            alice_pro_speaking: own_load("alice_pro_speaking"),
            ringing: own_load("timer"),
            setup: own_load("configure"),
            connecting: own_load("connecting_to_network"),
            volume: own_load("volume"),
            mute: own_load("mute"),
            unmute: own_load("unmute"),
            cancel: own_load("alice_listening_out"),
            error: own_load("error"),
            bluetooth_pairing: own_load("bluetooth_pairing"),
            bluetooth_connected: own_load("bluetooth_connected"),
            bluetooth_playing: own_load("bluetooth_playing"),
            notification_available: own_load("notification_available"),
            notification_passive: own_load("notification_passive"),
            player_continue: own_load("player_continue"),
            player_pause: own_load("player_pause"),
            player_next: own_load("player_next_track"),
            player_prev: own_load("player_previous_track"),
            muted: own.then(|| LOGO_MUTED.repeat(MICRO_LEDS)),
        }
    }

    /// Every lit frame stationd may leave on the screen.
    fn lit(&self) -> HashSet<Frame> {
        let all = [
            &self.listening,
            &self.thinking,
            &self.speaking,
            &self.alice_pro_listening,
            &self.alice_pro_thinking,
            &self.alice_pro_speaking,
            &self.ringing,
            &self.setup,
            &self.connecting,
            &self.volume,
            &self.mute,
            &self.unmute,
            &self.cancel,
            &self.error,
            &self.bluetooth_pairing,
            &self.bluetooth_connected,
            &self.bluetooth_playing,
            &self.notification_available,
            &self.notification_passive,
            &self.player_continue,
            &self.player_pause,
            &self.player_next,
            &self.player_prev,
        ];
        all.into_iter()
            .flatten()
            .flat_map(|p| p.frames.iter().map(|(f, _)| f.clone()))
            .chain(self.muted.clone())
            .filter(|f| !is_dark(f))
            .collect()
    }

    fn show(&self, show: Show) -> Option<&Pattern> {
        match show {
            Show::Off => None,
            Show::Listening => self.listening.as_ref(),
            Show::Thinking => self.thinking.as_ref(),
            Show::Speaking => self.speaking.as_ref(),
            Show::AliceProListening => self
                .alice_pro_listening
                .as_ref()
                .or(self.listening.as_ref()),
            Show::AliceProThinking => self.alice_pro_thinking.as_ref().or(self.thinking.as_ref()),
            Show::AliceProSpeaking => self.alice_pro_speaking.as_ref().or(self.speaking.as_ref()),
            Show::Ringing => self.ringing.as_ref(),
            Show::Setup => self.setup.as_ref(),
            Show::Connecting => self.connecting.as_ref(),
            Show::BluetoothPairing => self.bluetooth_pairing.as_ref(),
            Show::BluetoothConnected => self.bluetooth_connected.as_ref(),
            Show::BluetoothPlaying => self.bluetooth_playing.as_ref(),
            Show::NotificationAvailable => self.notification_available.as_ref(),
            Show::NotificationPassive => self.notification_passive.as_ref(),
        }
    }

    /// The frames of a flash, each with how long it stays.
    fn flash(&self, flash: Flash) -> Vec<(Frame, Duration)> {
        let once = |p: &Option<Pattern>| p.as_ref().map_or(Vec::new(), |p| p.frames.clone());
        match flash {
            Flash::Volume(level) => self.volume.as_ref().map_or(Vec::new(), |p| {
                let at = usize::from(level).min(VOLUME_MAX) * (p.frames.len() - 1) / VOLUME_MAX;
                let frame = &p.frames[at].0;
                // Then faded out, as maind does: 13 steps of about 33 ms.
                let fade = (1..VOLUME_FADE_STEPS).map(|k| {
                    let left = VOLUME_FADE_STEPS - k;
                    let dimmed = frame
                        .iter()
                        .map(|&b| (u32::from(b) * left / VOLUME_FADE_STEPS) as u8)
                        .collect();
                    (dimmed, VOLUME_FADE_EVERY)
                });
                std::iter::once((frame.clone(), VOLUME_HOLD))
                    .chain(fade)
                    .collect()
            }),
            Flash::Mute => once(&self.mute),
            Flash::Unmute => once(&self.unmute),
            Flash::Cancel => once(&self.cancel),
            Flash::Error => once(&self.error),
            Flash::PlayerContinue => once(&self.player_continue),
            Flash::PlayerPause => once(&self.player_pause),
            Flash::PlayerNext => once(&self.player_next),
            Flash::PlayerPrev => once(&self.player_prev),
        }
    }
}

/// Keeps the ring lit until dropped, unless a newer hold took it over.
pub struct Hold {
    ring: Arc<Ring>,
    id: u64,
}

impl Ring {
    /// Puts back what a stopped stationd left on the ring, then draws the
    /// stock patterns from `patterns` into `fb`; all of them with `own`,
    /// `platform.own`.
    pub fn spawn(fb: &Path, patterns: &Path, left: &Path, own: bool) -> Arc<Self> {
        Self::spawn_on(vec![(fb, left, LEDS, Patterns::load(patterns, own))])
    }

    /// The ring, and the logo with `own`, using the active hardware profile.
    pub fn speaker(own: bool) -> Arc<Self> {
        Self::speaker_for(profile::active(), own, None)
    }

    /// Starts the LED animator for a specific hardware profile.
    pub fn speaker_for(spec: &HardwareSpec, own: bool, led_color: Option<&str>) -> Arc<Self> {
        match spec.led_kind {
            LedKind::Framebuffer => {
                let ring = (
                    Path::new(FB),
                    Path::new(LEFT),
                    LEDS,
                    Patterns::load(Path::new(PATTERNS), own),
                );
                let logo = (
                    Path::new(LOGO_FB),
                    Path::new(LOGO_LEFT),
                    LOGO_LEDS,
                    Patterns::logo(Path::new(LOGO_PATTERNS)),
                );
                Self::spawn_on(if own { vec![ring, logo] } else { vec![ring] })
            }
            LedKind::SysfsAw9110 => {
                let matrix = led_color
                    .and_then(|color| {
                        let path = Path::new(spec.led_configs_dir).join(format!("{color}.json"));
                        ColorMatrix::load(&path)
                    })
                    .unwrap_or_default();
                let patterns = Patterns::micro(Path::new(spec.led_patterns_dir), own);
                Self::spawn_outputs(vec![(
                    Output::Aw9110(Aw9110Screen::new(PathBuf::from(MICRO_LED_ROOT), matrix)),
                    patterns,
                )])
            }
        }
    }

    fn spawn_on(screens: Vec<(&Path, &Path, usize, Patterns)>) -> Arc<Self> {
        let outputs = screens
            .into_iter()
            .map(|(fb, left, leds, shows)| {
                if let Err(err) = restore_left(fb, left) {
                    log(format_args!("ring: {err}"));
                }
                let mut screen = Screen::new(fb.into(), left.into(), leds);
                screen.ours = shows.lit();
                (Output::Framebuffer(screen), shows)
            })
            .collect();
        Self::spawn_outputs(outputs)
    }

    fn spawn_outputs(outputs: Vec<(Output, Patterns)>) -> Arc<Self> {
        let (wanted, rx) = watch::channel((0, Show::Off));
        let (flashes, flashed) = watch::channel((0, None));
        let (muted, mute) = watch::channel(false);
        for (output, shows) in outputs {
            let (rx, flashed, mute) = (rx.clone(), flashed.clone(), mute.clone());
            // Each fb0/sysfs read and write waits for the LEDs' I2C, 3 to 15 ms: on
            // the runtime they held up the player, and a busy runtime froze the ring.
            let drawn = std::thread::Builder::new().name("ring".into()).spawn(|| {
                match tokio::runtime::Builder::new_current_thread()
                    .enable_time()
                    .build()
                {
                    Ok(rt) => rt.block_on(draw(output, shows, rx, flashed, mute)),
                    Err(err) => log(format_args!("ring: {err}")),
                }
            });
            if let Err(err) = drawn {
                log(format_args!("ring: {err}"));
            }
        }
        Arc::new(Self {
            wanted,
            flashes,
            muted,
        })
    }

    /// `show` until another hold takes over or the drop.
    pub fn show(self: &Arc<Self>, show: Show) -> Hold {
        let mut id = 0;
        self.wanted.send_modify(|(last, shown)| {
            *last += 1;
            id = *last;
            *shown = show;
        });
        Hold {
            ring: self.clone(),
            id,
        }
    }

    /// What the ring is asked to show, for the clock.
    pub fn shown(&self) -> watch::Receiver<(u64, Show)> {
        self.wanted.subscribe()
    }

    /// «Listening» until [`Hold::think`] or the drop.
    pub fn hold(self: &Arc<Self>) -> Hold {
        self.show(Show::Listening)
    }

    /// Plays `flash` once over what is shown; a newer flash cuts it short.
    pub fn flash(&self, flash: Flash) {
        self.flashes.send_modify(|(n, last)| {
            *n += 1;
            *last = Some(flash);
        });
    }

    /// Whether the microphones are off, for the logo.
    pub fn mute(&self, muted: bool) {
        self.muted.send_replace(muted);
    }

    /// A ring nothing draws, and what it would show.
    #[cfg(any(test, feature = "testing"))]
    pub fn idle() -> (Arc<Self>, watch::Receiver<(u64, Show)>) {
        let (wanted, rx) = watch::channel((0, Show::Off));
        let (flashes, _) = watch::channel((0, None));
        let (muted, _) = watch::channel(false);
        let ring = Self {
            wanted,
            flashes,
            muted,
        };
        (Arc::new(ring), rx)
    }

    fn set(&self, id: u64, to: Show) {
        self.wanted.send_if_modified(|(last, show)| {
            let mine = *last == id && *show != to;
            if mine {
                *show = to;
            }
            mine
        });
    }
}

impl Hold {
    pub fn think(&self) {
        self.ring.set(self.id, Show::Thinking);
    }

    pub fn speak(&self) {
        self.ring.set(self.id, Show::Speaking);
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        self.ring.set(self.id, Show::Off);
    }
}

async fn draw(
    mut screen: Output,
    patterns: Patterns,
    mut wanted: watch::Receiver<Wanted>,
    mut flashes: watch::Receiver<Flashed>,
    mut muted: watch::Receiver<bool>,
) {
    let mut flashed = 0;
    loop {
        let (n, flash) = *flashes.borrow_and_update();
        if n != flashed {
            flashed = n;
            let frames = flash.map_or(Vec::new(), |f| patterns.flash(f));
            for (at, (frame, lasts)) in frames.iter().enumerate() {
                screen.show(frame);
                if *lasts >= HELD || at + 1 == frames.len() {
                    screen.again();
                }
                tokio::select! {
                    () = tokio::time::sleep(*lasts) => {}
                    changed = flashes.changed() => {
                        if changed.is_err() {
                            return screen.release();
                        }
                        break;
                    }
                }
            }
            continue;
        }
        let Some(pattern) = patterns.show(wanted.borrow_and_update().1) else {
            let kept = match &patterns.muted {
                Some(frame) if *muted.borrow_and_update() => {
                    screen.keep(frame);
                    true
                }
                _ => {
                    screen.release();
                    false
                }
            };
            tokio::select! {
                changed = wanted.changed() => if changed.is_err() { return },
                changed = flashes.changed() => if changed.is_err() { return },
                changed = muted.changed() => if changed.is_err() { return },
                () = tokio::time::sleep(KEEP_EVERY), if kept => {}
            }
            continue;
        };
        for n in 0.. {
            let (frame, lasts) = pattern.frame(n);
            screen.show(frame);
            if *lasts >= HELD {
                screen.again();
            }
            let changed = tokio::select! {
                () = tokio::time::sleep(*lasts) => continue,
                changed = wanted.changed() => changed,
                changed = flashes.changed() => changed,
            };
            if changed.is_err() {
                return screen.release();
            }
            break;
        }
    }
}

fn parse_bgr(colour: &str, gamma: bool) -> Option<[u8; 3]> {
    if colour.len() != 6 {
        return None;
    }
    let rgb = u32::from_str_radix(colour, 16).ok()?.to_be_bytes();
    let apply = |v: u8| {
        if gamma {
            ((f64::from(v) / 255.0).powf(2.2) * 255.0).round() as u8
        } else {
            v
        }
    };
    // Frame order is blue, green, red.
    Some([apply(rgb[3]), apply(rgb[2]), apply(rgb[1])])
}

fn gradient_frame(leds: usize, led1: usize, c1: [u8; 3], led2: usize, c2: [u8; 3]) -> Frame {
    let mut frame = vec![0u8; leds * 3];
    for (i, pixel) in frame.as_chunks_mut::<3>().0.iter_mut().enumerate() {
        let t = if led1 == led2 || c1 == c2 {
            0.0
        } else if led2 > led1 {
            (i.clamp(led1, led2) - led1) as f64 / (led2 - led1) as f64
        } else {
            (led1 - i.clamp(led2, led1)) as f64 / (led1 - led2) as f64
        };
        for ch in 0..3 {
            let v = f64::from(c1[ch]) * (1.0 - t) + f64::from(c2[ch]) * t;
            pixel[ch] = v.round().clamp(0.0, 255.0) as u8;
        }
    }
    frame
}

/// 3x3 RGB calibration matrix loaded from `/system/vendor/quasar/ledconfigs/<color>.json`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ColorMatrix {
    pub matrix: [[f64; 3]; 3],
}

impl Default for ColorMatrix {
    fn default() -> Self {
        Self {
            matrix: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
        }
    }
}

impl ColorMatrix {
    pub fn load(path: &Path) -> Option<Self> {
        #[derive(serde::Deserialize)]
        struct FileMatrix {
            matrix: [[f64; 3]; 3],
        }
        let text = std::fs::read_to_string(path).ok()?;
        let parsed: FileMatrix = serde_json::from_str(&text).ok()?;
        Some(Self {
            matrix: parsed.matrix,
        })
    }

    pub fn apply_rgb(&self, r: u8, g: u8, b: u8) -> [u8; 3] {
        let v = [f64::from(r), f64::from(g), f64::from(b)];
        let mut out = [0u8; 3];
        for (i, row) in self.matrix.iter().enumerate() {
            let sum = row[0] * v[0] + row[1] * v[1] + row[2] * v[2];
            out[i] = sum.round().clamp(0.0, 255.0) as u8;
        }
        out
    }
}

enum Output {
    Framebuffer(Screen),
    Aw9110(Aw9110Screen),
}

impl Output {
    fn show(&mut self, frame: &[u8]) {
        match self {
            Self::Framebuffer(s) => s.show(frame),
            Self::Aw9110(s) => s.show(frame),
        }
    }

    fn release(&mut self) {
        match self {
            Self::Framebuffer(s) => s.release(),
            Self::Aw9110(s) => s.release(),
        }
    }

    fn keep(&mut self, frame: &[u8]) {
        match self {
            Self::Framebuffer(s) => s.keep(frame),
            Self::Aw9110(s) => s.keep(frame),
        }
    }

    fn again(&mut self) {
        if let Self::Framebuffer(s) = self {
            s.again();
        }
    }
}

/// Station Lite (`yandexmicro`) 3-LED RGB ring via AW9110 sysfs brightness files:
/// `<root>/micro:{red,green,blue}:ring{1,2,3}/brightness`.
struct Aw9110Screen {
    root: PathBuf,
    matrix: ColorMatrix,
    drawn: Option<Frame>,
    failed: bool,
}

impl Aw9110Screen {
    fn new(root: PathBuf, matrix: ColorMatrix) -> Self {
        Self {
            root,
            matrix,
            drawn: None,
            failed: false,
        }
    }

    fn show(&mut self, frame: &[u8]) {
        if self.drawn.as_deref() == Some(frame) {
            return;
        }
        if let Err(err) = self.write_frame(frame) {
            self.fail(&err);
        } else {
            self.drawn = Some(frame.to_vec());
        }
    }

    fn keep(&mut self, frame: &[u8]) {
        self.show(frame);
    }

    fn release(&mut self) {
        if self.drawn.is_none() {
            return;
        }
        let dark = [0u8; MICRO_LEDS * 3];
        if let Err(err) = self.write_frame(&dark) {
            self.fail(&err);
        }
        self.drawn = None;
    }

    fn write_frame(&self, frame: &[u8]) -> io::Result<()> {
        for (idx, pixel) in frame.as_chunks::<3>().0.iter().take(MICRO_LEDS).enumerate() {
            // Internal frame order is BGR; sysfs channels are red, green, blue.
            let [r, g, b] = self.matrix.apply_rgb(pixel[2], pixel[1], pixel[0]);
            let ring = idx + 1;
            for (color, val) in [("red", r), ("green", g), ("blue", b)] {
                let path = self
                    .root
                    .join(format!("micro:{color}:ring{ring}"))
                    .join("brightness");
                std::fs::write(&path, format!("{val}\n"))?;
            }
        }
        Ok(())
    }

    fn fail(&mut self, err: &io::Error) {
        if !std::mem::replace(&mut self.failed, true) {
            log(format_args!("ring: {}: {err}", self.root.display()));
        }
    }
}

/// The framebuffer, as stationd shares it with maind.
struct Screen {
    path: PathBuf,
    bytes: usize,
    left: PathBuf,
    file: Option<File>,
    /// What the ring showed before stationd drew: put back when done.
    under: Option<Frame>,
    drawn: Option<Frame>,
    /// maind drew during this hold: the ring is its own until the end. Taking
    /// it back once maind's frame stood still put a frame of maind's back
    /// later, as the volume, held 1.5 s before it fades.
    yielded: bool,
    /// Frames of stationd's patterns: found on the screen at the end, they
    /// are stationd's leftovers whoever seemed to draw.
    ours: HashSet<Frame>,
    failed: bool,
    #[cfg(test)]
    writes: usize,
}

impl Screen {
    fn new(path: PathBuf, left: PathBuf, leds: usize) -> Self {
        Self {
            path,
            bytes: leds * 3,
            left,
            file: None,
            under: None,
            drawn: None,
            yielded: false,
            ours: HashSet::new(),
            failed: false,
            #[cfg(test)]
            writes: 0,
        }
    }

    fn show(&mut self, frame: &[u8]) {
        if let Err(err) = self.try_show(frame) {
            self.fail(&err);
        }
    }

    fn try_show(&mut self, frame: &[u8]) -> io::Result<()> {
        if self.yielded {
            return Ok(());
        }
        let now = self.read()?;
        if self.under.is_none() {
            // Written first: a crash right after drawing still finds it.
            std::fs::write(&self.left, &now)?;
            self.under = Some(now.clone());
            self.drawn = Some(now.clone());
        }
        if self.drawn.as_ref() != Some(&now) {
            log(format_args!("ring: someone else drew, giving way"));
            self.yielded = true;
            return Ok(());
        }
        self.write(frame)?;
        self.drawn = Some(frame.to_vec());
        Ok(())
    }

    fn release(&mut self) {
        let yielded = std::mem::take(&mut self.yielded);
        let Some(under) = self.under.take() else {
            return;
        };
        let now = self.read().ok();
        let left_ours = now == self.drawn || now.as_ref().is_some_and(|f| self.ours.contains(f));
        if left_ours {
            // After maind drew, what was before may be one of its frames.
            let back = if yielded { vec![0; self.bytes] } else { under };
            if let Err(err) = self.write(&back).and_then(|()| self.write(&back)) {
                self.fail(&err);
            }
        } else if now.as_ref().is_some_and(|f| !is_dark(f)) {
            log(format_args!("ring: left lit by someone else"));
        }
        if let Err(err) = remove(&self.left) {
            self.fail(&err);
        }
        self.drawn = None;
    }

    /// Puts `frame` back whenever it is gone: the logo's red was found dark
    /// while the microphones were off, with nobody else drawing on it.
    fn keep(&mut self, frame: &[u8]) {
        if self.under.is_none() {
            self.show(frame);
            return self.again();
        }
        let gone = self.read().map_or(true, |now| now != frame);
        if gone {
            if let Err(err) = self.write(frame) {
                return self.fail(&err);
            }
            self.drawn = Some(frame.to_vec());
            self.yielded = false;
            self.again();
        }
    }

    /// Writes the frame just drawn once more. The LED chips show a frame
    /// only when the next one is written: a frame held alone, as the volume
    /// or the logo's red, came on a second late, and the last frame of an
    /// animation stayed on the one before it. Every frame that stays, or ends
    /// an animation, goes through here or is written twice.
    fn again(&mut self) {
        let Some(drawn) = self.drawn.clone() else {
            return;
        };
        if self.read().ok().as_ref() != Some(&drawn) {
            return;
        }
        if let Err(err) = self.write(&drawn) {
            self.fail(&err);
        }
    }

    fn file(&mut self) -> io::Result<&mut File> {
        if self.file.is_none() {
            let file = OpenOptions::new().read(true).write(true).open(&self.path)?;
            self.file = Some(file);
        }
        let file = self.file.as_mut().ok_or(io::ErrorKind::NotFound)?;
        file.seek(SeekFrom::Start(0))?;
        Ok(file)
    }

    fn read(&mut self) -> io::Result<Frame> {
        let mut frame = vec![0; self.bytes];
        self.file()?.read_exact(&mut frame)?;
        Ok(frame)
    }

    fn write(&mut self, frame: &[u8]) -> io::Result<()> {
        #[cfg(test)]
        {
            self.writes += 1;
        }
        self.file()?.write_all(frame)
    }

    /// Logs the first failure only: without a framebuffer every frame fails.
    fn fail(&mut self, err: &io::Error) {
        self.file = None;
        if !std::mem::replace(&mut self.failed, true) {
            log(format_args!("ring: {}: {err}", self.path.display()));
        }
    }
}

fn is_dark(frame: &[u8]) -> bool {
    frame.iter().all(|b| *b == 0)
}

/// Puts back what the ring showed before a stopped stationd drew on it.
pub fn restore_left(fb: &Path, left: &Path) -> io::Result<()> {
    let under = match std::fs::read(left) {
        Ok(under) => under,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err),
    };
    if !under.is_empty() {
        OpenOptions::new().write(true).open(fb)?.write_all(&under)?;
    }
    remove(left)
}

fn remove(path: &Path) -> io::Result<()> {
    match std::fs::remove_file(path) {
        Err(err) if err.kind() != io::ErrorKind::NotFound => Err(err),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn line(colour: &str, ms: u32) -> String {
        format!("{} {ms}\n", vec![colour; LEDS].join(" "))
    }

    fn temp() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("stationd-ring-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn patterns_turn_to_framebuffer_order_and_loop() {
        let text = format!(
            "{}loop\n{}{}",
            line("000000", 20),
            line("370fff", 20),
            line("bf0000", 40)
        );
        let p = Pattern::parse(&text).unwrap();
        assert_eq!(&p.frame(1).0[..6], &[0xff, 0x0f, 0x37, 0xff, 0x0f, 0x37]);
        assert_eq!(&p.frame(2).0[..3], &[0, 0, 0xbf]);
        assert_eq!(p.frame(2).1, Duration::from_millis(40));
        assert_eq!(p.frame(3), p.frame(1), "the loop goes round");
        assert_eq!(p.frame(0).0, [0; FRAME_BYTES]);
        let once = Pattern::parse(&line("010203", 20)).unwrap();
        assert_eq!(
            once.frame(5),
            once.frame(0),
            "no loop: the last frame stays"
        );
        assert_eq!(Pattern::parse("loop\n"), None);
        assert_eq!(Pattern::parse("000000 20\n"), None);
        assert_eq!(Pattern::parse(&line("zz0000", 20)), None);
    }

    #[test]
    fn draws_puts_back_and_gives_way_to_maind() {
        let dir = temp();
        let (fb, left) = (dir.join("fb"), dir.join("left"));
        let before = [7; FRAME_BYTES];
        std::fs::write(&fb, before).unwrap();
        let mut screen = Screen::new(fb.clone(), left.clone(), LEDS);
        screen.show(&[1; FRAME_BYTES]);
        assert_eq!(std::fs::read(&fb).unwrap(), [1; FRAME_BYTES]);
        assert_eq!(std::fs::read(&left).unwrap(), before, "kept for a crash");
        screen.release();
        assert_eq!(std::fs::read(&fb).unwrap(), before);
        assert!(!left.exists());

        // The volume: held, then faded out by maind.
        screen.show(&[1; FRAME_BYTES]);
        let volume = [9; FRAME_BYTES];
        std::fs::write(&fb, volume).unwrap();
        screen.show(&[2; FRAME_BYTES]);
        screen.show(&[2; FRAME_BYTES]);
        assert_eq!(std::fs::read(&fb).unwrap(), volume, "maind's frame stays");
        std::fs::write(&fb, [0; FRAME_BYTES]).unwrap();
        screen.show(&[2; FRAME_BYTES]);
        assert_eq!(
            std::fs::read(&fb).unwrap(),
            [0; FRAME_BYTES],
            "not drawn over once maind is done"
        );
        screen.release();
        assert_eq!(
            std::fs::read(&fb).unwrap(),
            [0; FRAME_BYTES],
            "nor put back from before it"
        );
        assert!(!left.exists());

        // A frame of stationd's own, though not the last it drew.
        screen.ours = [vec![4; FRAME_BYTES]].into();
        screen.show(&[1; FRAME_BYTES]);
        std::fs::write(&fb, [9; FRAME_BYTES]).unwrap();
        screen.show(&[2; FRAME_BYTES]);
        std::fs::write(&fb, [4; FRAME_BYTES]).unwrap();
        screen.release();
        assert_eq!(
            std::fs::read(&fb).unwrap(),
            [0; FRAME_BYTES],
            "stationd's leftover is put out"
        );

        screen.show(&[1; FRAME_BYTES]);
        assert_eq!(
            std::fs::read(&fb).unwrap(),
            [1; FRAME_BYTES],
            "the next hold draws"
        );
        screen.release();
        assert_eq!(std::fs::read(&fb).unwrap(), [0; FRAME_BYTES]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn what_is_put_back_is_written_twice() {
        let dir = temp();
        let (fb, left) = (dir.join("fb"), dir.join("left"));
        std::fs::write(&fb, [0; FRAME_BYTES]).unwrap();
        let mut screen = Screen::new(fb.clone(), left, LEDS);
        screen.show(&[3; FRAME_BYTES]);
        screen.release();
        assert_eq!(std::fs::read(&fb).unwrap(), [0; FRAME_BYTES]);
        assert_eq!(screen.writes, 3);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_held_frame_is_written_twice_unless_someone_drew() {
        let dir = temp();
        let (fb, left) = (dir.join("fb"), dir.join("left"));
        std::fs::write(&fb, [0; FRAME_BYTES]).unwrap();
        let mut screen = Screen::new(fb.clone(), left, LEDS);
        screen.show(&[3; FRAME_BYTES]);
        screen.again();
        assert_eq!(screen.writes, 2);
        std::fs::write(&fb, [9; FRAME_BYTES]).unwrap();
        screen.again();
        assert_eq!(screen.writes, 2, "not over someone else's frame");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_crash_is_put_right_by_the_next_start() {
        let dir = temp();
        let (fb, left) = (dir.join("fb"), dir.join("left"));
        std::fs::write(&fb, [5; FRAME_BYTES]).unwrap();
        let mut screen = Screen::new(fb.clone(), left.clone(), LEDS);
        screen.show(&[1; FRAME_BYTES]);
        drop(screen);
        restore_left(&fb, &left).unwrap();
        assert_eq!(std::fs::read(&fb).unwrap(), [5; FRAME_BYTES]);
        assert!(!left.exists());
        restore_left(&fb, &left).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Waits for `done` without yielding, as a busy runtime would.
    fn block_until(done: impl Fn() -> bool) -> bool {
        let by = Instant::now() + Duration::from_secs(2);
        while Instant::now() < by {
            if done() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        false
    }

    #[tokio::test]
    async fn the_ring_is_drawn_and_put_out_while_the_runtime_is_blocked() {
        let dir = temp();
        let (fb, left) = (dir.join("fb"), dir.join("left"));
        let before = [7; FRAME_BYTES];
        std::fs::write(&fb, before).unwrap();
        std::fs::write(dir.join("alice_listening.led"), line("010101", 20)).unwrap();
        std::fs::write(dir.join("alice_thinking.led"), line("020202", 20)).unwrap();
        let ring = Ring::spawn(&fb, &dir, &left, false);
        let hold = ring.hold();
        hold.think();
        let read = || std::fs::read(&fb).unwrap();
        assert!(block_until(|| read() == [2; FRAME_BYTES]), "thinking");
        drop(hold);
        assert!(block_until(|| read() == before && !left.exists()), "out");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn a_flash_plays_over_the_show_and_gives_it_back() {
        let dir = temp();
        let (fb, left) = (dir.join("fb"), dir.join("left"));
        std::fs::write(&fb, [7; FRAME_BYTES]).unwrap();
        std::fs::write(dir.join("alice_speaking.led"), line("010101", 20)).unwrap();
        std::fs::write(dir.join("mute.led"), line("050505", 300)).unwrap();
        let ring = Ring::spawn(&fb, &dir, &left, true);
        let read = || std::fs::read(&fb).unwrap();
        let hold = ring.show(Show::Speaking);
        assert!(block_until(|| read() == [1; FRAME_BYTES]), "speaking");
        ring.flash(Flash::Mute);
        assert!(block_until(|| read() == [5; FRAME_BYTES]), "mute");
        assert!(block_until(|| read() == [1; FRAME_BYTES]), "speaking again");
        drop(hold);
        ring.flash(Flash::Mute);
        assert!(
            block_until(|| read() == [5; FRAME_BYTES]),
            "the same flash twice"
        );
        assert!(block_until(|| read() == [7; FRAME_BYTES]), "out");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn the_logo_listens_too_and_stays_red_while_muted() {
        let dir = temp();
        let (fb, left) = (dir.join("fb1"), dir.join("left"));
        std::fs::write(&fb, [0; 18]).unwrap();
        let six = |c: &str| format!("{} 20\n", [c; LOGO_LEDS].join(" "));
        std::fs::write(dir.join("alice_listening.led"), six("6b0fff")).unwrap();
        let ring = Ring::spawn_on(vec![(&fb, &left, LOGO_LEDS, Patterns::logo(&dir))]);
        let read = || std::fs::read(&fb).unwrap();
        let hold = ring.hold();
        assert!(
            block_until(|| read() == [0xff, 0x0f, 0x6b].repeat(6)),
            "listening"
        );
        drop(hold);
        assert!(block_until(|| read() == [0; 18]), "out");
        ring.mute(true);
        assert!(block_until(|| read() == LOGO_MUTED.repeat(6)), "red");
        let hold = ring.hold();
        assert!(
            block_until(|| read() == [0xff, 0x0f, 0x6b].repeat(6)),
            "listening over red"
        );
        drop(hold);
        assert!(block_until(|| read() == LOGO_MUTED.repeat(6)), "red again");
        std::fs::write(&fb, [0; 18]).unwrap();
        assert!(
            block_until(|| read() == LOGO_MUTED.repeat(6)),
            "red again after something put it out"
        );
        ring.mute(false);
        assert!(block_until(|| read() == [0; 18]), "unmuted");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn without_platform_own_only_listening_and_thinking_are_drawn() {
        let dir = temp();
        for name in ["alice_listening", "alice_speaking", "mute"] {
            std::fs::write(dir.join(format!("{name}.led")), line("010101", 20)).unwrap();
        }
        let stock = Patterns::load(&dir, false);
        assert!(stock.show(Show::Listening).is_some());
        assert!(stock.show(Show::Speaking).is_none());
        assert!(stock.flash(Flash::Mute).is_empty());
        assert!(Patterns::load(&dir, true).show(Show::Speaking).is_some());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_volume_shows_its_frame_of_volume_led() {
        let mut text = "no_size_optimization\n".to_owned();
        for n in 0..=200 {
            text += &line(&format!("{n:06x}"), 20);
        }
        let volume = Pattern::parse(&text);
        assert_eq!(volume.as_ref().map(|p| p.frames.len()), Some(201));
        let patterns = Patterns {
            volume,
            ..Patterns::default()
        };
        let blue = |level| patterns.flash(Flash::Volume(level))[0].0[0];
        assert_eq!((blue(0), blue(5), blue(10), blue(20)), (0, 100, 200, 200));
        assert_eq!(patterns.flash(Flash::Volume(3))[0].1, VOLUME_HOLD);
        let shown = patterns.flash(Flash::Volume(10));
        assert_eq!(shown.len(), 13, "held, then faded out");
        let blues: Vec<u8> = shown.iter().map(|(f, _)| f[0]).collect();
        assert!(blues.windows(2).all(|w| w[1] < w[0]), "{blues:?}");
        assert!(blues[12] < 20);
        assert!(Pattern::parse(&format!("smooth 1\n{}", line("010203", 20))).is_some());
    }

    #[test]
    fn an_older_hold_does_not_turn_off_a_newer_one() {
        let (ring, rx) = Ring::idle();
        let first = ring.hold();
        first.think();
        assert_eq!(rx.borrow().1, Show::Thinking);
        let second = ring.hold();
        drop(first);
        assert_eq!(rx.borrow().1, Show::Listening);
        second.think();
        drop(second);
        assert_eq!(rx.borrow().1, Show::Off);
    }

    #[test]
    fn parses_yandexmicro_patterns_with_gamma_gradient_rotate_and_comments() {
        let timer = "\
            loop\r\n\
            gammacorrection\r\n\
            # divider\r\n\
            gradient 0 000000 1 000000 180\r\n\
            smooth 0\r\n\
            gradient 0 00ff45 1 00ff45 131\r\n";
        let p = Pattern::parse_for(timer, MICRO_LEDS).unwrap();
        assert_eq!(p.frames.len(), 2);
        assert_eq!(p.looped, Some(0));
        assert_eq!(p.frame(0).1, Duration::from_millis(180));
        // Gamma-corrected 0x45 (~27% -> ~5.6% = 14) on blue, 0xff -> 0xff on green
        assert_eq!(&p.frame(1).0[0..3], &[14, 255, 0]);
        assert_eq!(&p.frame(1).0[3..6], &[14, 255, 0]);

        let rot = "rotate FF0000 00FF00 0000FF 200\n";
        let r = Pattern::parse_for(rot, MICRO_LEDS).unwrap();
        assert_eq!(r.frames.len(), 3);
        assert_eq!(&r.frame(0).0[0..3], &[0, 0, 255]); // LED1 = red
        assert_eq!(&r.frame(1).0[3..6], &[0, 0, 255]); // shifted: LED2 = red
        assert_eq!(&r.frame(2).0[6..9], &[0, 0, 255]); // shifted: LED3 = red
    }

    #[test]
    #[cfg_attr(windows, ignore = "sysfs names hold colons")]
    fn aw9110_screen_writes_calibrated_rgb_brightness_and_clears_on_release() {
        let dir = temp();
        for ring in 1..=3 {
            for color in ["red", "green", "blue"] {
                std::fs::create_dir_all(dir.join(format!("micro:{color}:ring{ring}"))).unwrap();
            }
        }
        let matrix = ColorMatrix {
            matrix: [[0.5, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
        };
        let mut screen = Aw9110Screen::new(dir.clone(), matrix);
        // Frame in BGR: LED1=(B=10,G=20,R=200), LED2=(0,0,0), LED3=(255,0,0)
        screen.show(&[10, 20, 200, 0, 0, 0, 255, 0, 0]);
        let read = |c: &str, r: usize| {
            std::fs::read_to_string(dir.join(format!("micro:{c}:ring{r}/brightness")))
                .unwrap()
                .trim()
                .to_owned()
        };
        assert_eq!(
            (read("red", 1), read("green", 1), read("blue", 1)),
            ("100".into(), "20".into(), "10".into())
        );
        assert_eq!(
            (read("red", 3), read("green", 3), read("blue", 3)),
            ("0".into(), "0".into(), "255".into())
        );
        screen.release();
        assert_eq!((read("red", 1), read("blue", 3)), ("0".into(), "0".into()));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn micro_patterns_load_player_flashes_and_bluetooth_playing() {
        let dir = temp();
        for name in [
            "player_continue",
            "player_pause",
            "player_next_track",
            "player_previous_track",
            "bluetooth_playing",
        ] {
            std::fs::write(
                dir.join(format!("{name}.led")),
                "loop\ngradient 0 5500ff 1 5500ff 200\n",
            )
            .unwrap();
        }
        let micro = Patterns::micro(&dir, true);
        assert!(micro.show(Show::BluetoothPlaying).is_some());
        assert!(!micro.flash(Flash::PlayerContinue).is_empty());
        assert!(!micro.flash(Flash::PlayerPause).is_empty());
        assert!(!micro.flash(Flash::PlayerNext).is_empty());
        assert!(!micro.flash(Flash::PlayerPrev).is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
