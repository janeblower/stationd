//! The segment clock: `HH:MM` with a steady colon. A number, the ringing
//! animation of the stock firmware or, while the setup network is up, `SEt`
//! and the network's password take its place.

use std::path::Path;
use std::time::Duration;

use jiff::Timestamp;
use jiff::tz::TimeZone;
use serde::Deserialize;
use stationd_core::Profile;
use stationd_helpers::journal::{Edge, log};
use tokio::sync::watch;
use tokio::time::{Instant, sleep_until};

use crate::leds::{Flash, Leds, State};
use crate::spawn;

mod light;
mod ringing;

const SETTINGS: &str = "/data/quasar/data/clock_display_settings.dat";
/// How long a number stays before the time comes back.
const NUMBER_HOLD: Duration = Duration::from_secs(2);
const SETUP_HOLD: Duration = Duration::from_secs(2);
const SETUP_WORD: &str = "SEt";

const ON: u8 = 255;
const DIGITS: usize = 4;
const SEGMENTS: usize = 7;
const SEGMENT_NAMES: [&str; 45] = [
    "a1", "b1", "c1", "d1", "e1", "f1", "g1", "a2", "b2", "c2", "d2", "e2", "f2", "g2", "a3", "b3",
    "c3", "d3", "e3", "f3", "g3", "a4", "b4", "c4", "d4", "e4", "f4", "g4", "p3", "q3", "p1", "p2",
    "p4", "p5", "q1", "q2", "q4", "q5", "h1", "h2", "l1", "l2", "m1", "m2", "deg",
];
/// `p3` and `q3`.
const COLON: [usize; 2] = [28, 29];

/// The brightness of each of [`SEGMENT_NAMES`].
type Face = [u8; SEGMENT_NAMES.len()];
const DARK: Face = [0; SEGMENT_NAMES.len()];

fn segments(glyph: char) -> &'static str {
    match glyph {
        '0' => "abcdef",
        '1' => "bc",
        '2' => "abdeg",
        '3' => "abcdg",
        '4' => "bcfg",
        '5' | 'S' => "acdfg",
        '6' => "acdefg",
        '7' => "abc",
        '8' => "abcdefg",
        '9' => "abcdfg",
        'E' => "adefg",
        't' => "defg",
        _ => "",
    }
}

/// `text` from the left, a glyph a digit.
fn glyphs(text: &str) -> Face {
    let mut face = DARK;
    for (digit, glyph) in face.chunks_mut(SEGMENTS).take(DIGITS).zip(text.chars()) {
        for segment in segments(glyph).bytes() {
            digit[usize::from(segment - b'a')] = ON;
        }
    }
    face
}

/// `HHMM` with the colon.
fn time(digits: &str) -> Face {
    let mut face = glyphs(digits);
    face[COLON[0]] = ON;
    face[COLON[1]] = ON;
    face
}

/// What the clock goes through while the setup network is up.
fn setup(password: &str) -> Vec<Face> {
    let digits: Vec<char> = password.chars().collect();
    let parts = digits.chunks(DIGITS).map(|c| glyphs(&String::from_iter(c)));
    std::iter::once(glyphs(SETUP_WORD)).chain(parts).collect()
}

#[derive(Debug, Clone)]
struct Wish {
    tz: TimeZone,
    number: Option<(u32, Instant)>,
    password: Option<String>,
}

/// The segment clock. It follows `leds` for a ring and for the brightness.
pub struct Clock {
    wish: watch::Sender<Wish>,
    /// Dropped, it ends the thread that follows the light.
    _light: std::sync::mpsc::Sender<()>,
}

impl Clock {
    /// `None` on a speaker without a clock.
    pub fn start(p: &'static Profile, tz: TimeZone, leds: &Leds) -> Option<Self> {
        let hw = p.clock.as_ref()?;
        let saved = Saved::read(Path::new(SETTINGS));
        let wish = watch::Sender::new(Wish {
            tz,
            number: None,
            password: None,
        });
        if saved.clock_enabled {
            let drawn = draw(
                Screen::new(&hw.segments),
                ringing::load(),
                wish.subscribe(),
                leds.state(),
            );
            spawn("clock", drawn);
        } else {
            log(format_args!("clock: off in {SETTINGS}"));
        }
        let light = light::start(hw, saved.current());
        Some(Self {
            wish,
            _light: light,
        })
    }

    pub fn set_tz(&self, tz: TimeZone) {
        self.wish.send_modify(|wish| wish.tz = tz);
    }

    /// Shows `n` for two seconds.
    pub fn number(&self, n: u32) {
        let number = Some((n, Instant::now() + NUMBER_HOLD));
        self.wish.send_modify(|wish| wish.number = number);
    }

    /// While there is a password: `SEt`, then its digits four at a time.
    pub fn setup(&self, password: Option<String>) {
        self.wish.send_modify(|wish| wish.password = password);
    }
}

/// How the stock firmware left the clock.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Saved {
    clock_enabled: bool,
    /// 0–1.
    brightness: Option<f64>,
}

impl Saved {
    fn read(path: &Path) -> Self {
        let text = std::fs::read(path).unwrap_or_default();
        serde_json::from_slice(&text).unwrap_or(Self {
            clock_enabled: true,
            brightness: None,
        })
    }

    fn current(&self) -> Option<u32> {
        self.brightness
            .map(|b| (b.clamp(0.0, 1.0) * 255.0).round() as u32)
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Picture {
    Ringing,
    Number(u32, Instant),
    Setup(String),
    Time,
}

async fn draw(
    mut screen: Screen,
    animation: Vec<(Face, Duration)>,
    mut wish: watch::Receiver<Wish>,
    mut leds: watch::Receiver<State>,
) {
    let (mut picture, mut step) = (Picture::Time, 0);
    let (mut flashed, mut volume) = (0, None);
    loop {
        let now = Instant::now();
        let wished = wish.borrow_and_update().clone();
        let lights = leds.borrow_and_update().clone();
        if let Some((n, Flash::Volume(level))) = lights.flash.filter(|(n, _)| *n != flashed) {
            flashed = n;
            volume = Some((u32::from(level) * 10, now + NUMBER_HOLD));
        }
        let ringing = lights.ringing() && !animation.is_empty();
        let wanted = pick(&wished, ringing, volume, now);
        step = if wanted == picture { step + 1 } else { 0 };
        picture = wanted;
        let (face, until) = match &picture {
            Picture::Ringing => {
                let (face, lasts) = animation[step % animation.len()];
                (face, now + lasts)
            }
            Picture::Number(n, until) => (glyphs(&format!("{n:>DIGITS$}")), *until),
            Picture::Setup(password) => {
                let faces = setup(password);
                (faces[step % faces.len()], now + SETUP_HOLD)
            }
            Picture::Time => {
                let clock = Timestamp::now().to_zoned_datetime(wished.tz);
                let left = 60 - u64::try_from(clock.second()).unwrap_or(0).min(59);
                let face = time(&clock.strftime("%H%M").to_string());
                (face, now + Duration::from_secs(left))
            }
        };
        screen.show(&face);
        let changed = tokio::select! {
            () = sleep_until(until) => Ok(()),
            changed = wish.changed() => changed,
            changed = leds.changed() => changed,
        };
        if changed.is_err() {
            return screen.show(&DARK);
        }
    }
}

fn pick(wish: &Wish, ringing: bool, volume: Option<(u32, Instant)>, now: Instant) -> Picture {
    if ringing {
        return Picture::Ringing;
    }
    let numbers = [volume, wish.number].into_iter().flatten();
    let newest = numbers
        .filter(|(_, until)| *until > now)
        .max_by_key(|(_, until)| *until);
    match (newest, &wish.password) {
        (Some((n, until)), _) => Picture::Number(n, until),
        (None, Some(password)) => Picture::Setup(password.clone()),
        (None, None) => Picture::Time,
    }
}

struct Screen {
    /// The brightness file of each segment.
    files: Vec<String>,
    shown: Option<Face>,
    failing: Edge,
}

impl Screen {
    fn new(segments: &str) -> Self {
        Self {
            files: SEGMENT_NAMES
                .map(|loc| segments.replace("{loc}", loc))
                .into(),
            shown: None,
            failing: Edge::new("clock"),
        }
    }

    /// Writes only the segments that changed.
    fn show(&mut self, face: &Face) {
        let before = self.shown.take();
        let changed = |i: &usize| before.is_none_or(|b| b[*i] != face[*i]);
        let written = (0..face.len())
            .filter(changed)
            .try_for_each(|i| std::fs::write(&self.files[i], face[i].to_string()));
        if written.is_ok() {
            self.shown = Some(*face);
        }
        self.failing.note(&written.map_err(|err| err.to_string()));
    }
}

#[cfg(test)]
mod tests {
    use stationd_core::testing::profile;
    use stationd_helpers::testing::temp_dir;
    use tokio::time::sleep;

    use super::*;
    use crate::leds::Show;

    fn lit(face: &Face) -> Vec<&'static str> {
        let mut lit: Vec<_> = std::iter::zip(SEGMENT_NAMES, face)
            .filter(|(_, v)| **v > 0)
            .map(|(name, _)| name)
            .collect();
        lit.sort_unstable_by_key(|name| (name.as_bytes()[1], name.as_bytes()[0]));
        lit
    }

    #[test]
    fn digits_light_their_segments() {
        // What the stock firmware showed at 19:04.
        let stock = "b1 c1 a2 b2 c2 d2 f2 g2 a3 b3 c3 d3 e3 f3 p3 q3 b4 c4 f4 g4";
        assert_eq!(lit(&time("1904")).join(" "), stock);
        let word = "a1 c1 d1 f1 g1 a2 d2 e2 f2 g2 d3 e3 f3 g3";
        assert_eq!(lit(&glyphs("SEt")).join(" "), word);
        assert_eq!(setup("12345678")[1..], [glyphs("1234"), glyphs("5678")]);
    }

    #[test]
    fn a_ring_goes_before_a_number_and_that_before_the_rest() {
        let now = Instant::now();
        let at = |ms| now + Duration::from_millis(ms);
        let mut wish = Wish {
            tz: TimeZone::UTC,
            number: Some((7, at(100))),
            password: Some("1".into()),
        };
        let volume = Some((40, at(50)));
        assert_eq!(pick(&wish, true, volume, now), Picture::Ringing);
        assert_eq!(pick(&wish, false, volume, now), Picture::Number(7, at(100)));
        assert_eq!(
            pick(&wish, false, volume, at(100)),
            Picture::Setup("1".into())
        );
        wish.password = None;
        assert_eq!(pick(&wish, false, None, at(100)), Picture::Time);
    }

    #[tokio::test(start_paused = true)]
    async fn the_clock_follows_the_volume_the_ring_and_the_setup() {
        let dir = temp_dir("clock");
        let screen = Screen::new(dir.join("{loc}").to_str().unwrap());
        let read = || {
            let value = |name| std::fs::read_to_string(dir.join(name)).unwrap();
            SEGMENT_NAMES.map(|name| value(name).parse::<u8>().unwrap())
        };
        let mut frame = DARK;
        frame[1] = 90;
        let leds = Leds::start(profile("generic"), None);
        let wish = watch::Sender::new(Wish {
            tz: TimeZone::UTC,
            number: None,
            password: None,
        });
        let animation = vec![(frame, Duration::from_millis(20))];
        tokio::spawn(draw(screen, animation, wish.subscribe(), leds.state()));
        let after = async |ms| {
            sleep(Duration::from_millis(ms)).await;
            read()
        };

        assert_eq!(after(10).await[COLON[0]], ON);
        leds.flash(Flash::Volume(4));
        assert_eq!(after(10).await, glyphs("  40"));
        assert_eq!(after(2000).await[COLON[0]], ON);
        let ring = leds.show(Show::Ringing);
        assert_eq!(after(50).await, frame);
        wish.send_modify(|w| w.password = Some("1234".into()));
        drop(ring);
        assert_eq!(after(10).await, glyphs(SETUP_WORD));
        assert_eq!(after(2000).await, glyphs("1234"));
        drop(wish);
        assert_eq!(after(10).await, DARK);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_stock_settings_are_read_and_their_absence_is_an_enabled_clock() {
        let dir = temp_dir("clock-saved");
        let path = dir.join("clock_display_settings.dat");
        assert!(Saved::read(&path).clock_enabled);
        let stock = r#"{"brightness":0.65490196078431373,"clockEnabled":false,"isClockOn":true}"#;
        std::fs::write(&path, stock).unwrap();
        let saved = Saved::read(&path);
        assert_eq!((saved.clock_enabled, saved.current()), (false, Some(167)));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
