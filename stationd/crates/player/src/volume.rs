//! The user's volume and how loud everything else is beside it.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use stationd_core::Profile;
use stationd_helpers::journal::{Edge, log};
use stationd_helpers::{child, lock};

/// Where the stock firmware keeps the volume, 0–20, two steps a level; it
/// reads the files again after a rollback.
const QUASAR_DATA: &str = "/data/quasar/data";
const LEVEL_FILE: &str = "last_vendor_volume";
const MUTED_FILE: &str = "is_speaker_muted";
const STEPS_A_LEVEL: u32 = 2;

const MAX_LEVEL: u8 = 10;
const DEFAULT_LEVEL: u8 = 5;
const ALSA_MAX: f32 = 255.0;
const DUCK_DB: f32 = 15.0;
/// ALSA has no `Master` until something has played once after the boot.
const RETRY: Duration = Duration::from_secs(1);

const RISE_FROM: u8 = 2;
const RISE: Duration = Duration::from_secs(120);

/// How loud a sound is, asked again as it plays.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    /// The user's level, `percent` of it by amplitude: 100, less at night or in
    /// a whisper.
    User { percent: u8 },
    /// 0–10 whatever the user's level is.
    Fixed(u8),
    /// From level 2 to `max` in two minutes.
    Rising { max: u8 },
}

#[derive(Clone, Copy)]
struct Levels {
    level: u8,
    muted: bool,
    cap: Option<u8>,
    /// The cap last requested by the caller (e.g. night skill's 60s timer),
    /// so repeating the same cap does not undo a manual volume raise.
    requested_cap: Option<u8>,
    ducks: usize,
}

/// The only writer of ALSA's `Master`.
pub struct Volume {
    profile: &'static Profile,
    data: PathBuf,
    kept: Edge,
    levels: Mutex<Levels>,
    master: Sender<u8>,
}

impl Volume {
    /// Sets `Master` from the level kept on disk.
    pub fn start(p: &'static Profile) -> Arc<Self> {
        Self::with(p, Path::new(QUASAR_DATA), set_master)
    }

    fn with(
        profile: &'static Profile,
        data: &Path,
        set: impl FnMut(u8) -> Result<(), String> + Send + 'static,
    ) -> Arc<Self> {
        let (level, muted) = read(data).unwrap_or((DEFAULT_LEVEL, false));
        let (master, values) = mpsc::channel();
        let started = std::thread::Builder::new()
            .name("volume".into())
            .spawn(move || follow(&values, set));
        if let Err(err) = started {
            log(format_args!("volume: {err}"));
        }
        let volume = Self {
            profile,
            data: data.into(),
            kept: Edge::new("volume file"),
            levels: Mutex::new(Levels {
                level,
                muted,
                cap: None,
                requested_cap: None,
                ducks: 0,
            }),
            master,
        };
        volume.change(|_| {});
        Arc::new(volume)
    }

    /// Unmutes; above the cap it moves the cap. Gives the level set.
    pub fn set(&self, level: u8) -> u8 {
        self.change(|l| l.set(level))
    }

    pub fn step(&self, d: i8) -> u8 {
        self.change(|l| l.set(l.level.saturating_add_signed(d)))
    }

    pub fn mute(&self, on: bool) {
        self.change(|l| l.muted = on);
    }

    /// Lowers a higher level, never raises one. Repeating the same cap keeps
    /// any manual override until the cap itself changes or is lifted.
    pub fn cap(&self, c: Option<u8>) {
        self.change(|l| {
            if l.requested_cap == c {
                return;
            }
            l.requested_cap = c;
            l.cap = c;
            l.level = l.level.min(c.unwrap_or(MAX_LEVEL));
        });
    }

    /// The level 0–10 and whether muted.
    pub fn now(&self) -> (u8, bool) {
        lock(&self.levels).heard()
    }

    /// Lowers what plays, Bluetooth too, until every guard is dropped.
    pub fn duck(self: &Arc<Self>) -> Duck {
        self.change(|l| l.ducks += 1);
        Duck(self.clone())
    }

    /// The gain of `level` for a sound past the softvol.
    pub(crate) fn gain(&self, level: Level, since: Duration) -> f32 {
        gain(self.profile, level, self.now(), since)
    }

    /// What the softvol leaves of a sound that goes through it.
    pub(crate) fn softvol(&self) -> f32 {
        softvol(self.profile, master(self.profile, &lock(&self.levels)))
    }

    fn change(&self, change: impl FnOnce(&mut Levels)) -> u8 {
        let mut levels = lock(&self.levels);
        let before = levels.heard();
        change(&mut levels);
        if levels.heard() != before {
            self.kept.note(&write(&self.data, levels.heard()));
        }
        let _ = self.master.send(master(self.profile, &levels));
        levels.level
    }
}

impl Levels {
    fn heard(&self) -> (u8, bool) {
        (self.level, self.muted)
    }

    fn set(&mut self, level: u8) {
        self.level = level.min(MAX_LEVEL);
        self.muted = false;
        self.cap = self.cap.map(|cap| cap.max(self.level));
    }
}

#[must_use = "dropped, the sound comes back"]
pub struct Duck(Arc<Volume>);

impl Drop for Duck {
    fn drop(&mut self) {
        self.0.change(|l| l.ducks = l.ducks.saturating_sub(1));
    }
}

fn read(data: &Path) -> Option<(u8, bool)> {
    let number = |file| -> Option<u32> {
        let text = std::fs::read_to_string(data.join(file)).ok()?;
        text.trim().parse().ok()
    };
    let level = number(LEVEL_FILE)?.div_ceil(STEPS_A_LEVEL);
    let level = u8::try_from(level).unwrap_or(MAX_LEVEL).min(MAX_LEVEL);
    Some((level, number(MUTED_FILE).unwrap_or(0) != 0))
}

fn write(data: &Path, (level, muted): (u8, bool)) -> Result<(), String> {
    let level = u32::from(level) * STEPS_A_LEVEL;
    std::fs::write(data.join(LEVEL_FILE), level.to_string())
        .and_then(|()| std::fs::write(data.join(MUTED_FILE), u8::from(muted).to_string()))
        .map_err(|err| err.to_string())
}

/// Carries out the newest value: a held button leaves no queue behind.
fn follow(values: &Receiver<u8>, mut set: impl FnMut(u8) -> Result<(), String>) {
    let edge = Edge::new("volume");
    let Ok(mut value) = values.recv() else {
        return;
    };
    loop {
        value = values.try_iter().last().unwrap_or(value);
        let done = set(value);
        edge.note(&done);
        let next = if done.is_ok() {
            values.recv().map_err(|_| RecvTimeoutError::Disconnected)
        } else {
            values.recv_timeout(RETRY)
        };
        match next {
            Ok(newer) => value = newer,
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

fn set_master(value: u8) -> Result<(), String> {
    let both = format!("{value},{value}");
    let out = child::command("amixer")
        .args(["-q", "cset", "name=Master Playback Volume", &both])
        .output()
        .map_err(|err| format!("amixer: {err}"))?;
    if out.status.success() {
        return Ok(());
    }
    let why = String::from_utf8_lossy(&out.stderr);
    Err(format!("amixer: {}, {}", out.status, why.trim()))
}

/// `Master` for the user's level, lowered while ducked but never to silence.
fn master(p: &Profile, l: &Levels) -> u8 {
    if l.muted {
        return 0;
    }
    let value = alsa(&p.volume_map, l.level);
    // With no way past the softvol the answer would be lowered, too.
    if l.ducks == 0 || value == 0 || p.speaker.direct.is_none() {
        return value;
    }
    let steps = (DUCK_DB * ALSA_MAX / -p.speaker.softvol_min_db).round() as u8;
    value.saturating_sub(steps).max(1)
}

/// `Master` for a level by the model's curve, linear between its points.
fn alsa(map: &[(u32, u32)], level: u8) -> u8 {
    let at = u32::from(level) * STEPS_A_LEVEL;
    let value = match map.windows(2).find(|w| at <= w[1].0) {
        Some(&[(x0, y0), (x1, y1)]) if at > x0 => {
            let (run, rise) = (x1 - x0, y1.saturating_sub(y0));
            y0 + ((at - x0) * rise + run / 2) / run
        }
        Some(points) => points[0].1,
        None => map.last().map_or(0, |last| last.1),
    };
    u8::try_from(value).unwrap_or(u8::MAX)
}

/// The linear gain of the softvol at `value`.
fn softvol(p: &Profile, value: u8) -> f32 {
    if value == 0 {
        return 0.0;
    }
    let db = p.speaker.softvol_min_db * (1.0 - f32::from(value) / ALSA_MAX);
    10f32.powf(db / 20.0)
}

/// The gain of `level` for the user's `(level, muted)`, `since` its sound
/// began.
fn gain(p: &Profile, level: Level, (user, muted): (u8, bool), since: Duration) -> f32 {
    let of = |level: u8| softvol(p, alsa(&p.volume_map, level.min(MAX_LEVEL)));
    match level {
        Level::User { .. } if muted => 0.0,
        Level::User { percent } => of(user) * f32::from(percent) / 100.0,
        Level::Fixed(level) => of(level),
        Level::Rising { max } => {
            let max = max.max(1);
            let (low, high) = (of(RISE_FROM.min(max)), of(max));
            let risen = (since.as_secs_f32() / RISE.as_secs_f32()).min(1.0);
            // Even in dB, so that it is heard to grow evenly.
            low * (high / low).powf(risen)
        }
    }
}

#[cfg(test)]
mod tests {
    use stationd_core::testing::profile;
    use stationd_helpers::testing::temp_dir;

    use super::*;

    const MIDI: &str = "cucumber";
    const LITE: &str = "yandexmicro";

    /// A volume over files that say `level` and `muted`, and what it sets.
    fn volume(level: &str, muted: &str) -> (Arc<Volume>, Receiver<u8>, PathBuf) {
        let dir = temp_dir("volume");
        std::fs::write(dir.join(LEVEL_FILE), level).unwrap();
        std::fs::write(dir.join(MUTED_FILE), muted).unwrap();
        let (tx, set) = mpsc::channel();
        let volume = Volume::with(profile(MIDI), &dir, move |value| {
            tx.send(value).map_err(|err| err.to_string())
        });
        (volume, set, dir)
    }

    fn next(set: &Receiver<u8>) -> u8 {
        set.recv_timeout(Duration::from_secs(5)).unwrap()
    }

    fn file(dir: &Path, name: &str) -> String {
        std::fs::read_to_string(dir.join(name)).unwrap()
    }

    #[test]
    fn levels_follow_the_curve_of_the_model() {
        let at = |id, level| alsa(&profile(id).volume_map, level);
        assert_eq!([0, 3, 10, 20].map(|l| at(MIDI, l)), [0, 103, 255, 255]);
        assert_eq!([0, 5, 10].map(|l| at(LITE, l)), [0, 128, 255]);
        // Measured live on a Lite: 7 of the stock scale is 89.
        assert_eq!(alsa(&[(0, 0), (10, 128)], 5), 128);
        let halves: Vec<_> = profile(LITE)
            .volume_map
            .iter()
            .map(|&(x, y)| (x * 2, y))
            .collect();
        assert_eq!(alsa(&halves, 7), 89);
        assert_eq!(alsa(&[], 5), 0);
    }

    #[test]
    fn the_kept_volume_comes_back_and_changes_are_kept() {
        let (volume, set, dir) = volume("6\n", "0\n");
        assert_eq!((volume.now(), next(&set)), ((3, false), 103));
        assert_eq!(volume.set(12), 10);
        assert_eq!((next(&set), file(&dir, LEVEL_FILE)), (255, "20".into()));
        volume.mute(true);
        assert_eq!((next(&set), file(&dir, MUTED_FILE)), (0, "1".into()));
        assert_eq!(volume.step(-1), 9);
        assert_eq!(volume.now(), (9, false), "a step unmutes");
        assert_eq!(file(&dir, MUTED_FILE), "0");
    }

    #[test]
    fn a_muted_speaker_starts_muted_and_a_bad_file_means_the_middle() {
        let (muted, set, _) = volume("19", "1");
        assert_eq!((muted.now(), next(&set)), ((10, true), 0));
        assert_eq!(volume("junk", "").0.now(), (DEFAULT_LEVEL, false));
        assert_eq!(volume("700", "0").0.now(), (MAX_LEVEL, false));
    }

    #[test]
    fn a_cap_lowers_and_a_higher_level_moves_it() {
        let (volume, _set, _) = volume("16", "0");
        volume.cap(Some(3));
        assert_eq!(volume.now(), (3, false));
        assert_eq!(volume.step(1), 4);
        // Repeating the same cap (e.g. night skill ticking every minute) keeps
        // the user's manual override.
        volume.cap(Some(3));
        assert_eq!(volume.now(), (4, false));
        volume.cap(None);
        assert_eq!(volume.now(), (4, false));
        // A new night applies the cap again.
        volume.cap(Some(3));
        assert_eq!(volume.now(), (3, false));
    }

    #[test]
    fn ducks_lower_once_and_a_level_set_meanwhile_stays() {
        let (volume, set, _) = volume("6", "0");
        assert_eq!(next(&set), 103);
        let first = volume.duck();
        assert_eq!(next(&set), 39);
        let second = volume.duck();
        assert_eq!(next(&set), 39);
        volume.set(10);
        assert_eq!(next(&set), 191);
        assert_eq!(volume.now(), (10, false));
        drop(first);
        assert_eq!(next(&set), 191);
        drop(second);
        assert_eq!(next(&set), 255);
        volume.set(1);
        assert_eq!(next(&set), 60);
        let _duck = volume.duck();
        assert_eq!(next(&set), 1, "never to silence");
    }

    #[test]
    fn a_duck_leaves_a_speaker_with_one_way_out_alone() {
        let ducked = Levels {
            level: 5,
            muted: false,
            cap: None,
            requested_cap: None,
            ducks: 1,
        };
        assert_eq!(master(profile("plum"), &ducked), 128);
        assert_eq!(master(profile(LITE), &ducked), 53);
    }

    #[test]
    fn only_the_newest_value_is_set_and_a_failure_is_tried_again() {
        let (tx, values) = mpsc::channel();
        for value in [10, 20, 30] {
            tx.send(value).unwrap();
        }
        let mut tx = Some(tx);
        let mut tried = Vec::new();
        follow(&values, |value| {
            tried.push(value);
            if tried.len() == 1 {
                return Err("no such control".into());
            }
            tx = None;
            Ok(())
        });
        assert_eq!(tried, [30, 30]);
    }

    /// In dB below a full-scale sound at the full volume.
    #[test]
    fn gains_of_both_models() {
        let whole = Level::User { percent: 100 };
        let half = Level::User { percent: 50 };
        let rising = Level::Rising { max: 7 };
        let table = [
            (whole, (10, false), 0, [0.0, 0.0]),
            (whole, (5, false), 0, [-25.4, -25.4]),
            (whole, (1, false), 0, [-45.9, -45.8]),
            (half, (10, false), 0, [-6.0, -6.0]),
            // B2: a level taken for a value of ALSA was -59 dB.
            (Level::Fixed(1), (10, true), 0, [-45.9, -45.8]),
            (Level::Fixed(5), (1, false), 0, [-25.4, -25.4]),
            (rising, (1, true), 0, [-40.7, -40.8]),
            (rising, (10, false), 60, [-28.0, -28.0]),
            (rising, (10, false), 120, [-15.3, -15.2]),
            (rising, (10, false), 900, [-15.3, -15.2]),
            (Level::Rising { max: 0 }, (5, false), 0, [-45.9, -45.8]),
        ];
        for (level, user, secs, want) in table {
            for (id, want) in [MIDI, LITE].into_iter().zip(want) {
                let gain = gain(profile(id), level, user, Duration::from_secs(secs));
                let db = 20.0 * gain.log10();
                assert!((db - want).abs() < 0.1, "{id} {level:?} {user:?}: {db}");
            }
        }
        for silent in [(0, false), (7, true)] {
            assert_eq!(gain(profile(MIDI), whole, silent, Duration::ZERO), 0.0);
        }
    }
}
