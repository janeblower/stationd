//! Ducking in `own` mode: maind's player is turned down while stationd
//! listens and answers, as aliced did. maind keeps its volume on the
//! softvol "Master" of `pcm.speakers`, which stationd's speech would pass
//! too; so stationd lowers that control and plays its speech past it,
//! straight into the dmix, at the gain Master had (see [`gain`]).
//!
//! A duck outlives a crash in a file: the next start and `--unblock` put
//! the volume back, unless maind has set a new one meanwhile.

use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, PoisonError};

use crate::journal::log;

const CONTROL: &str = "name=Master Playback Volume";
/// `pcm.speakers` in the speaker's /etc/asound.conf: softvol from -60 dB
/// at 1 to 0 dB at 255, 0 is silence.
const MIN_DB: f32 = -60.0;
const MAX_VALUE: f32 = 255.0;
/// How far maind's player goes down; aliced's own depth is not known.
const DUCK_DB: f32 = 15.0;
/// In tmpfs: after a reboot maind sets Master itself.
pub const LEFT: &str = "/tmp/stationd-ducked";

/// The Master control.
pub trait Mixer: Send + Sync {
    fn get(&self) -> io::Result<u8>;
    fn set(&self, value: u8) -> io::Result<()>;
}

/// The speaker's `amixer`.
pub struct Amixer;

impl Mixer for Amixer {
    fn get(&self) -> io::Result<u8> {
        let out = Command::new("amixer").args(["cget", CONTROL]).output()?;
        let text = String::from_utf8_lossy(&out.stdout);
        values(&text).ok_or_else(|| io::Error::other(format!("amixer cget: {}", text.trim())))
    }

    fn set(&self, value: u8) -> io::Result<()> {
        let both = format!("{value},{value}");
        let status = Command::new("amixer")
            .args(["-q", "cset", CONTROL, &both])
            .status()?;
        if status.success() {
            Ok(())
        } else {
            Err(io::Error::other(format!("amixer cset: {status}")))
        }
    }
}

/// The first value of `amixer cget`'s `: values=82,82` line.
fn values(text: &str) -> Option<u8> {
    let line = text
        .lines()
        .find_map(|l| l.trim().strip_prefix(": values="))?;
    line.split(',').next()?.trim().parse().ok()
}

/// Linear gain of the softvol at `value`.
pub fn gain(value: u8) -> f32 {
    if value == 0 {
        return 0.0;
    }
    let db = MIN_DB - MIN_DB * f32::from(value) / MAX_VALUE;
    10f32.powf(db / 20.0)
}

fn lowered(value: u8) -> u8 {
    let steps = (DUCK_DB / (-MIN_DB / MAX_VALUE)).round() as u8;
    value.saturating_sub(steps).max(1)
}

/// Shared by every answer: the first to hold it lowers Master, the last
/// to let go puts it back.
pub struct Ducker {
    mixer: Box<dyn Mixer>,
    left: PathBuf,
    held: Mutex<Held>,
}

#[derive(Default)]
struct Held {
    count: usize,
    /// Master before and after lowering.
    levels: Option<(u8, u8)>,
}

/// Holds maind's player down until dropped.
pub struct Duck(Arc<Ducker>);

impl Drop for Duck {
    fn drop(&mut self) {
        self.0.release();
    }
}

impl Ducker {
    pub fn new(mixer: Box<dyn Mixer>, left: impl Into<PathBuf>) -> Self {
        Self {
            mixer,
            left: left.into(),
            held: Mutex::default(),
        }
    }

    pub fn speaker() -> Self {
        Self::new(Box::new(Amixer), LEFT)
    }

    pub fn hold(self: &Arc<Self>) -> Duck {
        let mut held = self.lock();
        held.count += 1;
        if held.count == 1 {
            held.levels = self.lower().unwrap_or_else(|err| {
                log(format_args!("duck: {err}"));
                None
            });
        }
        Duck(self.clone())
    }

    /// Master as maind set it, also while lowered; `None` if unreadable.
    /// A volume set while lowered, as by «громкость шесть», becomes the
    /// level and is lowered in turn.
    pub fn level(&self) -> Option<u8> {
        let mut held = self.lock();
        let now = self.mixer.get().ok();
        let Some((before, after)) = held.levels else {
            return now;
        };
        match now {
            Some(now) if now != after => {
                held.levels = self.lower().unwrap_or_else(|err| {
                    log(format_args!("duck: {err}"));
                    None
                });
                if held.levels.is_none() {
                    let _ = remove(&self.left);
                }
                Some(now)
            }
            _ => Some(before),
        }
    }

    /// Puts back the volume a stopped stationd left lowered.
    pub fn restore_left(&self) -> io::Result<()> {
        let text = match std::fs::read_to_string(&self.left) {
            Ok(text) => text,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(err) => return Err(err),
        };
        let mut words = text.split_whitespace().map(str::parse::<u8>);
        match (words.next(), words.next()) {
            (Some(Ok(before)), Some(Ok(after))) => self.put_back(before, after),
            _ => remove(&self.left),
        }
    }

    fn lower(&self) -> io::Result<Option<(u8, u8)>> {
        let before = self.mixer.get()?;
        let after = lowered(before);
        if after >= before {
            return Ok(None);
        }
        // Written first: a crash right after the change still finds it.
        std::fs::write(&self.left, format!("{before} {after}\n"))?;
        if let Err(err) = self.mixer.set(after) {
            let _ = remove(&self.left);
            return Err(err);
        }
        Ok(Some((before, after)))
    }

    fn release(&self) {
        let mut held = self.lock();
        held.count = held.count.saturating_sub(1);
        if held.count > 0 {
            return;
        }
        if let Some((before, after)) = held.levels.take()
            && let Err(err) = self.put_back(before, after)
        {
            log(format_args!("duck: {err}"));
        }
    }

    /// Back to `before` unless maind changed the volume while lowered:
    /// then its new level stands.
    fn put_back(&self, before: u8, after: u8) -> io::Result<()> {
        if self.mixer.get()? == after {
            self.mixer.set(before)?;
        }
        remove(&self.left)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Held> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn remove(path: &Path) -> io::Result<()> {
    match std::fs::remove_file(path) {
        Err(err) if err.kind() != io::ErrorKind::NotFound => Err(err),
        _ => Ok(()),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU8, Ordering};

    /// A Master control in memory; `Arc` so the test still sees it.
    #[derive(Clone)]
    pub(crate) struct Fake(pub Arc<AtomicU8>);

    impl Mixer for Fake {
        fn get(&self) -> io::Result<u8> {
            Ok(self.0.load(Ordering::SeqCst))
        }

        fn set(&self, value: u8) -> io::Result<()> {
            self.0.store(value, Ordering::SeqCst);
            Ok(())
        }
    }

    pub(crate) fn ducker(value: u8) -> (Arc<Ducker>, Arc<AtomicU8>, PathBuf) {
        let master = Arc::new(AtomicU8::new(value));
        let left = std::env::temp_dir().join(format!("stationd-duck-{}", uuid::Uuid::new_v4()));
        let ducker = Arc::new(Ducker::new(Box::new(Fake(master.clone())), &left));
        (ducker, master, left)
    }

    #[test]
    fn reads_amixer_values() {
        let out = "numid=60,iface=MIXER,name='Master Playback Volume'\n  ; type=INTEGER\n  : values=82,82\n  | dBscale-min=-60.00dB\n";
        assert_eq!(values(out), Some(82));
        assert_eq!(values("nothing"), None);
    }

    #[test]
    fn gain_follows_the_softvol_scale() {
        assert_eq!(gain(0), 0.0);
        assert!((gain(255) - 1.0).abs() < 1e-6);
        // 82 is about -40.7 dB.
        assert!((gain(82) - 0.0092).abs() < 0.0005, "{}", gain(82));
        assert_eq!(lowered(82), 18);
        assert_eq!(lowered(40), 1);
        assert_eq!(lowered(1), 1);
    }

    #[test]
    fn lowers_once_for_overlapping_holds_and_puts_back_after_the_last() {
        let (ducker, master, left) = ducker(82);
        let first = ducker.hold();
        assert_eq!(master.load(Ordering::SeqCst), 18);
        assert_eq!(std::fs::read_to_string(&left).unwrap(), "82 18\n");
        let second = ducker.hold();
        assert_eq!(ducker.level(), Some(82));
        drop(first);
        assert_eq!(master.load(Ordering::SeqCst), 18);
        drop(second);
        assert_eq!(master.load(Ordering::SeqCst), 82);
        assert!(!left.exists());
    }

    #[test]
    fn a_volume_changed_while_lowered_is_kept() {
        let (ducker, master, left) = ducker(120);
        let duck = ducker.hold();
        master.store(200, Ordering::SeqCst);
        drop(duck);
        assert_eq!(master.load(Ordering::SeqCst), 200);
        assert!(!left.exists());
    }

    #[test]
    fn a_volume_set_while_lowered_becomes_the_level() {
        let (ducker, master, left) = ducker(82);
        let duck = ducker.hold();
        master.store(168, Ordering::SeqCst);
        assert_eq!(ducker.level(), Some(168));
        assert_eq!(master.load(Ordering::SeqCst), 104);
        assert_eq!(
            std::fs::read_to_string(&left).unwrap(),
            "168 104
"
        );
        assert_eq!(ducker.level(), Some(168));
        drop(duck);
        assert_eq!(master.load(Ordering::SeqCst), 168);
        assert!(!left.exists());
    }

    #[test]
    fn silence_is_not_lowered() {
        let (ducker, master, left) = ducker(0);
        let duck = ducker.hold();
        assert_eq!(master.load(Ordering::SeqCst), 0);
        assert!(!left.exists());
        drop(duck);
        assert_eq!(ducker.level(), Some(0));
    }

    #[test]
    fn a_duck_left_by_a_crash_is_put_back() {
        let (ducker, master, left) = ducker(82);
        std::mem::forget(ducker.hold());
        assert_eq!(master.load(Ordering::SeqCst), 18);
        let restarted = Ducker::new(Box::new(Fake(master.clone())), &left);
        restarted.restore_left().unwrap();
        assert_eq!(master.load(Ordering::SeqCst), 82);
        assert!(!left.exists());
        restarted.restore_left().unwrap();
        std::fs::write(&left, "junk").unwrap();
        restarted.restore_left().unwrap();
        assert!(!left.exists());
    }
}
