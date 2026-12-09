//! The light ring in `own` mode: aliced's «listening» from the wake word to
//! the end of the phrase, its «thinking» until the answer sounds. The
//! frames are the speaker's own patterns, drawn into maind's ring
//! framebuffer, which the kernel's `ledfb-ring` trigger copies to the LEDs.
//! Writing an LED's brightness instead would detach it from that trigger.
//!
//! maind's animator may draw too (a volume change, a ringing timer): a
//! frame stationd did not draw makes it wait until maind's has settled,
//! and the ring is put back only while it still shows stationd's frame.
//! What the ring showed before outlives a crash in a file, put back by the
//! next start and by `--unblock`.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::watch;

use crate::journal::log;

pub const FB: &str = "/dev/fb0";
pub const PATTERNS: &str = "/system/vendor/quasar/ledpatterns/ring";
/// In tmpfs, like the duck: after a reboot maind draws from scratch.
pub const LEFT: &str = "/tmp/stationd-ring";
const LEDS: usize = 24;
const FRAME_BYTES: usize = LEDS * 3;
/// How long a frame of maind's must stay unchanged before it is drawn over.
const SETTLE: Duration = Duration::from_millis(500);

type Frame = [u8; FRAME_BYTES];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Show {
    Off,
    Listening,
    Thinking,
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
        let mut frames = Vec::new();
        let mut looped = None;
        for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
            if line == "loop" {
                looped = Some(frames.len());
                continue;
            }
            let words: Vec<&str> = line.split_whitespace().collect();
            let (ms, colours) = words.split_last()?;
            if colours.len() != LEDS {
                return None;
            }
            let mut frame = [0; FRAME_BYTES];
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

    fn load(dir: &Path, name: &str) -> Option<Self> {
        let path = dir.join(format!("{name}.led"));
        let pattern = std::fs::read_to_string(&path)
            .ok()
            .and_then(|t| Self::parse(&t));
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

/// The ring, drawn by a task of its own.
pub struct Ring {
    wanted: watch::Sender<Wanted>,
}

/// Keeps the ring lit until dropped, unless a newer hold took it over.
pub struct Hold {
    ring: Arc<Ring>,
    id: u64,
}

impl Ring {
    /// Puts back what a stopped stationd left on the ring, then draws the
    /// stock patterns from `patterns` into `fb`.
    pub fn spawn(fb: &Path, patterns: &Path, left: &Path) -> Arc<Self> {
        if let Err(err) = restore_left(fb, left) {
            log(format_args!("ring: {err}"));
        }
        let (wanted, rx) = watch::channel((0, Show::Off));
        let shows = [
            Pattern::load(patterns, "alice_listening"),
            Pattern::load(patterns, "alice_thinking"),
        ];
        let screen = Screen::new(fb.into(), left.into(), SETTLE);
        // Each fb0 read and write waits for the LEDs' I2C, 3 to 15 ms: on
        // the runtime they held up the player, and a busy runtime froze the ring.
        let drawn = std::thread::Builder::new().name("ring".into()).spawn(|| {
            match tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .build()
            {
                Ok(rt) => rt.block_on(draw(screen, shows, rx)),
                Err(err) => log(format_args!("ring: {err}")),
            }
        });
        if let Err(err) = drawn {
            log(format_args!("ring: {err}"));
        }
        Arc::new(Self { wanted })
    }

    pub fn speaker() -> Arc<Self> {
        Self::spawn(Path::new(FB), Path::new(PATTERNS), Path::new(LEFT))
    }

    /// «Listening» until [`Hold::think`] or the drop.
    pub fn hold(self: &Arc<Self>) -> Hold {
        let mut id = 0;
        self.wanted.send_modify(|(last, show)| {
            *last += 1;
            id = *last;
            *show = Show::Listening;
        });
        Hold {
            ring: self.clone(),
            id,
        }
    }

    /// A ring nothing draws, and what it would show.
    #[cfg(test)]
    pub(crate) fn idle() -> (Arc<Self>, watch::Receiver<(u64, Show)>) {
        let (wanted, rx) = watch::channel((0, Show::Off));
        (Arc::new(Self { wanted }), rx)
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
}

impl Drop for Hold {
    fn drop(&mut self) {
        self.ring.set(self.id, Show::Off);
    }
}

async fn draw(
    mut screen: Screen,
    shows: [Option<Pattern>; 2],
    mut wanted: watch::Receiver<Wanted>,
) {
    loop {
        let pattern = match wanted.borrow_and_update().1 {
            Show::Off => None,
            Show::Listening => shows[0].as_ref(),
            Show::Thinking => shows[1].as_ref(),
        };
        let Some(pattern) = pattern else {
            screen.release();
            if wanted.changed().await.is_err() {
                return;
            }
            continue;
        };
        for n in 0.. {
            let (frame, lasts) = pattern.frame(n);
            screen.show(frame);
            tokio::select! {
                () = tokio::time::sleep(*lasts) => {}
                changed = wanted.changed() => {
                    if changed.is_err() {
                        screen.release();
                        return;
                    }
                    break;
                }
            }
        }
    }
}

/// The framebuffer, as stationd shares it with maind.
struct Screen {
    path: PathBuf,
    left: PathBuf,
    settle: Duration,
    file: Option<File>,
    /// What the ring showed before stationd drew: put back when done.
    under: Option<Frame>,
    drawn: Option<Frame>,
    /// A frame stationd did not draw, and since when it is there.
    foreign: Option<(Frame, Instant)>,
    failed: bool,
}

impl Screen {
    fn new(path: PathBuf, left: PathBuf, settle: Duration) -> Self {
        Self {
            path,
            left,
            settle,
            file: None,
            under: None,
            drawn: None,
            foreign: None,
            failed: false,
        }
    }

    fn show(&mut self, frame: &Frame) {
        if let Err(err) = self.try_show(frame) {
            self.fail(&err);
        }
    }

    fn try_show(&mut self, frame: &Frame) -> io::Result<()> {
        let now = self.read()?;
        if self.under.is_none() {
            // Written first: a crash right after drawing still finds it.
            std::fs::write(&self.left, now)?;
            self.under = Some(now);
            self.drawn = Some(now);
        }
        if self.drawn != Some(now) {
            match self.foreign {
                Some((seen, since)) if seen == now && since.elapsed() >= self.settle => {
                    // maind's animation is over; what it left is to be put back.
                    std::fs::write(&self.left, now)?;
                    self.under = Some(now);
                }
                Some((seen, _)) if seen == now => return Ok(()),
                _ => {
                    if self.foreign.is_none() {
                        log(format_args!("ring: someone else drew, waiting"));
                    }
                    self.foreign = Some((now, Instant::now()));
                    return Ok(());
                }
            }
        }
        self.write(frame)?;
        self.drawn = Some(*frame);
        self.foreign = None;
        Ok(())
    }

    fn release(&mut self) {
        let Some(under) = self.under.take() else {
            return;
        };
        // Waiting on a frame we took for maind's must not leave the ring lit:
        // a frozen ring is worse than cutting one of maind's animations short.
        let ours = self.read().ok() == self.drawn || self.foreign.is_some();
        if ours && let Err(err) = self.write(&under) {
            self.fail(&err);
        }
        if let Err(err) = remove(&self.left) {
            self.fail(&err);
        }
        self.drawn = None;
        self.foreign = None;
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
        let mut frame = [0; FRAME_BYTES];
        self.file()?.read_exact(&mut frame)?;
        Ok(frame)
    }

    fn write(&mut self, frame: &Frame) -> io::Result<()> {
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

/// Puts back what the ring showed before a stopped stationd drew on it.
pub fn restore_left(fb: &Path, left: &Path) -> io::Result<()> {
    let under = match std::fs::read(left) {
        Ok(under) => under,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err),
    };
    if under.len() == FRAME_BYTES {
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
        let mut screen = Screen::new(fb.clone(), left.clone(), Duration::ZERO);
        screen.show(&[1; FRAME_BYTES]);
        assert_eq!(std::fs::read(&fb).unwrap(), [1; FRAME_BYTES]);
        assert_eq!(std::fs::read(&left).unwrap(), before, "kept for a crash");
        screen.release();
        assert_eq!(std::fs::read(&fb).unwrap(), before);
        assert!(!left.exists());

        screen.show(&[1; FRAME_BYTES]);
        let maind = [9; FRAME_BYTES];
        std::fs::write(&fb, maind).unwrap();
        screen.show(&[2; FRAME_BYTES]);
        assert_eq!(
            std::fs::read(&fb).unwrap(),
            maind,
            "maind's frame is left alone"
        );
        screen.release();
        assert_eq!(
            std::fs::read(&fb).unwrap(),
            before,
            "but the ring is not left lit while waiting"
        );

        screen.show(&[1; FRAME_BYTES]);
        std::fs::write(&fb, maind).unwrap();
        screen.show(&[2; FRAME_BYTES]);
        screen.show(&[3; FRAME_BYTES]);
        assert_eq!(
            std::fs::read(&fb).unwrap(),
            [3; FRAME_BYTES],
            "drawn once maind settled"
        );
        screen.release();
        assert_eq!(
            std::fs::read(&fb).unwrap(),
            maind,
            "what maind left comes back"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_crash_is_put_right_by_the_next_start() {
        let dir = temp();
        let (fb, left) = (dir.join("fb"), dir.join("left"));
        std::fs::write(&fb, [5; FRAME_BYTES]).unwrap();
        let mut screen = Screen::new(fb.clone(), left.clone(), SETTLE);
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
        let ring = Ring::spawn(&fb, &dir, &left);
        let hold = ring.hold();
        hold.think();
        let read = || std::fs::read(&fb).unwrap();
        assert!(block_until(|| read() == [2; FRAME_BYTES]), "thinking");
        drop(hold);
        assert!(block_until(|| read() == before && !left.exists()), "out");
        std::fs::remove_dir_all(dir).unwrap();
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
