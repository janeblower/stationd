//! Speech and cues.

use std::sync::Arc;
#[cfg(any(test, feature = "testing"))]
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::Result;
use stationd_core::{Pcm, PcmRx, Profile};
use stationd_helpers::audio::Resampler;
use stationd_helpers::journal::log;
#[cfg(any(test, feature = "testing"))]
use stationd_helpers::lock;
use tokio::sync::oneshot;
use tokio::task::{JoinHandle, spawn_blocking};
use tokio::time::timeout;

use crate::aplay::{Device, Feed};
use crate::cue::{self, Cue, Sounds};
use crate::volume::{Level, Volume};

/// A volume change or barge-in stop is heard within one of these parts of a
/// second (40 ms, ~2 dmix periods).
const GAINS_A_SECOND: u32 = 25;
/// How long a cleanly-closed `aplay` (EOF on stdin) may take to drain and
/// detach from ALSA `dmix` before falling back to SIGTERM.
const EOF_DRAIN_WAIT: Duration = Duration::from_millis(1_500);
/// Nothing keeps the dmix running, and what starts it comes out faint: the
/// 80 ms of the volume sound were barely heard.
const LEAD_IN: [i16; cue::RATE as usize * 15 / 100] = [0; cue::RATE as usize * 15 / 100];

/// Speech and cues, past the softvol so that ducking leaves them alone.
#[derive(Clone)]
pub struct Output(To);

#[derive(Clone)]
enum To {
    Speaker(Arc<Speaker>),
    #[cfg(any(test, feature = "testing"))]
    Recorder(Arc<Mutex<Vec<Played>>>),
}

struct Speaker {
    device: Device,
    /// The device is behind the softvol, for want of one past it.
    softvol: bool,
    volume: Arc<Volume>,
    sounds: Sounds,
}

impl Output {
    pub fn new(p: &'static Profile, v: Arc<Volume>) -> Self {
        let device = match &p.speaker.direct {
            Some(direct) => Device::new(&direct.pcm, direct.rate, direct.channels),
            None => Device::new(&p.speaker.play, cue::RATE, 1),
        };
        Self(To::Speaker(Arc::new(Speaker {
            device,
            softvol: p.speaker.direct.is_none(),
            volume: v,
            sounds: Sounds::stock(),
        })))
    }

    /// Plays from the first samples on until `pcm` closes. Must be called
    /// inside a tokio runtime, as [`Output::cue`].
    pub fn play(&self, pcm: PcmRx, l: Level) -> Playing {
        match &self.0 {
            To::Speaker(speaker) => speaker.play_speech(pcm, l),
            #[cfg(any(test, feature = "testing"))]
            To::Recorder(played) => record_speech(played.clone(), pcm, l),
        }
    }

    /// Without the sound's file it is over at once. A ring at the user's level
    /// is heard on a speaker turned down, too.
    pub fn cue(&self, c: Cue, l: Level) -> Playing {
        match &self.0 {
            To::Speaker(speaker) => speaker.play_cue(c, l),
            #[cfg(any(test, feature = "testing"))]
            To::Recorder(played) => record_cue(played.clone(), c, l),
        }
    }

    /// Whether the speaker has the sound's file.
    pub fn has(&self, c: Cue) -> bool {
        match &self.0 {
            To::Speaker(speaker) => speaker.sounds.path(c).is_some(),
            #[cfg(any(test, feature = "testing"))]
            To::Recorder(_) => true,
        }
    }
}

/// A sound being played; dropped, it stops.
#[must_use = "dropped, the sound stops"]
pub struct Playing {
    task: JoinHandle<()>,
    /// For real `aplay` playback: stops writing cooperatively so `aplay` sees
    /// stdin EOF and detaches from ALSA `dmix` cleanly instead of dying mid-mix
    /// on SIGTERM. `None` for the in-memory test recorder (which aborts immediately).
    stop: Option<(Arc<AtomicBool>, Option<oneshot::Sender<()>>)>,
}

impl Playing {
    #[cfg(any(test, feature = "testing"))]
    fn aborting(task: JoinHandle<()>) -> Self {
        Self { task, stop: None }
    }

    /// Until the last sample is heard.
    pub async fn wait(mut self) {
        let _ = (&mut self.task).await;
    }

    /// Waits for playback to finish without consuming `self`, so a `select!`
    /// loop can still drop `self` immediately on barge-in.
    pub async fn finished(&mut self) {
        let _ = (&mut self.task).await;
    }
}

impl Drop for Playing {
    fn drop(&mut self) {
        if let Some((stop, cancel)) = self.stop.take() {
            stop.store(true, Ordering::Release);
            drop(cancel);
        } else {
            self.task.abort();
        }
    }
}

impl Speaker {
    fn play_speech(self: &Arc<Self>, mut pcm: PcmRx, level: Level) -> Playing {
        let (feed, fed) = self.device.sound();
        let stop = Arc::new(AtomicBool::new(false));
        let (cancel_tx, mut cancel_rx) = oneshot::channel::<()>();
        // Small bounded queue so cancellation cuts off within one chunk.
        let (chunk_tx, chunk_rx) = tokio::sync::mpsc::channel::<Pcm>(4);
        let voice = Voice {
            speaker: self.clone(),
            level,
            rings: false,
            since: Instant::now(),
            feed,
            resampler: None,
            stop: stop.clone(),
        };
        let stop_bg = stop.clone();
        let task = tokio::spawn(async move {
            let writer = spawn_blocking(move || voice.speech_sync(chunk_rx));
            loop {
                tokio::select! {
                    biased;
                    _ = &mut cancel_rx => break,
                    piece = pcm.recv() => match piece {
                        Some(piece) => {
                            if stop_bg.load(Ordering::Acquire) {
                                break;
                            }
                            let sent = tokio::select! {
                                biased;
                                _ = &mut cancel_rx => false,
                                res = chunk_tx.send(piece) => res.is_ok(),
                            };
                            if !sent {
                                break;
                            }
                        }
                        None => break,
                    }
                }
            }
            drop(chunk_tx);
            let said = writer.await;
            let heard = if stop_bg.load(Ordering::Acquire) {
                timeout(EOF_DRAIN_WAIT, fed.finish())
                    .await
                    .unwrap_or(Some(Ok(())))
                    .unwrap_or(Ok(()))
            } else {
                fed.finish().await.unwrap_or(Ok(()))
            };
            if let Err(err) = heard.and(said.unwrap_or_else(|err| Err(err.into())))
                && !stop_bg.load(Ordering::Acquire)
            {
                log(format_args!("speech: {err:#}"));
            }
        });
        Playing {
            task,
            stop: Some((stop, Some(cancel_tx))),
        }
    }

    fn play_cue(self: &Arc<Self>, cue: Cue, level: Level) -> Playing {
        let (feed, fed) = self.device.sound();
        let stop = Arc::new(AtomicBool::new(false));
        let voice = Voice {
            speaker: self.clone(),
            level,
            rings: cue.repeats(),
            since: Instant::now(),
            feed,
            resampler: None,
            stop: stop.clone(),
        };
        let stop_bg = stop.clone();
        let task = tokio::spawn(async move {
            let said = spawn_blocking(move || voice.cue(cue)).await;
            let heard = if stop_bg.load(Ordering::Acquire) {
                timeout(EOF_DRAIN_WAIT, fed.finish())
                    .await
                    .unwrap_or(Some(Ok(())))
                    .unwrap_or(Ok(()))
            } else {
                fed.finish().await.unwrap_or(Ok(()))
            };
            if let Err(err) = heard.and(said.unwrap_or_else(|err| Err(err.into())))
                && !stop_bg.load(Ordering::Acquire)
            {
                log(format_args!("cue: {err:#}"));
            }
        });
        Playing {
            task,
            stop: Some((stop, None)),
        }
    }
}

/// One sound on its way to `aplay`.
struct Voice {
    speaker: Arc<Speaker>,
    level: Level,
    /// Never quieter than level 1: a timer must be heard.
    rings: bool,
    since: Instant,
    feed: Feed,
    resampler: Option<(u32, Resampler)>,
    stop: Arc<AtomicBool>,
}

impl Voice {
    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }

    fn speech_sync(mut self, mut pcm: tokio::sync::mpsc::Receiver<Pcm>) -> Result<()> {
        while let Some(Pcm { rate, samples }) = pcm.blocking_recv() {
            if self.stopped() {
                return Ok(());
            }
            self.say(rate, &samples)?;
            if self.stopped() {
                return Ok(());
            }
        }
        if self.stopped() {
            return Ok(());
        }
        self.flush()
    }

    fn cue(mut self, cue: Cue) -> Result<()> {
        let Some(sound) = self.speaker.sounds.get(cue) else {
            return Ok(());
        };
        self.say(cue::RATE, &LEAD_IN)?;
        loop {
            if self.stopped() {
                return Ok(());
            }
            self.say(cue::RATE, &sound)?;
            if !cue.repeats() || self.stopped() {
                return if self.stopped() { Ok(()) } else { self.flush() };
            }
        }
    }

    fn say(&mut self, rate: u32, pcm: &[i16]) -> Result<()> {
        if self.resampler.as_ref().is_none_or(|(r, _)| *r != rate) {
            self.flush()?;
            self.resampler = Some((rate, Resampler::new(rate, self.feed.device.rate)));
        }
        for part in pcm.chunks((rate / GAINS_A_SECOND).max(1) as usize) {
            if self.stopped() {
                return Ok(());
            }
            let Some((_, resampler)) = &mut self.resampler else {
                break;
            };
            let part = resampler.push(part);
            self.write(&part)?;
        }
        Ok(())
    }

    /// Plays what the resampler holds back.
    fn flush(&mut self) -> Result<()> {
        match self.resampler.take() {
            Some((_, resampler)) => self.write(&resampler.finish()),
            None => Ok(()),
        }
    }

    fn write(&mut self, pcm: &[i16]) -> Result<()> {
        let gain = self.gain();
        let channels = self.feed.device.channels;
        let frames: Vec<i16> = pcm
            .iter()
            .flat_map(|&s| std::iter::repeat_n((f32::from(s) * gain) as i16, channels))
            .collect();
        self.feed.write(&frames)
    }

    fn gain(&self) -> f32 {
        let volume = &self.speaker.volume;
        let mut gain = volume.gain(self.level, self.since.elapsed());
        if self.rings {
            gain = gain.max(volume.gain(Level::Fixed(1), self.since.elapsed()));
        }
        if self.speaker.softvol {
            gain = (gain / volume.softvol()).min(1.0);
        }
        gain
    }
}

/// An output that keeps what it is given.
#[cfg(any(test, feature = "testing"))]
pub fn recorder() -> (Output, Arc<Mutex<Vec<Played>>>) {
    let played = Arc::default();
    (Output(To::Recorder(Arc::clone(&played))), played)
}

/// What [`recorder`] was given.
#[cfg(any(test, feature = "testing"))]
#[derive(Debug, Clone, PartialEq)]
pub struct Played {
    pub sound: Sound,
    pub level: Level,
    /// Not stopped before its end.
    pub whole: bool,
}

#[cfg(any(test, feature = "testing"))]
#[derive(Debug, Clone, PartialEq)]
pub enum Sound {
    Cue(Cue),
    /// The samples as given, without their rates.
    Pcm(Vec<i16>),
}

#[cfg(any(test, feature = "testing"))]
fn record(played: &Mutex<Vec<Played>>, sound: Sound, level: Level) -> usize {
    let mut played = lock(played);
    played.push(Played {
        sound,
        level,
        whole: false,
    });
    played.len() - 1
}

#[cfg(any(test, feature = "testing"))]
fn record_speech(played: Arc<Mutex<Vec<Played>>>, mut pcm: PcmRx, level: Level) -> Playing {
    let at = record(&played, Sound::Pcm(Vec::new()), level);
    Playing::aborting(tokio::spawn(async move {
        while let Some(piece) = pcm.recv().await {
            if let Sound::Pcm(samples) = &mut lock(&played)[at].sound {
                samples.extend(piece.samples);
            }
        }
        lock(&played)[at].whole = true;
    }))
}

#[cfg(any(test, feature = "testing"))]
fn record_cue(played: Arc<Mutex<Vec<Played>>>, cue: Cue, level: Level) -> Playing {
    let at = record(&played, Sound::Cue(cue), level);
    Playing::aborting(tokio::spawn(async move {
        if cue.repeats() {
            std::future::pending::<()>().await;
        }
        lock(&played)[at].whole = true;
    }))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use stationd_core::testing::profile;
    use stationd_helpers::audio::wav;
    use stationd_helpers::testing::temp_dir;
    use tokio::sync::mpsc;

    use super::*;

    const WHOLE: Level = Level::User { percent: 100 };
    const RATE: u32 = 48_000;

    fn piece(rate: u32, samples: Vec<i16>) -> Pcm {
        Pcm { rate, samples }
    }

    #[tokio::test]
    async fn the_recorder_tells_a_whole_sound_from_a_cut_one() {
        let (output, played) = recorder();
        output.cue(Cue::Listening, WHOLE).wait().await;
        let (tx, rx) = mpsc::unbounded_channel();
        tx.send(piece(24_000, vec![1, 2])).unwrap();
        tx.send(piece(24_000, vec![3])).unwrap();
        drop(tx);
        output.play(rx, WHOLE).wait().await;
        drop(output.cue(Cue::Ring, Level::Rising { max: 5 }));
        let played = lock(&played);
        assert_eq!(played[1].sound, Sound::Pcm(vec![1, 2, 3]));
        assert_eq!(
            played.iter().map(|p| p.whole).collect::<Vec<_>>(),
            [true, true, false]
        );
    }

    /// An output of two channels that hears itself.
    fn heard(sounds: Sounds, softvol: bool) -> (Output, Arc<Volume>, Arc<Mutex<Vec<i16>>>) {
        let volume = Volume::start(profile("yandexmicro"));
        volume.set(10);
        let samples = Arc::default();
        let device = Device {
            heard: Some(Arc::clone(&samples)),
            ..Device::new("", RATE, 2)
        };
        let speaker = Speaker {
            device,
            softvol,
            volume: volume.clone(),
            sounds,
        };
        (Output(To::Speaker(Arc::new(speaker))), volume, samples)
    }

    fn near(samples: &[i16], at: usize, want: i32) {
        let got = i32::from(samples[at]);
        assert!((got - want).abs() < 40, "{got} at {at}, not {want}");
    }

    #[tokio::test]
    async fn speech_follows_the_volume_and_is_whole_at_any_rate() {
        let (output, volume, samples) = heard(Sounds::stock(), false);
        let (tx, rx) = mpsc::unbounded_channel();
        let playing = output.play(rx, Level::User { percent: 50 });
        tx.send(piece(RATE, vec![8_000; RATE as usize])).unwrap();
        while lock(&samples).len() < 2 * RATE as usize {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        volume.mute(true);
        tx.send(piece(24_000, vec![8_000; 24_000])).unwrap();
        drop(tx);
        playing.wait().await;
        let samples = lock(&samples);
        assert_eq!(samples.len(), 2 * 2 * RATE as usize);
        near(&samples, RATE as usize, 4_000);
        near(&samples, RATE as usize + 1, 4_000);
        near(&samples, 3 * RATE as usize, 0);
    }

    #[tokio::test]
    async fn a_ring_repeats_and_is_heard_on_a_muted_speaker() {
        let dir = temp_dir("output");
        std::fs::create_dir_all(dir.join("common")).unwrap();
        let beep = wav::write(&[20_000; 480], RATE);
        std::fs::write(dir.join("common/timer.wav"), &beep).unwrap();
        std::fs::write(dir.join("common/volume_sound.wav"), &beep).unwrap();
        let (output, volume, samples) = heard(Sounds::of(&dir), false);
        output.cue(Cue::Volume, WHOLE).wait().await;
        let once = std::mem::take(&mut *lock(&samples));
        assert_eq!(once.len(), 2 * (LEAD_IN.len() + 480));
        assert_eq!(once[2 * LEAD_IN.len() - 1..][..2], [0, 20_000]);

        volume.mute(true);
        let ring = output.cue(Cue::Ring, WHOLE);
        while lock(&samples).len() < 2 * RATE as usize {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        drop(ring);
        near(&lock(&samples), 2 * RATE as usize - 1, 102);
        output.cue(Cue::Notification, WHOLE).wait().await;
    }

    #[tokio::test]
    async fn behind_the_softvol_the_level_is_not_applied_twice() {
        let (output, volume, samples) = heard(Sounds::stock(), true);
        volume.set(5);
        let (tx, rx) = mpsc::unbounded_channel();
        tx.send(piece(RATE, vec![8_000; 100])).unwrap();
        drop(tx);
        output.play(rx, Level::User { percent: 50 }).wait().await;
        near(&lock(&samples), 50, 4_000);
    }
}
