//! The speaker's volume without maind: kept where maind keeps it, in
//! `last_vendor_volume` (maind's scale 0–20) and `is_speaker_muted`, and
//! set on the softvol Master as maind's `AlsaVolumeSink` does.

use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};

use anyhow::Context;
use prost_types::value::Kind;

use crate::device::{QUASAR_DATA, volume_now};
use crate::duck::{Amixer, Mixer};
use crate::proto::Directive;

const MAX_LEVEL: u8 = 10;
/// maind's `platformToAlsaMap` on Station Midi (`cucumber`): 0 → 0, 1 → 49, 20 → 255.
#[cfg(test)]
const ALSA_AT_1: u32 = 49;
const ALSA_MAX: u32 = 255;
const PLATFORM_MAX: u32 = 20;

/// Told the new level after each change that leaves the speaker heard.
pub type Cue = Box<dyn Fn(u8) + Send + Sync>;

pub struct Volume {
    data: PathBuf,
    mixer: Box<dyn Mixer>,
    /// A button and a directive must not both read the old level.
    lock: Mutex<()>,
    cue: Option<Cue>,
}

impl Volume {
    pub fn new(mixer: Box<dyn Mixer>, data: impl Into<PathBuf>) -> Self {
        Self {
            data: data.into(),
            mixer,
            lock: Mutex::default(),
            cue: None,
        }
    }

    /// maind shows and sounds a change by button and by voice alike.
    pub fn with_cue(self, cue: Cue) -> Self {
        Self {
            cue: Some(cue),
            ..self
        }
    }

    pub fn speaker() -> Self {
        Self::new(Box::new(Amixer), QUASAR_DATA)
    }

    /// Sets Master to the volume kept on disk, as maind does at start.
    pub fn restore(&self) -> anyhow::Result<(u8, bool)> {
        let _held = self.lock();
        let (level, muted) = volume_now(&self.data)?;
        self.apply(level, muted)?;
        Ok((level, muted))
    }

    /// Sets the level 0–10 and unmutes.
    pub fn set(&self, level: u8) -> anyhow::Result<()> {
        let _held = self.lock();
        self.keep(level.min(MAX_LEVEL), false)
    }

    /// Moves the level by `delta` within 0–10 and unmutes; returns the new level.
    pub fn step(&self, delta: i8) -> anyhow::Result<u8> {
        let _held = self.lock();
        let (level, _) = volume_now(&self.data).unwrap_or((0, false));
        let level = level.saturating_add_signed(delta).min(MAX_LEVEL);
        self.keep(level, false)?;
        Ok(level)
    }

    pub fn mute(&self, muted: bool) -> anyhow::Result<()> {
        let _held = self.lock();
        let (level, _) = volume_now(&self.data)?;
        self.keep(level, muted)
    }

    /// Carries out a volume directive; `None` for any other.
    pub fn carry_out(&self, d: &Directive) -> Option<anyhow::Result<()>> {
        match d.name.as_str() {
            "sound_set_level" => Some(new_level(d).and_then(|level| self.set(level))),
            "sound_mute" => Some(self.mute(true)),
            "sound_unmute" => Some(self.mute(false)),
            _ => None,
        }
    }

    fn keep(&self, level: u8, muted: bool) -> anyhow::Result<()> {
        let write = |file: &str, value: u32| {
            let path = self.data.join(file);
            std::fs::write(&path, value.to_string())
                .with_context(|| format!("write {}", path.display()))
        };
        write("last_vendor_volume", u32::from(level) * 2)?;
        write("is_speaker_muted", u32::from(muted))?;
        self.apply(level, muted)?;
        if let Some(cue) = self.cue.as_ref().filter(|_| !muted) {
            cue(level);
        }
        Ok(())
    }

    fn apply(&self, level: u8, muted: bool) -> anyhow::Result<()> {
        let value = if muted { 0 } else { alsa(u32::from(level) * 2) };
        self.mixer.set(value).context("Master")
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, ()> {
        self.lock.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Master's value for maind's volume 0–20 using the active hardware profile.
fn alsa(platform: u32) -> u8 {
    alsa_with_min(platform, crate::platform::profile::active().alsa_at_1)
}

fn alsa_with_min(platform: u32, alsa_at_1: u32) -> u8 {
    let platform = platform.min(PLATFORM_MAX);
    if platform == 0 {
        return 0;
    }
    if alsa_at_1 == 0 {
        let value = (platform * ALSA_MAX + PLATFORM_MAX / 2) / PLATFORM_MAX;
        return u8::try_from(value).unwrap_or(u8::MAX);
    }
    let span = ALSA_MAX - alsa_at_1;
    let value = alsa_at_1 + ((platform - 1) * span + (PLATFORM_MAX - 1) / 2) / (PLATFORM_MAX - 1);
    u8::try_from(value).unwrap_or(u8::MAX)
}

fn new_level(d: &Directive) -> anyhow::Result<u8> {
    match d
        .payload
        .as_ref()
        .and_then(|p| p.fields.get("new_level")?.kind.as_ref())
    {
        Some(Kind::NumberValue(n)) if *n >= 0.0 => Ok(n.round().min(f64::from(MAX_LEVEL)) as u8),
        other => anyhow::bail!("sound_set_level: no new_level in {other:?}"),
    }
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU8, Ordering};

    use super::*;
    use crate::device::{audio_stop_directive, sound_mute_directive, sound_set_level_directive};

    struct Fake(Arc<AtomicU8>);

    impl Mixer for Fake {
        fn get(&self) -> io::Result<u8> {
            Ok(self.0.load(Ordering::SeqCst))
        }

        fn set(&self, value: u8) -> io::Result<()> {
            self.0.store(value, Ordering::SeqCst);
            Ok(())
        }
    }

    fn volume(level: &str, muted: &str) -> (Volume, Arc<AtomicU8>, PathBuf) {
        let dir = std::env::temp_dir().join(format!("stationd-volume-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("last_vendor_volume"), level).unwrap();
        std::fs::write(dir.join("is_speaker_muted"), muted).unwrap();
        let master = Arc::new(AtomicU8::new(200));
        (
            Volume::new(Box::new(Fake(master.clone())), &dir),
            master,
            dir,
        )
    }

    fn read(dir: &std::path::Path, file: &str) -> String {
        std::fs::read_to_string(dir.join(file)).unwrap()
    }

    #[test]
    fn maps_the_scale_as_maind_does() {
        assert_eq!(
            [
                alsa_with_min(0, ALSA_AT_1),
                alsa_with_min(1, ALSA_AT_1),
                alsa_with_min(6, ALSA_AT_1),
                alsa_with_min(20, ALSA_AT_1),
                alsa_with_min(40, ALSA_AT_1),
            ],
            [0, 49, 103, 255, 255]
        );
        // Station Lite (`yandexmicro`): linear 0..20 -> 0..255 (`7 -> 89` measured live).
        assert_eq!(
            [
                alsa_with_min(0, 0),
                alsa_with_min(7, 0),
                alsa_with_min(10, 0),
                alsa_with_min(20, 0),
            ],
            [0, 89, 128, 255]
        );
    }

    #[test]
    fn restores_the_kept_volume_and_mute() {
        let (v, master, _) = volume("6\n", "0\n");
        assert_eq!(v.restore().unwrap(), (3, false));
        assert_eq!(master.load(Ordering::SeqCst), 103);
        let (v, master, _) = volume("6", "1");
        assert_eq!(v.restore().unwrap(), (3, true));
        assert_eq!(master.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn directives_set_master_and_are_kept() {
        let (v, master, dir) = volume("6", "0");
        v.carry_out(&sound_set_level_directive(10))
            .unwrap()
            .unwrap();
        assert_eq!(master.load(Ordering::SeqCst), 255);
        assert_eq!(read(&dir, "last_vendor_volume"), "20");
        v.carry_out(&sound_mute_directive(true)).unwrap().unwrap();
        assert_eq!(master.load(Ordering::SeqCst), 0);
        assert_eq!(read(&dir, "is_speaker_muted"), "1");
        v.carry_out(&sound_mute_directive(false)).unwrap().unwrap();
        assert_eq!(master.load(Ordering::SeqCst), 255);
        assert!(v.carry_out(&audio_stop_directive()).is_none());
    }

    #[test]
    fn changes_that_leave_the_speaker_heard_are_cued() {
        let (v, _, _) = volume("6", "0");
        let cued = Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = cued.clone();
        let v = v.with_cue(Box::new(move |level| seen.lock().unwrap().push(level)));
        v.restore().unwrap();
        v.step(1).unwrap();
        v.carry_out(&sound_set_level_directive(7)).unwrap().unwrap();
        v.carry_out(&sound_mute_directive(true)).unwrap().unwrap();
        v.carry_out(&sound_mute_directive(false)).unwrap().unwrap();
        assert_eq!(*cued.lock().unwrap(), [4, 7, 7]);
    }

    #[test]
    fn a_step_stays_on_the_scale_and_unmutes() {
        let (v, master, dir) = volume("19", "1");
        assert_eq!(v.step(1).unwrap(), 10);
        assert_eq!(v.step(1).unwrap(), 10);
        assert_eq!(read(&dir, "is_speaker_muted"), "0");
        assert_eq!(master.load(Ordering::SeqCst), 255);
        let (v, _, _) = volume("1", "0");
        assert_eq!(v.step(-1).unwrap(), 0);
        assert_eq!(v.step(-1).unwrap(), 0);
    }
}
