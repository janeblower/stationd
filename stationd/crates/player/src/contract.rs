#![allow(dead_code, unused_variables)]

use std::sync::{Arc, Mutex};

use anyhow::Result;
use stationd_core::{BtMedia, By, Now, PcmRx, PlayerEvent, Profile, Rewind, Stream};
use stationd_helpers::gate::Gate;
use stationd_helpers::lock;
use tokio::sync::{broadcast, watch};
use tokio::task::JoinHandle;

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

const MAX_LEVEL: u8 = 10;

#[derive(Clone, Copy)]
struct Levels {
    level: u8,
    muted: bool,
    cap: Option<u8>,
}

/// The only writer of ALSA's `Master`.
pub struct Volume {
    levels: Mutex<Levels>,
    told: watch::Sender<(u8, bool)>,
}

impl Volume {
    /// Sets `Master` from the level kept on disk.
    pub fn start(p: &'static Profile) -> Arc<Self> {
        let levels = Levels {
            level: 5,
            muted: false,
            cap: None,
        };
        Arc::new(Self {
            levels: Mutex::new(levels),
            told: watch::channel((levels.level, levels.muted)).0,
        })
    }

    /// Unmutes; above the cap it moves the cap. Gives the level set.
    pub fn set(&self, level: u8) -> u8 {
        self.change(|l| {
            l.level = level.min(MAX_LEVEL);
            l.muted = false;
            l.cap = l.cap.map(|cap| cap.max(l.level));
        })
    }

    pub fn step(&self, d: i8) -> u8 {
        let (level, _) = self.now();
        self.set(level.saturating_add_signed(d))
    }

    pub fn mute(&self, on: bool) {
        self.change(|l| l.muted = on);
    }

    /// Lowers a higher level, never raises one.
    pub fn cap(&self, c: Option<u8>) {
        self.change(|l| {
            l.cap = c;
            l.level = l.level.min(c.unwrap_or(MAX_LEVEL));
        });
    }

    /// The level 0–10 and whether muted.
    pub fn now(&self) -> (u8, bool) {
        *self.told.borrow()
    }

    pub fn watch(&self) -> watch::Receiver<(u8, bool)> {
        self.told.subscribe()
    }

    /// Lowers what plays, Bluetooth too, until every guard is dropped.
    pub fn duck(self: &Arc<Self>) -> Duck {
        Duck(self.clone())
    }

    fn change(&self, change: impl FnOnce(&mut Levels)) -> u8 {
        let mut levels = lock(&self.levels);
        change(&mut levels);
        let now = (levels.level, levels.muted);
        self.told
            .send_if_modified(|told| std::mem::replace(told, now) != now);
        levels.level
    }
}

#[must_use = "dropped, the sound comes back"]
pub struct Duck(Arc<Volume>);

/// Speech and cues, past the softvol so that ducking leaves them alone.
#[derive(Clone)]
pub struct Output {
    played: Option<Arc<Mutex<Vec<Played>>>>,
}

impl Output {
    pub fn new(p: &'static Profile, v: Arc<Volume>) -> Self {
        Self { played: None }
    }

    /// Plays from the first samples on until `pcm` closes. Must be called
    /// inside a tokio runtime, as [`Output::cue`].
    pub fn play(&self, mut pcm: PcmRx, l: Level) -> Playing {
        let Some(played) = self.played.clone() else {
            todo!()
        };
        let at = record(&played, Sound::Pcm(Vec::new()), l);
        Playing(tokio::spawn(async move {
            while let Some(piece) = pcm.recv().await {
                if let Sound::Pcm(samples) = &mut lock(&played)[at].sound {
                    samples.extend(piece.samples);
                }
            }
            lock(&played)[at].whole = true;
        }))
    }

    /// Without the sound's file it is over at once.
    pub fn cue(&self, c: Cue, l: Level) -> Playing {
        let Some(played) = self.played.clone() else {
            todo!()
        };
        let at = record(&played, Sound::Cue(c), l);
        Playing(tokio::spawn(async move {
            if matches!(c, Cue::Ring | Cue::Alarm) {
                std::future::pending::<()>().await;
            }
            lock(&played)[at].whole = true;
        }))
    }

    /// Whether the speaker has the sound's file.
    pub fn has(&self, c: Cue) -> bool {
        self.played.is_some()
    }
}

fn record(played: &Mutex<Vec<Played>>, sound: Sound, level: Level) -> usize {
    let mut played = lock(played);
    played.push(Played {
        sound,
        level,
        whole: false,
    });
    played.len() - 1
}

/// A sound being played; dropped, it stops.
#[must_use = "dropped, the sound stops"]
pub struct Playing(JoinHandle<()>);

impl Playing {
    /// Until the last sample is heard.
    pub async fn wait(mut self) {
        let _ = (&mut self.0).await;
    }
}

impl Drop for Playing {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Music, radio, noise: one stream at a time, through the softvol.
pub struct Player {
    events: broadcast::Sender<PlayerEvent>,
}

impl Player {
    pub fn new(p: &'static Profile, gate: Gate) -> Arc<Self> {
        Arc::new(Self {
            events: broadcast::channel(64).0,
        })
    }

    /// Only a bad address fails here; a stream that does not open is a
    /// `Failed` event.
    pub fn play(&self, s: Stream, by: By) -> Result<(), String> {
        todo!()
    }

    pub fn pause(&self) {}

    /// Fails when nothing is paused.
    pub fn resume(&self) -> Result<(), String> {
        todo!()
    }

    pub fn stop(&self) {}

    /// Fails when the stream has no positions.
    pub fn rewind(&self, r: Rewind) -> Result<(), String> {
        todo!()
    }

    /// Of this stream and the next ones, as the equalizer.
    pub fn speed(&self, speed: f64) {}

    /// dB of the bands.
    pub fn equalizer(&self, bands: [f64; 5]) {}

    pub fn now(&self) -> Option<Now> {
        None
    }

    /// Everything but `NextAsked` and `PreviousAsked`.
    pub fn events(&self) -> broadcast::Receiver<PlayerEvent> {
        self.events.subscribe()
    }
}

/// The speaker as a Bluetooth loudspeaker. The calls block until BlueZ
/// answers: not for async code.
#[derive(Clone)]
pub struct Bluetooth(());

impl Bluetooth {
    /// `name` is what phones see.
    pub fn new(name: &str) -> Self {
        Self(())
    }

    /// Powers the adapter and lets phones pair for three minutes, or hides it.
    pub fn enable(&self, on: bool) -> Result<()> {
        todo!()
    }

    /// Whether a phone is connected.
    pub fn connected(&self) -> Result<bool> {
        todo!()
    }

    /// False when no phone is there to be told.
    pub fn media(&self, m: BtMedia) -> Result<bool> {
        todo!()
    }
}

/// What [`recorder`] was given.
#[cfg(any(test, feature = "testing"))]
pub fn recorder() -> (Output, Arc<Mutex<Vec<Played>>>) {
    let played = Arc::default();
    let output = Output {
        played: Some(Arc::clone(&played)),
    };
    (output, played)
}

#[derive(Debug, Clone, PartialEq)]
pub struct Played {
    pub sound: Sound,
    pub level: Level,
    /// Not stopped before its end.
    pub whole: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Sound {
    Cue(Cue),
    /// The samples as given, without their rates.
    Pcm(Vec<i16>),
}

#[cfg(test)]
mod tests {
    use super::*;
    use stationd_core::Pcm;
    use tokio::sync::mpsc;

    #[tokio::test]
    async fn the_recorder_tells_a_whole_sound_from_a_cut_one() {
        let (output, played) = recorder();
        let user = Level::User { percent: 100 };
        output.cue(Cue::Listening, user).wait().await;
        let (tx, rx) = mpsc::unbounded_channel();
        let piece = |samples| Pcm {
            rate: 24_000,
            samples,
        };
        tx.send(piece(vec![1, 2])).unwrap();
        tx.send(piece(vec![3])).unwrap();
        drop(tx);
        output.play(rx, user).wait().await;
        drop(output.cue(Cue::Ring, Level::Rising { max: 5 }));
        let played = lock(&played);
        assert_eq!(played[1].sound, Sound::Pcm(vec![1, 2, 3]));
        assert_eq!(
            played.iter().map(|p| p.whole).collect::<Vec<_>>(),
            [true, true, false]
        );
    }

    #[test]
    fn a_cap_lowers_and_a_higher_level_moves_it() {
        let volume = Volume::start(stationd_core::testing::profile("cucumber"));
        volume.set(8);
        volume.cap(Some(3));
        assert_eq!(volume.now(), (3, false));
        assert_eq!(volume.step(1), 4);
        volume.cap(None);
        assert_eq!(volume.now(), (4, false));
    }
}
