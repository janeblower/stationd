//! What the LEDs show: the stock patterns, played by a thread for each
//! screen, a ring or a logo.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use stationd_core::Profile;
use stationd_core::profile::LedHw;
use stationd_helpers::journal::{Edge, log};
use tokio::sync::watch;
use tokio::time::{Instant, sleep_until};

use crate::pattern::{Frame, Pattern, color};
use crate::screen::{Framebuffer, Led, Matrix, Sysfs};
use crate::spawn;

const QUASAR: &str = "/system/vendor/quasar";
/// A frame shown this long is written twice: the LED chips show a frame only
/// when the next one is written.
const HELD: Duration = Duration::from_millis(100);
/// A frame held for good is written again: the logo's red was found dark
/// while the microphones were off, with nobody else drawing on it.
const KEEP_EVERY: Duration = Duration::from_millis(500);
/// How long the volume stays before it fades out.
const VOLUME_HOLD: Duration = Duration::from_millis(1500);
const VOLUME_FADE_STEPS: usize = 13;
const VOLUME_FADE_EVERY: Duration = Duration::from_millis(33);
const VOLUME_MAX: usize = 10;

/// The priority of lights that only tell of a state.
const BACKGROUND: u8 = 2;

/// A lasting light.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Show {
    Listening,
    Thinking,
    Speaking,
    Ringing,
    /// The setup network is up.
    Setup,
    /// Joining a Wi-Fi network.
    Connecting,
    BluetoothPairing,
    BluetoothConnected,
    BluetoothPlaying,
    /// Unread notifications of the cloud.
    NotificationAvailable,
    NotificationPassive,
}

impl Show {
    fn file(self) -> &'static str {
        match self {
            Self::Listening => "alice_listening",
            Self::Thinking => "alice_thinking",
            Self::Speaking => "alice_speaking",
            Self::Ringing => "timer",
            Self::Setup => "configure",
            Self::Connecting => "connecting_to_network",
            Self::BluetoothPairing => "bluetooth_pairing",
            Self::BluetoothConnected => "bluetooth_connected",
            Self::BluetoothPlaying => "bluetooth_playing",
            Self::NotificationAvailable => "notification_available",
            Self::NotificationPassive => "notification_passive",
        }
    }

    fn pro_file(self) -> Option<&'static str> {
        match self {
            Self::Listening => Some("alice_pro_listening"),
            Self::Thinking => Some("alice_pro_thinking"),
            Self::Speaking => Some("alice_pro_speaking"),
            _ => None,
        }
    }

    /// Of several the highest is seen, and the newest of equal ones.
    fn priority(self) -> u8 {
        match self {
            Self::Listening | Self::Thinking | Self::Speaking | Self::Ringing => 5,
            Self::Setup | Self::Connecting => 4,
            Self::BluetoothPairing => 3,
            Self::BluetoothConnected | Self::BluetoothPlaying | Self::NotificationAvailable => 2,
            Self::NotificationPassive => 1,
        }
    }
}

/// Shown once over whatever is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flash {
    /// 0–10; the clock shows it too.
    Volume(u8),
    Mute,
    Unmute,
    /// The wake word heard, then no phrase.
    Cancel,
    Error,
    PlayerContinue,
    PlayerPause,
    PlayerNext,
    PlayerPrev,
}

impl Flash {
    fn file(self) -> &'static str {
        match self {
            Self::Volume(_) => "volume",
            Self::Mute => "mute",
            Self::Unmute => "unmute",
            Self::Cancel => "alice_listening_out",
            Self::Error => "error",
            Self::PlayerContinue => "player_continue",
            Self::PlayerPause => "player_pause",
            Self::PlayerNext => "player_next_track",
            Self::PlayerPrev => "player_previous_track",
        }
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct State {
    /// With the number of each, the newest last.
    holds: Vec<(u64, Show)>,
    held: u64,
    /// The latest, numbered so that the same one twice is seen twice.
    pub flash: Option<(u64, Flash)>,
    mic_off: bool,
    pro: bool,
    color: Option<String>,
}

impl State {
    pub fn ringing(&self) -> bool {
        self.holds.iter().any(|(_, s)| *s == Show::Ringing)
    }
}

pub struct Leds(watch::Sender<State>);

/// Keeps a [`Show`] lit; dropped, it gives way to what else is held.
#[must_use = "dropped, the light goes out"]
pub struct Hold {
    leds: Arc<Leds>,
    id: u64,
}

impl Leds {
    /// `color` is the color of the speaker's body.
    pub fn start(p: &'static Profile, color: Option<&str>) -> Arc<Self> {
        let state = watch::Sender::new(State {
            color: color.map(Into::into),
            ..State::default()
        });
        for hw in &p.leds {
            spawn("leds", Screen::of(hw).draw(state.subscribe()));
        }
        Arc::new(Self(state))
    }

    pub fn show(self: &Arc<Self>, s: Show) -> Hold {
        let mut id = 0;
        self.0.send_modify(|state| {
            state.held += 1;
            id = state.held;
            state.holds.push((id, s));
        });
        Hold {
            leds: self.clone(),
            id,
        }
    }

    /// A newer flash cuts this one short.
    pub fn flash(&self, f: Flash) {
        self.0.send_modify(|state| {
            let n = state.flash.map_or(0, |(n, _)| n) + 1;
            state.flash = Some((n, f));
        });
    }

    pub fn mic_off(&self, on: bool) {
        self.0.send_modify(|state| state.mic_off = on);
    }

    /// Alice Pro has lights of its own.
    pub fn pro(&self, on: bool) {
        self.0.send_modify(|state| state.pro = on);
    }

    pub fn color(&self, c: Option<&str>) {
        self.0.send_modify(|state| state.color = c.map(Into::into));
    }

    pub(crate) fn state(&self) -> watch::Receiver<State> {
        self.0.subscribe()
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        let id = self.id;
        self.leds
            .0
            .send_modify(|state| state.holds.retain(|(held, _)| *held != id));
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Picture {
    Flash(u64, Flash),
    Show(&'static str),
    Muted,
    Dark,
}

struct Screen {
    led: Box<dyn Led>,
    leds: usize,
    patterns: PathBuf,
    skip: &'static [String],
    loaded: HashMap<&'static str, Option<Pattern>>,
    /// Shown while the microphones are off and nothing above
    /// [`BACKGROUND`] is.
    muted: Option<Frame>,
    /// Where the corrections for each color of the body are.
    colors: Option<PathBuf>,
    color: Option<String>,
    matrix: Option<Matrix>,
    failing: Edge,
}

impl Screen {
    fn of(hw: &'static LedHw) -> Self {
        let quasar = Path::new(QUASAR);
        let screen =
            |led: Box<dyn Led>, name: &str, count, patterns: &str, muted: &Option<String>| Self {
                muted: muted
                    .as_deref()
                    .and_then(|text| Some(vec![color(text, false)?; count])),
                failing: Edge::new(&format!("leds {name}")),
                ..Self::new(led, count, quasar.join("ledpatterns").join(patterns))
            };
        match hw {
            LedHw::Fb {
                fb,
                count,
                patterns,
                muted,
                skip,
            } => {
                let led = Box::new(Framebuffer::new(fb));
                Self {
                    skip,
                    ..screen(led, fb, *count, patterns, muted)
                }
            }
            LedHw::Sysfs {
                sysfs,
                count,
                patterns,
                muted,
                colors,
            } => {
                let led = Box::new(Sysfs::new(Path::new("/sys/class/leds"), sysfs, *count));
                Self {
                    colors: colors.as_ref().map(|dir| quasar.join(dir)),
                    ..screen(led, sysfs, *count, patterns, muted)
                }
            }
        }
    }

    fn new(led: Box<dyn Led>, leds: usize, patterns: PathBuf) -> Self {
        Self {
            led,
            leds,
            patterns,
            skip: &[],
            loaded: HashMap::new(),
            muted: None,
            colors: None,
            color: None,
            matrix: None,
            failing: Edge::new("leds"),
        }
    }

    async fn draw(mut self, mut state: watch::Receiver<State>) {
        let (mut picture, mut step, mut seen) = (Picture::Dark, 0, 0);
        // A stationd that was killed may have left a light.
        let mut due = Some(Instant::now());
        loop {
            let now = state.borrow_and_update().clone();
            let tinted = self.tint(now.color.as_deref());
            let wanted = self.pick(&now, seen);
            if wanted != picture || tinted {
                (picture, step, due) = (wanted, 0, Some(Instant::now()));
            }
            if due.is_some_and(|at| at <= Instant::now()) {
                let Some((frame, lasts)) = self.frame(picture, step) else {
                    if let Picture::Flash(n, _) = picture {
                        seen = n;
                    }
                    continue;
                };
                self.write(frame, lasts);
                step += 1;
                due = lasts.map(|lasts| Instant::now() + lasts);
            }
            tokio::select! {
                changed = state.changed() => if changed.is_err() {
                    return self.write(self.dark(), None);
                },
                () = sleep_until(due.unwrap_or_else(Instant::now)), if due.is_some() => {}
            }
        }
    }

    fn pick(&mut self, state: &State, seen: u64) -> Picture {
        if let Some((n, flash)) = state.flash
            && n != seen
            && self.pattern(flash.file()).is_some()
        {
            return Picture::Flash(n, flash);
        }
        let mut holds = state.holds.clone();
        holds.sort_by_key(|(id, show)| (show.priority(), *id));
        let shown = holds.into_iter().rev().find_map(|(_, show)| {
            let pro = show.pro_file().filter(|_| state.pro);
            let mut files = [pro, Some(show.file())].into_iter().flatten();
            let file = files.find(|file| self.pattern(file).is_some())?;
            Some((show.priority(), file))
        });
        match shown {
            Some((priority, file)) if priority > BACKGROUND => Picture::Show(file),
            _ if state.mic_off && self.muted.is_some() => Picture::Muted,
            Some((_, file)) => Picture::Show(file),
            None => Picture::Dark,
        }
    }

    /// The frame `step` steps into `picture`, and for how long if not until
    /// something changes; `None` when a flash is over.
    fn frame(&mut self, picture: Picture, step: usize) -> Option<(Frame, Option<Duration>)> {
        let (frame, lasts) = match picture {
            Picture::Flash(_, Flash::Volume(level)) => {
                volume_frame(self.pattern("volume")?, level, step)?
            }
            Picture::Flash(_, flash) => self.pattern(flash.file())?.frames().get(step)?.clone(),
            Picture::Show(file) => {
                let pattern = self.pattern(file)?;
                match pattern.frame(step) {
                    Some(frame) => frame.clone(),
                    None => (pattern.frames().last()?.0.clone(), KEEP_EVERY),
                }
            }
            Picture::Muted => (self.muted.clone()?, KEEP_EVERY),
            Picture::Dark => return Some((self.dark(), None)),
        };
        Some((frame, Some(lasts)))
    }

    fn dark(&self) -> Frame {
        vec![[0; 3]; self.leds]
    }

    fn write(&mut self, mut frame: Frame, lasts: Option<Duration>) {
        if let Some(matrix) = &self.matrix {
            frame = frame.into_iter().map(|c| matrix.apply(c)).collect();
        }
        let times = if lasts.is_none_or(|l| l >= HELD) {
            2
        } else {
            1
        };
        let written = (0..times).try_for_each(|_| self.led.write(&frame));
        self.failing.note(&written.map_err(|err| err.to_string()));
    }

    /// Follows the color of the body; true when it changed the colors.
    fn tint(&mut self, color: Option<&str>) -> bool {
        let Some(dir) = &self.colors else {
            return false;
        };
        if self.color.as_deref() == color {
            return false;
        }
        self.color = color.map(Into::into);
        self.matrix = color.and_then(|color| {
            let path = dir.join(format!("{color}.json"));
            Matrix::load(&path)
                .inspect_err(|err| log(format_args!("leds: {}: {err}", path.display())))
                .ok()
        });
        true
    }

    fn pattern(&mut self, file: &'static str) -> Option<&Pattern> {
        let load = || {
            if self.skip.iter().any(|skipped| skipped == file) {
                return None;
            }
            let path = self.patterns.join(format!("{file}.led"));
            let text = match std::fs::read_to_string(&path) {
                Ok(text) => text,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => return None,
                Err(err) => {
                    log(format_args!("leds: {}: {err}", path.display()));
                    return None;
                }
            };
            let pattern = Pattern::parse(&text, self.leds);
            if pattern.is_none() {
                log(format_args!("leds: bad pattern in {}", path.display()));
            }
            pattern
        };
        self.loaded.entry(file).or_insert_with(load).as_ref()
    }
}

/// The stock file holds a frame for each volume, quiet to loud.
fn volume_frame(pattern: &Pattern, level: u8, step: usize) -> Option<(Frame, Duration)> {
    let frames = pattern.frames();
    let at = usize::from(level).min(VOLUME_MAX) * (frames.len() - 1) / VOLUME_MAX;
    let left = VOLUME_FADE_STEPS.checked_sub(step).filter(|n| *n > 0)?;
    let dim = |v: u8| (usize::from(v) * left / VOLUME_FADE_STEPS) as u8;
    let frame = frames[at].0.iter().map(|c| c.map(dim)).collect();
    let lasts = if step == 0 {
        VOLUME_HOLD
    } else {
        VOLUME_FADE_EVERY
    };
    Some((frame, lasts))
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::sync::Mutex;

    use stationd_core::testing::profile;
    use stationd_helpers::lock;
    use stationd_helpers::testing::temp_dir;
    use tokio::time::sleep;

    use super::*;

    /// Keeps the first LED's red of each frame written.
    #[derive(Clone, Default)]
    struct Fake(Arc<Mutex<Vec<u8>>>);

    impl Led for Fake {
        fn write(&mut self, frame: &[crate::pattern::Color]) -> io::Result<()> {
            lock(&self.0).push(frame[0][0]);
            Ok(())
        }
    }

    impl Fake {
        async fn after(&self, ms: u64) -> Vec<u8> {
            sleep(Duration::from_millis(ms)).await;
            std::mem::take(&mut lock(&self.0))
        }
    }

    /// `(leds, what is written)`, with a pattern for each `(name, text)`.
    fn start(patterns: &[(&str, &str)], change: impl FnOnce(&mut Screen)) -> (Arc<Leds>, Fake) {
        let dir = temp_dir("leds");
        for (name, text) in patterns {
            std::fs::write(dir.join(format!("{name}.led")), text).unwrap();
        }
        let led = Fake::default();
        let mut screen = Screen::new(Box::new(led.clone()), 1, dir);
        change(&mut screen);
        let state = watch::Sender::new(State::default());
        tokio::spawn(screen.draw(state.subscribe()));
        (Arc::new(Leds(state)), led)
    }

    #[tokio::test(start_paused = true)]
    async fn the_newest_hold_is_seen_and_gives_way_to_the_one_before() {
        let patterns = [
            ("alice_listening", "loop\n010000 50\n020000 50"),
            ("alice_thinking", "030000 200"),
        ];
        let (leds, led) = start(&patterns, |_| {});
        assert_eq!(led.after(10).await, [0, 0], "put out at the start");
        let listening = leds.show(Show::Listening);
        assert_eq!(led.after(110).await, [1, 2, 1]);
        let thinking = leds.show(Show::Thinking);
        assert_eq!(led.after(10).await, [3, 3], "held, so written twice");
        drop(listening);
        assert_eq!(led.after(200).await, [3, 3], "and kept lit for good");
        let _speaking = leds.show(Show::Speaking);
        assert_eq!(led.after(10).await, [0u8; 0], "no pattern, nothing to show");
        drop(thinking);
        assert_eq!(led.after(10).await, [0, 0]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_flash_plays_over_the_show_whatever_changes_below() {
        let patterns = [
            ("alice_speaking", "loop\n010000 50"),
            ("mute", "050000 60\n060000 60"),
        ];
        let (leds, led) = start(&patterns, |_| {});
        let hold = leds.show(Show::Speaking);
        led.after(10).await;
        leds.flash(Flash::Mute);
        assert_eq!(led.after(30).await, [5]);
        drop(hold);
        assert_eq!(led.after(50).await, [6]);
        assert_eq!(led.after(60).await, [0, 0]);
        leds.flash(Flash::Mute);
        assert_eq!(led.after(10).await, [5], "the same flash again");
        leds.flash(Flash::Mute);
        assert_eq!(led.after(10).await, [5], "a newer one cuts it short");
        drop(leds);
        assert_eq!(led.after(10).await, [0, 0], "out with the daemon");
    }

    #[tokio::test(start_paused = true)]
    async fn the_logo_is_red_while_the_microphones_are_off() {
        let patterns = [("alice_listening", "loop\n010000 50")];
        let (leds, led) = start(&patterns, |s| s.muted = Some(vec![[255, 0, 0]]));
        led.after(10).await;
        leds.mic_off(true);
        assert_eq!(led.after(10).await, [255, 255]);
        assert_eq!(led.after(500).await, [255, 255], "written again and again");
        let hold = leds.show(Show::Listening);
        assert_eq!(led.after(10).await, [1]);
        drop(hold);
        assert_eq!(led.after(10).await, [255, 255]);
        leds.mic_off(false);
        assert_eq!(led.after(10).await, [0, 0]);
    }

    #[tokio::test(start_paused = true)]
    async fn alice_pro_the_skipped_and_the_color_of_the_body() {
        let dir = temp_dir("colors");
        let red = r#"{"matrix": [[2, 0, 0], [0, 1, 0], [0, 0, 1]]}"#;
        std::fs::write(dir.join("red.json"), red).unwrap();
        let patterns = [
            ("alice_listening", "010000 900"),
            ("alice_pro_listening", "070000 900"),
            ("alice_thinking", "020000 900"),
            ("bluetooth_playing", "030000 900"),
        ];
        let (leds, led) = start(&patterns, |s| {
            s.skip = Vec::leak(vec!["bluetooth_playing".into()]);
            s.colors = Some(dir);
        });
        led.after(10).await;
        let _playing = leds.show(Show::BluetoothPlaying);
        assert_eq!(led.after(10).await, [0u8; 0]);
        leds.pro(true);
        let listening = leds.show(Show::Listening);
        assert_eq!(led.after(10).await, [7, 7]);
        drop(listening);
        let _thinking = leds.show(Show::Thinking);
        assert_eq!(led.after(10).await, [2, 2], "no lights of its own for this");
        leds.color(Some("red"));
        assert_eq!(led.after(10).await, [4, 4]);
        leds.color(Some("unknown"));
        assert_eq!(led.after(10).await, [2, 2]);
    }

    #[test]
    fn the_volume_shows_its_frame_and_fades_out() {
        let text: String = (0..=200).map(|n| format!("{n:02x}0000 20\n")).collect();
        let volume = Pattern::parse(&text, 1).unwrap();
        let red = |level, step| volume_frame(&volume, level, step).map(|(f, _)| f[0][0]);
        let first = [0, 5, 10, 20].map(|level| red(level, 0));
        assert_eq!(first, [Some(0), Some(100), Some(200), Some(200)]);
        assert_eq!(volume_frame(&volume, 3, 0).unwrap().1, VOLUME_HOLD);
        let faded: Vec<u8> = (0..).map_while(|step| red(10, step)).collect();
        assert_eq!(faded.len(), VOLUME_FADE_STEPS);
        assert!(
            faded.is_sorted_by(|a, b| a > b) && faded[12] < 20,
            "{faded:?}"
        );
    }

    #[test]
    fn every_led_of_the_known_models_has_a_screen() {
        let midi: Vec<Screen> = profile("cucumber").leds.iter().map(Screen::of).collect();
        assert_eq!((midi[0].leds, midi[1].leds), (24, 6));
        assert!(midi[0].muted.is_none());
        assert_eq!(midi[1].muted, Some(vec![[255, 0, 0]; 6]));
        assert!(midi[1].patterns.ends_with("ledpatterns/oknix"));
        let lite = Screen::of(&profile("yandexmicro").leds[0]);
        assert_eq!(lite.muted, Some(vec![[255, 0, 0]; 3]));
        assert!(lite.colors.unwrap().ends_with("ledconfigs"));
    }

    #[tokio::test(start_paused = true)]
    async fn higher_priority_holds_and_muted_stay_visible_over_background_holds() {
        let patterns = [
            ("timer", "090000 900"),
            ("notification_passive", "020000 900"),
            ("alice_listening", "050000 900"),
            ("bluetooth_connected", "030000 900"),
        ];
        let (leds, led) = start(&patterns, |s| s.muted = Some(vec![[255, 0, 0]]));
        led.after(10).await;
        let ring = leds.show(Show::Ringing);
        assert_eq!(led.after(10).await, [9, 9]);
        let passive = leds.show(Show::NotificationPassive);
        assert!(leds.state().borrow().ringing());
        assert_eq!(
            led.after(10).await,
            [0u8; 0],
            "passive notification does not override ringing"
        );
        drop(ring);
        assert_eq!(led.after(10).await, [2, 2]);
        leds.mic_off(true);
        assert_eq!(led.after(10).await, [255, 255], "muted overrides passive");
        let phone = leds.show(Show::BluetoothConnected);
        assert_eq!(led.after(10).await, [0u8; 0], "nor does a phone hide it");
        drop(phone);
        let listening = leds.show(Show::Listening);
        assert_eq!(led.after(10).await, [5, 5], "listening overrides muted");
        drop(listening);
        assert_eq!(led.after(10).await, [255, 255]);
        drop(passive);
    }
}
