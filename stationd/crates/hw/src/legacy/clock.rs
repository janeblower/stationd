//! The segment clock: `HH:MM` with a steady colon, drawn LED by LED like
//! maind's `leds.clock` (quasar.cfg). Digits sit at positions 1–4, the colon
//! is `p3` and `q3`; the rest of the 45 LEDs stay dark. The brightness is the
//! chips' current: it starts from maind's saved clock settings and then
//! follows the light sensor, together with the ring's backlight. A volume
//! change shows its level for a while instead, as maind's
//! `sc_led_number_animation` does. While a timer or alarm rings, maind's
//! ringing animation plays instead. While the Wi-Fi setup network is up,
//! the clock says `SEt` and then the network's password, four digits at a
//! time.

use std::collections::BTreeSet;
use std::time::Duration;

use jiff::Timestamp;
use jiff::tz::TimeZone;
use serde::Deserialize;
use tokio::sync::{mpsc, watch};

use crate::legacy::ring::Show;
use stationd_helpers::journal::log;

mod light;
mod ringing;

const LED: &str = "/sys/class/leds/cucumber:white:clock-";
static CURRENTS: [&str; 2] = [
    "/sys/bus/i2c/devices/3-0037/current",
    "/sys/bus/i2c/devices/3-0021/current",
];
const SETTINGS: &str = "/data/quasar/data/clock_display_settings.dat";
const ON: &str = "255";
const OFF: &str = "0";
/// How long a number stays before the time comes back.
const NUMBER_HOLD: Duration = Duration::from_secs(2);
const SETUP_HOLD: Duration = Duration::from_secs(2);
const SETUP_WORD: &str = "SEt";

const LOCATIONS: [&str; 45] = [
    "a1", "b1", "c1", "d1", "e1", "f1", "g1", "a2", "b2", "c2", "d2", "e2", "f2", "g2", "a3", "b3",
    "c3", "d3", "e3", "f3", "g3", "a4", "b4", "c4", "d4", "e4", "f4", "g4", "p1", "p2", "p3", "p4",
    "p5", "q1", "q2", "q3", "q4", "q5", "h1", "h2", "l1", "l2", "m1", "m2", "deg",
];

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Settings {
    brightness: f64,
    clock_enabled: bool,
}

fn segments(digit: char) -> &'static str {
    match digit {
        '0' => "abcdef",
        '1' => "bc",
        '2' => "abdeg",
        '3' => "abcdg",
        '4' => "bcfg",
        '5' => "acdfg",
        '6' => "acdefg",
        '7' => "abc",
        '8' => "abcdefg",
        '9' => "abcdfg",
        'S' => "acdfg",
        'E' => "adefg",
        't' => "defg",
        _ => "",
    }
}

/// The LEDs lit for `HH:MM`.
pub fn lit(time: &str) -> BTreeSet<String> {
    let mut on: BTreeSet<String> = ["p3", "q3"].map(String::from).into();
    for (position, digit) in time.chars().filter(char::is_ascii_digit).enumerate() {
        on.extend(
            segments(digit)
                .chars()
                .map(|s| format!("{s}{}", position + 1)),
        );
    }
    on
}

/// The LEDs lit for `n`, right-aligned and without the colon.
pub fn number(n: u32) -> BTreeSet<String> {
    let mut on = BTreeSet::new();
    for (position, digit) in format!("{n:>4}").chars().enumerate() {
        on.extend(
            segments(digit)
                .chars()
                .map(|s| format!("{s}{}", position + 1)),
        );
    }
    on
}

/// The LEDs lit for up to four characters of [`segments`], left-aligned.
pub fn word(text: &str) -> BTreeSet<String> {
    let mut on = BTreeSet::new();
    for (position, c) in text.chars().take(4).enumerate() {
        on.extend(segments(c).chars().map(|s| format!("{s}{}", position + 1)));
    }
    on
}

/// What the clock cycles through while the setup network is up.
fn setup_faces(password: &str) -> Vec<BTreeSet<String>> {
    let digits: Vec<char> = password.chars().collect();
    std::iter::once(word(SETUP_WORD))
        .chain(
            digits
                .chunks(4)
                .map(|c| word(&c.iter().collect::<String>())),
        )
        .collect()
}

/// Draws the time every minute, each of `numbers` for a while, the
/// ringing animation while `shown` rings and the setup network's
/// `password` while it shows that; leaves the clock alone when maind's
/// settings turned it off.
pub async fn run(
    tz: TimeZone,
    mut numbers: mpsc::UnboundedReceiver<u32>,
    mut shown: watch::Receiver<(u64, Show)>,
    password: String,
) {
    let settings = std::fs::read(SETTINGS)
        .ok()
        .and_then(|s| serde_json::from_slice::<Settings>(&s).ok());
    if settings.as_ref().is_some_and(|s| !s.clock_enabled) {
        log(format_args!("clock: off in {SETTINGS}"));
        tokio::spawn(light::run(None));
        return;
    }
    let current = settings.map(|s| (s.brightness.clamp(0.0, 1.0) * 255.0).round() as u32);
    if let Some(current) = current {
        for path in CURRENTS {
            if let Err(err) = std::fs::write(path, current.to_string()) {
                log(format_args!("clock: {path}: {err}"));
            }
        }
    }
    tokio::spawn(light::run(Some((&CURRENTS, current))));
    let animation = ringing::load().map(std::sync::Arc::new);
    let mut face = Face::default();
    loop {
        let now = Timestamp::now().to_zoned_datetime(tz.clone());
        face.show(lit(&now.strftime("%H:%M").to_string()));
        let past = u64::try_from(now.second()).unwrap_or(0);
        let minute = tokio::time::sleep(Duration::from_secs(60 - past.min(59)));
        let woke = tokio::select! {
            () = minute => None,
            Some(n) = numbers.recv() => Some(Some(n)),
            Ok(()) = shown.changed() => Some(None),
        };
        let Some(woke) = woke else { continue };
        let Some(mut n) = woke else {
            if shown.borrow_and_update().1 == Show::Setup {
                'setup: for face_now in setup_faces(&password).into_iter().cycle() {
                    face.show(face_now);
                    tokio::select! {
                        () = tokio::time::sleep(SETUP_HOLD) => {}
                        _ = shown.changed() => break 'setup,
                    }
                }
                // What it changed to is drawn next time round.
                shown.mark_changed();
                continue;
            }
            let rings = shown.borrow().1 == Show::Ringing;
            if let Some(frames) = animation.clone().filter(|_| rings) {
                face.show(BTreeSet::new());
                let shown = shown.clone();
                let played =
                    tokio::task::spawn_blocking(move || ringing::play(&frames, &shown, LED));
                let _ = played.await;
                face.shown = None;
            }
            continue;
        };
        loop {
            face.show(number(n));
            match tokio::time::timeout(NUMBER_HOLD, numbers.recv()).await {
                Ok(Some(next)) => n = next,
                _ => break,
            }
        }
    }
}

/// What the clock shows.
#[derive(Default)]
struct Face {
    shown: Option<BTreeSet<String>>,
    failing: bool,
}

impl Face {
    fn show(&mut self, on: BTreeSet<String>) {
        if self.shown.as_ref() == Some(&on) {
            return;
        }
        match draw(&on, self.shown.as_ref()) {
            Ok(()) => {
                self.shown = Some(on);
                self.failing = false;
            }
            Err(err) => {
                if !self.failing {
                    log(format_args!("clock: {err}"));
                }
                self.failing = true;
                self.shown = None;
            }
        }
    }
}

/// Writes only the LEDs that changed since `before`; all of them at first.
fn draw(on: &BTreeSet<String>, before: Option<&BTreeSet<String>>) -> std::io::Result<()> {
    for location in LOCATIONS {
        let lit = on.contains(location);
        if before.is_some_and(|b| b.contains(location) == lit) {
            continue;
        }
        std::fs::write(
            format!("{LED}{location}/brightness"),
            if lit { ON } else { OFF },
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(locations: &str) -> BTreeSet<String> {
        locations.split_whitespace().map(String::from).collect()
    }

    #[test]
    fn digits_light_their_segments() {
        // What maind showed on the speaker at 19:04.
        assert_eq!(
            lit("19:04"),
            set("b1 c1 a2 b2 c2 d2 f2 g2 a3 b3 c3 d3 e3 f3 b4 c4 f4 g4 p3 q3")
        );
        assert_eq!(lit("08:27").len(), 6 + 7 + 5 + 3 + 2);
        assert!(lit("00:00").iter().all(|l| LOCATIONS.contains(&l.as_str())));
    }

    #[test]
    fn the_setup_word_and_password_take_turns() {
        let faces = setup_faces("12345678");
        assert_eq!(faces.len(), 3);
        assert_eq!(faces[0], set("a1 c1 d1 f1 g1 a2 d2 e2 f2 g2 d3 e3 f3 g3"));
        assert_eq!(faces[2], word("5678"));
        assert_eq!(faces[1], number(1234));
    }

    #[test]
    fn a_number_is_right_aligned_without_the_colon() {
        assert_eq!(number(40), set("b3 c3 f3 g3 a4 b4 c4 d4 e4 f4"));
        assert_eq!(number(0), set("a4 b4 c4 d4 e4 f4"));
        assert_eq!(number(100).len(), 2 + 6 + 6);
    }

    #[test]
    fn the_saved_settings_parse() {
        let s: Settings = serde_json::from_str(
            r#"{"brightness":0.65490196078431373,"clockEnabled":true,"isClockOn":true,"showClockDuringDnd":true}"#,
        )
        .unwrap();
        assert!(s.clock_enabled);
        assert_eq!((s.brightness * 255.0).round(), 167.0);
    }
}
