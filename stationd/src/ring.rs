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

use crate::journal::log;

pub const FB: &str = "/dev/fb0";
pub const PATTERNS: &str = "/system/vendor/quasar/ledpatterns/ring";
/// In tmpfs, like the duck: after a reboot maind draws from scratch.
pub const LEFT: &str = "/tmp/stationd-ring";
pub const LOGO_FB: &str = "/dev/fb1";
pub const LOGO_PATTERNS: &str = "/system/vendor/quasar/ledpatterns/oknix";
pub const LOGO_LEFT: &str = "/tmp/stationd-logo";
const LEDS: usize = 24;
const LOGO_LEDS: usize = 6;
#[cfg(test)]
const FRAME_BYTES: usize = LEDS * 3;
/// The logo while the microphones are off; the framebuffer's order.
const LOGO_MUTED: [u8; 3] = [0, 0, 0xff];
/// A frame shown this long is written twice: see [`Screen::again`].
const HELD: Duration = Duration::from_millis(100);
/// How often a frame held for good is checked to be still there.
const KEEP_EVERY: Duration = Duration::from_millis(500);
/// After the last frame of a hold, when it is written once more.
const SETTLE_AFTER: Duration = Duration::from_millis(150);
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
    Ringing,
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

    fn parse_for(text: &str, leds: usize) -> Option<Self> {
        let mut frames = Vec::new();
        let mut looped = None;
        for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
            // Hints to maind's loader, not frames.
            if line == "no_size_optimization" || line.starts_with("smooth ") {
                continue;
            }
            if line == "loop" {
                looped = Some(frames.len());
                continue;
            }
            let words: Vec<&str> = line.split_whitespace().collect();
            let (ms, colours) = words.split_last()?;
            if colours.len() != leds {
                return None;
            }
            let mut frame = vec![0; leds * 3];
            for (pixel, colour) in frame.as_chunks_mut::<3>().0.iter_mut().zip(colours) {
                let rgb = u32::from_str_radix(colour, 16).ok()?.to_be_bytes();
                // The framebuffer holds blue, green, red.
                pixel.copy_from_slice(&[rgb[3], rgb[2], rgb[1]]);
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
    ringing: Option<Pattern>,
    volume: Option<Pattern>,
    mute: Option<Pattern>,
    unmute: Option<Pattern>,
    cancel: Option<Pattern>,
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
            ringing: own_load("timer"),
            volume: own_load("volume"),
            mute: own_load("mute"),
            unmute: own_load("unmute"),
            cancel: own_load("alice_listening_out"),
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
            cancel: load("alice_listening_out"),
            muted: Some(LOGO_MUTED.repeat(LOGO_LEDS)),
            ..Self::default()
        }
    }

    /// Every lit frame stationd may leave on the screen.
    fn lit(&self) -> HashSet<Frame> {
        let all = [
            &self.listening,
            &self.thinking,
            &self.speaking,
            &self.ringing,
            &self.volume,
            &self.mute,
            &self.unmute,
            &self.cancel,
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
            Show::Ringing => self.ringing.as_ref(),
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

    /// The ring, and the logo with `own`.
    pub fn speaker(own: bool) -> Arc<Self> {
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

    fn spawn_on(screens: Vec<(&Path, &Path, usize, Patterns)>) -> Arc<Self> {
        let (wanted, rx) = watch::channel((0, Show::Off));
        let (flashes, flashed) = watch::channel((0, None));
        let (muted, mute) = watch::channel(false);
        for (fb, left, leds, shows) in screens {
            if let Err(err) = restore_left(fb, left) {
                log(format_args!("ring: {err}"));
            }
            let mut screen = Screen::new(fb.into(), left.into(), leds);
            screen.ours = shows.lit();
            let (rx, flashed, mute) = (rx.clone(), flashed.clone(), mute.clone());
            // Each fb0 read and write waits for the LEDs' I2C, 3 to 15 ms: on
            // the runtime they held up the player, and a busy runtime froze the ring.
            let drawn = std::thread::Builder::new().name("ring".into()).spawn(|| {
                match tokio::runtime::Builder::new_current_thread()
                    .enable_time()
                    .build()
                {
                    Ok(rt) => rt.block_on(draw(screen, shows, rx, flashed, mute)),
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
    #[cfg(test)]
    pub(crate) fn idle() -> (Arc<Self>, watch::Receiver<(u64, Show)>) {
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
    mut screen: Screen,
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
            for (frame, lasts) in &frames {
                screen.show(frame);
                if *lasts >= HELD {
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
    settle_after: Duration,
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
            settle_after: SETTLE_AFTER,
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
            if let Err(err) = self.write(&back).and_then(|()| self.settle(&back)) {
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
    /// or the logo's red, came on a second late, with whatever came next.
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

    /// Writes `last` again a moment later, through a frame a step brighter so
    /// that every LED changes. The last of a quick run of frames sometimes
    /// never reaches the LEDs, while fb0 and the LEDs' brightness in sysfs
    /// both say it did: the ring stayed lit on a frame of «thinking».
    fn settle(&mut self, last: &[u8]) -> io::Result<()> {
        std::thread::sleep(self.settle_after);
        if self.read()? != last {
            return Ok(());
        }
        let nudged: Vec<u8> = last.iter().map(|b| b.saturating_add(1)).collect();
        self.write(&nudged)?;
        self.write(last)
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
    fn the_last_frame_is_written_again_unless_maind_drew_meanwhile() {
        let dir = temp();
        let (fb, left) = (dir.join("fb"), dir.join("left"));
        std::fs::write(&fb, [0; FRAME_BYTES]).unwrap();
        let mut screen = Screen::new(fb.clone(), left.clone(), LEDS);
        screen.settle_after = Duration::from_millis(200);
        screen.show(&[3; FRAME_BYTES]);
        screen.release();
        assert_eq!(std::fs::read(&fb).unwrap(), [0; FRAME_BYTES]);

        screen.show(&[3; FRAME_BYTES]);
        let maind = std::thread::spawn({
            let fb = fb.clone();
            move || {
                std::thread::sleep(Duration::from_millis(50));
                std::fs::write(&fb, [9; FRAME_BYTES]).unwrap();
            }
        });
        screen.release();
        maind.join().unwrap();
        assert_eq!(
            std::fs::read(&fb).unwrap(),
            [9; FRAME_BYTES],
            "maind's frame stays"
        );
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
}
