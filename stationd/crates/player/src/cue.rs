//! The sounds of the stock firmware.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, ensure};
use stationd_helpers::audio::{OPUS_RATE, OggReader, resample, wav};
use stationd_helpers::journal::log;
use stationd_helpers::lock;

use crate::decode::Decoder;

const DIR: &str = "/system/vendor/quasar/sounds";
/// Models differ in the format; what a file holds is told by its bytes, for
/// `timer.wav` is an MP3.
const EXTENSIONS: [&str; 3] = ["mp3", "wav", "opus"];
/// Of the sounds as [`Sounds::get`] gives them, mono.
pub(crate) const RATE: u32 = OPUS_RATE;

/// A sound of the stock firmware.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Cue {
    Listening,
    Cancel,
    /// This one and `Alarm` repeat until dropped.
    Ring,
    Alarm,
    Volume,
    NoInternet,
    Unavailable,
    Notification,
    BtOnJingle,
    BtOn,
    BtOffJingle,
    BtOff,
    PlayFailed,
}

impl Cue {
    pub(crate) fn repeats(self) -> bool {
        matches!(self, Self::Ring | Self::Alarm)
    }

    /// Without the extension, the best one first.
    fn names(self) -> &'static [&'static str] {
        match self {
            Self::Listening => &["common/spotter_start"],
            Self::Cancel => &["common/spotter_cancel"],
            Self::Ring | Self::Alarm => &["common/timer"],
            Self::Volume => &["common/volume_sound"],
            Self::NoInternet => &["ru-RU/no_internet"],
            Self::Unavailable => &["ru-RU/backend_unavailable"],
            Self::Notification => &["common/notification_sound"],
            Self::BtOnJingle => &["common/bluetooth_turning_on_jingle"],
            Self::BtOn => &["ru-RU/bluetooth_turning_on"],
            Self::BtOffJingle => &["common/bluetooth_turning_off_jingle"],
            Self::BtOff => &["ru-RU/bluetooth_turning_off"],
            Self::PlayFailed => &["ru-RU/playback_error", "ru-RU/radio_error"],
        }
    }
}

pub(crate) struct Sounds {
    dir: PathBuf,
    read: Mutex<HashMap<Cue, Option<Arc<[i16]>>>>,
}

impl Sounds {
    pub fn stock() -> Self {
        Self::of(Path::new(DIR))
    }

    pub fn of(dir: &Path) -> Self {
        Self {
            dir: dir.into(),
            read: Mutex::default(),
        }
    }

    pub fn path(&self, cue: Cue) -> Option<PathBuf> {
        cue.names()
            .iter()
            .flat_map(|name| EXTENSIONS.map(|ext| self.dir.join(format!("{name}.{ext}"))))
            .find(|path| path.is_file())
    }

    /// Reads and decodes the file the first time.
    pub fn get(&self, cue: Cue) -> Option<Arc<[i16]>> {
        let mut read = lock(&self.read);
        if let Some(sound) = read.get(&cue) {
            return sound.clone();
        }
        let sound = self.load(cue);
        if let Err(err) = &sound {
            log(format_args!("cue {cue:?}: {err:#}"));
        }
        let sound = sound.ok();
        read.insert(cue, sound.clone());
        sound
    }

    fn load(&self, cue: Cue) -> Result<Arc<[i16]>> {
        let path = self.path(cue).context("no such file")?;
        let sound = decode(std::fs::read(path)?)?;
        ensure!(!sound.is_empty(), "no sound in the file");
        Ok(sound.into())
    }
}

fn decode(file: Vec<u8>) -> Result<Vec<i16>> {
    if file.starts_with(b"OggS") {
        return Ok(OggReader::new().push(&file)?);
    }
    if file.starts_with(b"RIFF") {
        let (rate, pcm) = wav::read(&file)?;
        return Ok(resample(&pcm, rate, RATE));
    }
    let mut decoder = Decoder::new(std::io::Cursor::new(file))?;
    let (mut mono, mut rate) = (Vec::new(), RATE);
    while let Some(piece) = decoder.next(0)? {
        rate = piece.rate;
        mono.extend(piece.pcm.chunks_exact(piece.channels).map(mean));
    }
    Ok(resample(&mono, rate, RATE))
}

fn mean(frame: &[i16]) -> i16 {
    let sum: i32 = frame.iter().map(|&s| i32::from(s)).sum();
    (sum / frame.len() as i32) as i16
}

#[cfg(test)]
mod tests {
    use stationd_helpers::audio::encode_ogg_opus;
    use stationd_helpers::testing::temp_dir;

    use super::*;
    use crate::decode::tests::mp3;

    #[test]
    fn a_sound_is_found_in_any_format_and_kept() {
        let dir = temp_dir("cues");
        std::fs::create_dir_all(dir.join("common")).unwrap();
        std::fs::create_dir_all(dir.join("ru-RU")).unwrap();
        let tone = [4_000; 9_600];
        let put = |name: &str, bytes: Vec<u8>| std::fs::write(dir.join(name), bytes).unwrap();
        put("common/timer.wav", mp3(1));
        put("common/volume_sound.wav", wav::write(&tone, 24_000));
        put(
            "ru-RU/radio_error.opus",
            encode_ogg_opus(&tone, RATE, 1).unwrap(),
        );
        put("common/spotter_cancel.mp3", b"not an mp3".to_vec());

        let sounds = Sounds::of(&dir);
        let seconds = |cue| sounds.get(cue).map(|s| s.len() as f32 / RATE as f32);
        for (cue, want) in [(Cue::Ring, 1.0), (Cue::Volume, 0.4), (Cue::PlayFailed, 0.2)] {
            let got = seconds(cue).unwrap();
            assert!((got - want).abs() < 0.05, "{cue:?}: {got} s");
        }
        assert_eq!(seconds(Cue::Cancel), None);
        assert_eq!(seconds(Cue::NoInternet), None);
        assert!(sounds.path(Cue::Cancel).is_some() && sounds.path(Cue::BtOn).is_none());

        std::fs::remove_file(dir.join("common/timer.wav")).unwrap();
        assert!(sounds.get(Cue::Ring).is_some(), "read once");
    }
}
