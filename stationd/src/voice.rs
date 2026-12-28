//! `voice.mode = "own"`: stationd answers the wake word on the speaker
//! itself. One answer at a time: a new wake word cuts the current one off,
//! speech and all. Reminders are spoken here too, since aliced, blocked,
//! would not ask for them, and timers and alarms ring here until the wake
//! word. As with aliced, the wake word is answered by aliced's «listening»
//! sound and ring, and maind's player is turned down until the answer ends.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use futures_util::future::{BoxFuture, maybe_done};
use prost_types::value::Kind;
use tokio::sync::{Mutex, broadcast, mpsc};
use tokio::task::JoinHandle;

use crate::audio::encode_ogg_opus;
use crate::brain::Brain;
use crate::capture::Capture;
use crate::device::{
    PLAYED_ACTION, Player, STOP_ACTION, played_id, rings_alarm, said_text, stream_field,
};
use crate::duck::{self, Duck, Ducker};
use crate::eou::End;
use crate::journal::log;
use crate::maind::{Spot, mic};
use crate::playback;
use crate::proto::Directive;
use crate::request::{self, Progress};
use crate::ring::{self, Flash, Ring, Show};
use crate::session::VoiceRequest;
use crate::speech::Live;

/// What answers and plays; the real one is [`Speaker`].
pub trait Mouth: Send + Sync + 'static {
    /// Starts recognizing the phrase from its `audio` while it is said, if
    /// the first stt route can.
    fn listen(&self, audio: mpsc::UnboundedReceiver<Arc<[i16]>>) -> Option<Live>;
    /// Answers `ogg`, reporting as a voice request does.
    fn answer(
        &self,
        ogg: Vec<u8>,
        player: Option<Player>,
        live: Option<Live>,
        progress: mpsc::UnboundedSender<Progress>,
    ) -> BoxFuture<'static, ()>;
    fn say(
        &self,
        text: String,
        progress: mpsc::UnboundedSender<Progress>,
    ) -> BoxFuture<'static, ()>;
    /// Plays the Ogg/Opus pieces until `audio` closes.
    fn play(&self, audio: mpsc::UnboundedReceiver<Vec<u8>>) -> BoxFuture<'static, ()>;
    /// Plays the «listening» sound.
    fn earcon(&self) -> BoxFuture<'static, ()>;
    /// Tells that the wake word was heard but no phrase followed.
    fn cancel(&self) -> BoxFuture<'static, ()> {
        Box::pin(async {})
    }
    /// Rings a timer, or an alarm that grows louder, until dropped.
    fn chime(&self, alarm: bool) -> BoxFuture<'static, ()>;
    /// Turns maind's player down until the result is dropped.
    fn duck(&self) -> Duck;
    /// Lights the ring with `show` until the result is dropped.
    fn ring(&self, show: Show) -> Option<ring::Hold> {
        let _ = show;
        None
    }
}

/// The longest the earcon may take; it is about 0.3 s.
const EARCON_MAX: Duration = Duration::from_secs(2);
/// A ring nobody stops ends by itself after this long.
const RING_FOR: Duration = Duration::from_secs(10 * 60);

/// The request path of [`request::handle`] and the speaker's `aplay`.
pub struct Speaker {
    pub brain: Arc<Brain>,
    pub capture: Option<Arc<Capture>>,
    pub ducker: Arc<Ducker>,
    pub ring: Arc<Ring>,
    /// `platform.own`: the speaker's own cues that maind would give.
    pub own_platform: bool,
}

/// A player at the volume maind's own player has, ducked or not, also
/// when the volume changes while it plays.
fn player(ducker: &Arc<Ducker>) -> Option<playback::Player> {
    let gain = ducker.level().map(|level| {
        let (ducker, mut last) = (ducker.clone(), duck::gain(level));
        Box::new(move || {
            last = ducker.level().map_or(last, duck::gain);
            last
        }) as playback::Gain
    });
    playback::Player::spawn(gain)
        .map_err(|err| log(format_args!("own: {err}")))
        .ok()
}

impl Mouth for Speaker {
    fn listen(&self, audio: mpsc::UnboundedReceiver<Arc<[i16]>>) -> Option<Live> {
        self.brain.listen_live(audio, mic::SAMPLE_RATE)
    }

    fn answer(
        &self,
        ogg: Vec<u8>,
        player: Option<Player>,
        live: Option<Live>,
        progress: mpsc::UnboundedSender<Progress>,
    ) -> BoxFuture<'static, ()> {
        let req = VoiceRequest {
            message_id: uuid::Uuid::new_v4().to_string(),
            stream: 0,
            request_id: None,
            sequence_number: None,
            audio: ogg,
            player,
        };
        let (brain, capture) = (self.brain.clone(), self.capture.clone());
        Box::pin(request::handle(brain, None, live, capture, req, progress))
    }

    fn say(
        &self,
        text: String,
        progress: mpsc::UnboundedSender<Progress>,
    ) -> BoxFuture<'static, ()> {
        let id = uuid::Uuid::new_v4().to_string();
        Box::pin(request::say(self.brain.clone(), id, text, progress))
    }

    fn play(&self, mut audio: mpsc::UnboundedReceiver<Vec<u8>>) -> BoxFuture<'static, ()> {
        let ducker = self.ducker.clone();
        Box::pin(async move {
            let Some(first) = audio.recv().await else {
                return;
            };
            let Some(mut player) = player(&ducker) else {
                return;
            };
            let mut next = Some(first);
            while let Some(ogg) = next {
                if let Err(err) = player.push(&ogg).await {
                    return log(format_args!("own: {err}"));
                }
                next = audio.recv().await;
            }
            if let Err(err) = player.finish().await {
                log(format_args!("own: {err}"));
            }
        })
    }

    fn earcon(&self) -> BoxFuture<'static, ()> {
        let Some(sound) = playback::earcon() else {
            return Box::pin(async {});
        };
        Box::pin(cue(self.ducker.clone(), sound.to_vec()))
    }

    fn cancel(&self) -> BoxFuture<'static, ()> {
        if !self.own_platform {
            return Box::pin(async {});
        }
        self.ring.flash(Flash::Cancel);
        let Some(sound) = playback::stock_sound(playback::CANCEL) else {
            return Box::pin(async {});
        };
        Box::pin(cue(self.ducker.clone(), sound))
    }

    fn chime(&self, alarm: bool) -> BoxFuture<'static, ()> {
        let Some(sound) = playback::ring_sound() else {
            log(format_args!("own: no ring sound"));
            return Box::pin(async {});
        };
        let gain = ring_gain(self.ducker.clone(), alarm);
        Box::pin(async move {
            let mut player = match playback::Player::spawn(Some(gain)) {
                Ok(player) => player,
                Err(err) => return log(format_args!("own: ring: {err}")),
            };
            loop {
                if let Err(err) = player.pcm(sound).await {
                    return log(format_args!("own: ring: {err}"));
                }
            }
        })
    }

    fn duck(&self) -> Duck {
        self.ducker.hold()
    }

    fn ring(&self, show: Show) -> Option<ring::Hold> {
        Some(self.ring.show(show))
    }
}

/// Plays a short sound at maind's volume, past the duck.
async fn cue(ducker: Arc<Ducker>, sound: Vec<i16>) {
    let Some(mut player) = player(&ducker) else {
        return;
    };
    if let Err(err) = player.pcm(&playback::lead_in(&sound)).await {
        return log(format_args!("own: cue: {err}"));
    }
    if let Err(err) = player.finish().await {
        log(format_args!("own: cue: {err}"));
    }
}

/// A ring at maind's volume, but never quieter than level 1: it must wake
/// a speaker turned down. An alarm rises as maind's own does, whatever
/// the volume: level 1 to `max_level` (default 7) in 2 min (`alarmd` in
/// quasar.cfg: steps of 20 s, `finishAlarmUserVolume`).
pub(crate) fn ring_gain(ducker: Arc<Ducker>, alarm: bool) -> playback::Gain {
    ring_gain_max(ducker, alarm, 7)
}

pub(crate) fn ring_gain_max(ducker: Arc<Ducker>, alarm: bool, max_level: u8) -> playback::Gain {
    let max_level = max_level.clamp(1, 10);
    let steps = u64::from(max_level.saturating_sub(1));
    let start = Instant::now();
    let mut level = None;
    let mut logged = None;
    Box::new(move || {
        level = ducker.level().or(level);
        let rise = alarm.then(|| alarm_rise(start.elapsed()));
        let reached = rise.map(|r| ALARM_START + (r * steps as f32) as u64);
        if reached.is_some() && reached != logged {
            logged = reached;
            log(format_args!(
                "own: alarm at level {}",
                reached.unwrap_or(ALARM_START)
            ));
        }
        ring_level_max(rise, level.map(duck::gain), max_level)
    })
}

const ALARM_START: u64 = 1;
/// maind's six steps of 20 s, made smooth.
const ALARM_RISE: Duration = Duration::from_secs(120);

/// How far an alarm has risen, 0 to 1.
fn alarm_rise(rung: Duration) -> f32 {
    (rung.as_secs_f32() / ALARM_RISE.as_secs_f32()).min(1.0)
}

/// The gain of a ring `rise` into an alarm's, or of a timer's. Even in
/// dB, so that it is heard to grow evenly.
#[cfg(test)]
fn ring_level(rise: Option<f32>, maind: Option<f32>) -> f32 {
    ring_level_max(rise, maind, 7)
}

fn ring_level_max(rise: Option<f32>, maind: Option<f32>, max_level: u8) -> f32 {
    // In dB of the levels' `volumeDbLevels` below level 10: level 1..10.
    const START_DB: f32 = 33.9 - 73.6;
    const LEVEL_DB: [f32; 11] = [
        21.8 - 73.6,
        33.9 - 73.6,
        38.1 - 73.6,
        42.3 - 73.6,
        46.5 - 73.6,
        50.8 - 73.6,
        55.0 - 73.6,
        59.2 - 73.6,
        64.0 - 73.6,
        68.8 - 73.6,
        0.0,
    ];
    let end_db = LEVEL_DB[usize::from(max_level.clamp(1, 10))];
    let db = START_DB + (end_db - START_DB) * rise.unwrap_or_default();
    let ramp = 10f32.powf(db / 20.0);
    match rise {
        Some(_) => ramp,
        None => maind.map_or(ramp, |gain| gain.max(ramp)),
    }
}

/// What stationd itself makes heard: its wake word may come back from
/// the speaker.
#[derive(Default)]
pub struct Sounding {
    pub playing: AtomicBool,
    /// Held while an answer, a reminder or a ring is heard; a reminder
    /// waits for the answer before it, and the other way round.
    pub(crate) speaking: Mutex<()>,
    pub(crate) ringing: AtomicBool,
    /// From the wake word to the end of its answer.
    pub(crate) answering: AtomicBool,
}

/// What the words of `platform.commands` act on.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Heeding {
    Ring,
    Player,
}

impl Sounding {
    pub fn now(&self) -> bool {
        self.playing.load(Ordering::Relaxed) || self.speaking.try_lock().is_err()
    }

    /// Sounding, or a phrase is still being heard or answered.
    pub fn busy(&self) -> bool {
        self.now() || self.answering.load(Ordering::Relaxed)
    }

    /// A ring, or the player with nothing said over it: a phrase after the
    /// wake word holds its own commands, and stationd's answer would have
    /// to be heard through.
    pub fn heeding(&self) -> Option<Heeding> {
        if self.ringing.load(Ordering::Relaxed) {
            Some(Heeding::Ring)
        } else if self.playing.load(Ordering::Relaxed)
            && !self.answering.load(Ordering::Relaxed)
            && self.speaking.try_lock().is_ok()
        {
            Some(Heeding::Player)
        } else {
            None
        }
    }
}

/// Clears the flag when dropped, as when a ring is cut off.
struct Raised<'a>(&'a AtomicBool);

impl<'a> Raised<'a> {
    fn new(flag: &'a AtomicBool) -> Self {
        flag.store(true, Ordering::Relaxed);
        Self(flag)
    }
}

impl Drop for Raised<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Relaxed);
    }
}

/// Answers each wake word from `spots` and speaks the reminders among
/// `pushes`, until `spots` closes. Keeps `sounding.playing` set while the
/// player plays.
pub async fn run<M: Mouth>(
    mouth: Arc<M>,
    mut spots: mpsc::UnboundedReceiver<Spot>,
    mut pushes: broadcast::Receiver<Vec<Directive>>,
    sounding: Arc<Sounding>,
) {
    let mut jobs: Vec<JoinHandle<()>> = Vec::new();
    let mut player = Tracked::default();
    loop {
        jobs.retain(|j| !j.is_finished());
        tokio::select! {
            spot = spots.recv() => {
                let Some(spot) = spot else { break };
                if spot.button && busy(&jobs) {
                    log(format_args!("own: stopped by the button"));
                    jobs.drain(..).for_each(|j| j.abort());
                    continue;
                }
                if busy(&jobs) {
                    log(format_args!("own: cut off by the wake word"));
                }
                jobs.drain(..).for_each(|j| j.abort());
                let job = answer(mouth.clone(), sounding.clone(), spot, player.now(Instant::now()));
                jobs.push(tokio::spawn(job));
            }
            pushed = pushes.recv() => match pushed {
                Ok(directives) => {
                    if directives.iter().any(|d| d.name == STOP_ACTION) {
                        if busy(&jobs) {
                            log(format_args!("own: stopped by the button"));
                        }
                        jobs.drain(..).for_each(|j| j.abort());
                    }
                    player.follow(&directives, Instant::now());
                    let now = player.now(Instant::now());
                    sounding.playing.store(now.is_some_and(|p| p.state == "playing"), Ordering::Relaxed);
                    for text in directives.iter().filter_map(|d| said_text(d.payload.as_ref())) {
                        let job = say(mouth.clone(), sounding.clone(), text.to_owned());
                        jobs.push(tokio::spawn(job));
                    }
                    for alarm in directives.iter().filter_map(rings_alarm) {
                        jobs.push(tokio::spawn(ring_out(mouth.clone(), sounding.clone(), alarm)));
                    }
                }
                Err(broadcast::error::RecvError::Lagged(n)) => {
                    log(format_args!("own: {n} pushes missed"));
                }
                Err(broadcast::error::RecvError::Closed) => break,
            },
        }
    }
    jobs.iter().for_each(JoinHandle::abort);
}

/// Whether a job still runs: the list is pruned only when the loop wakes,
/// so an answer that ended since then is still in it.
fn busy(jobs: &[JoinHandle<()>]) -> bool {
    jobs.iter().any(|j| !j.is_finished())
}

async fn answer<M: Mouth>(
    mouth: Arc<M>,
    sounding: Arc<Sounding>,
    spot: Spot,
    player: Option<Player>,
) {
    let _answering = Raised::new(&sounding.answering);
    let Spot {
        phrase,
        audio,
        verdict,
        ..
    } = spot;
    // The phrase is taken while asr-golos checks the word: a false word
    // shows nothing at all.
    let mut phrase = std::pin::pin!(maybe_done(phrase));
    if let Some(mut verdict) = verdict {
        let mut taken = false;
        let heard = loop {
            tokio::select! {
                heard = &mut verdict => break heard,
                () = &mut phrase, if !taken => taken = true,
            }
        };
        if !heard {
            return log(format_args!("own: dropped, the wake word was not heard"));
        }
    }
    let _duck = mouth.duck();
    let ring = mouth.ring(Show::Listening);
    let live = mouth.listen(audio);
    // A stuck aplay must not keep the phrase from being heard.
    let earcon = tokio::time::timeout(EARCON_MAX, mouth.earcon());
    let _ = tokio::join!(phrase.as_mut(), earcon);
    let Some(phrase) = phrase.as_mut().take_output() else {
        return;
    };
    let phrase = match phrase {
        Ok(phrase) => phrase,
        Err(err) => return log(format_args!("own: no phrase: {err}")),
    };
    let listened = phrase.listened.as_millis();
    if phrase.end == End::Silent {
        log(format_args!("own: silence ({listened} ms)"));
        return mouth.cancel().await;
    }
    log(format_args!(
        "own: phrase of {listened} ms, speech {} ms{}",
        phrase.speech.as_millis(),
        if phrase.end == End::Cut { ", cut" } else { "" }
    ));
    if let Some(ring) = &ring {
        ring.think();
    }
    let serial = uuid::Uuid::new_v4().as_u128() as u32;
    let pcm = phrase.pcm;
    let ogg = tokio::task::spawn_blocking(move || encode_ogg_opus(&pcm, mic::SAMPLE_RATE, serial))
        .await
        .map_err(|e| e.to_string())
        .and_then(|r| r.map_err(|e| e.to_string()));
    let ogg = match ogg {
        Ok(ogg) => ogg,
        Err(err) => return log(format_args!("own: cannot encode the phrase: {err}")),
    };
    let _turn = sounding.speaking.lock().await;
    let (progress, heard) = mpsc::unbounded_channel();
    let (audio, played) = mpsc::unbounded_channel();
    tokio::join!(
        mouth.answer(ogg, player, live, progress),
        forward(heard, audio, ring.as_ref()),
        mouth.play(played)
    );
}

async fn say<M: Mouth>(mouth: Arc<M>, sounding: Arc<Sounding>, text: String) {
    let _turn = sounding.speaking.lock().await;
    let _duck = mouth.duck();
    let _ring = mouth.ring(Show::Speaking);
    let (progress, heard) = mpsc::unbounded_channel();
    let (audio, played) = mpsc::unbounded_channel();
    tokio::join!(
        mouth.say(text, progress),
        forward(heard, audio, None),
        mouth.play(played)
    );
}

/// Rings with maind's player turned down until the wake word cuts it off.
async fn ring_out<M: Mouth>(mouth: Arc<M>, sounding: Arc<Sounding>, alarm: bool) {
    let _turn = sounding.speaking.lock().await;
    let _ringing = Raised::new(&sounding.ringing);
    let _duck = mouth.duck();
    let _ring = mouth.ring(Show::Ringing);
    let what = if alarm { "an alarm" } else { "a timer" };
    log(format_args!("own: ringing {what}"));
    if tokio::time::timeout(RING_FOR, mouth.chime(alarm))
        .await
        .is_err()
    {
        log(format_args!("own: {what} rang unanswered"));
    }
}

/// Passes on the speech of a request's progress; the ring turns to
/// «speaking» as it starts.
async fn forward(
    mut progress: mpsc::UnboundedReceiver<Progress>,
    audio: mpsc::UnboundedSender<Vec<u8>>,
    ring: Option<&ring::Hold>,
) {
    while let Some(p) = progress.recv().await {
        let piece = match p {
            Progress::Answered { reply, .. } => reply.audio,
            Progress::Audio { audio, .. } => audio,
            Progress::Done { .. } => break,
            Progress::Heard { .. } | Progress::Speaking { .. } | Progress::Spoken { .. } => {
                continue;
            }
        };
        if let Some(ring) = ring {
            ring.speak();
        }
        let _ = audio.send(piece);
    }
}

/// The speaker's player as stationd's own directives left it: aliced no
/// longer reports it. A pause by the speaker's button goes unseen.
#[derive(Default)]
struct Tracked {
    player: Option<Player>,
    since: Option<Instant>,
}

impl Tracked {
    fn follow(&mut self, directives: &[Directive], now: Instant) {
        for d in directives {
            let state = match d.name.as_str() {
                "audio_play" => {
                    self.player = Some(Player {
                        state: "playing",
                        stream_id: stream_field(d, "id")
                            .and_then(|k| match k {
                                Kind::StringValue(s) => Some(s.clone()),
                                _ => None,
                            })
                            .unwrap_or_default(),
                        offset_ms: stream_field(d, "offset_ms")
                            .and_then(|k| match k {
                                Kind::NumberValue(n) => Some(*n as i64),
                                _ => None,
                            })
                            .unwrap_or_default(),
                    });
                    self.since = Some(now);
                    continue;
                }
                "player_pause" => "paused",
                "player_continue" => {
                    if let Some(p) = self.player.as_mut().filter(|p| p.state == "paused") {
                        p.state = "playing";
                        self.since = Some(now);
                    }
                    continue;
                }
                "audio_stop" => "stopped",
                // A stream that ended after another began says nothing.
                PLAYED_ACTION
                    if self.player.as_ref().map(|p| p.stream_id.as_str()) == played_id(d) =>
                {
                    "finished"
                }
                _ => continue,
            };
            self.player = self.now(now).map(|p| Player { state, ..p });
        }
    }

    /// The player at `now`, its position moved on while it plays.
    fn now(&self, now: Instant) -> Option<Player> {
        let p = self.player.clone()?;
        let played = match (p.state, self.since) {
            ("playing", Some(since)) => now.duration_since(since).as_millis() as i64,
            _ => 0,
        };
        Some(Player {
            offset_ms: p.offset_ms + played,
            ..p
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex as StdMutex;
    use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
    use std::time::Duration;

    use super::*;
    use crate::device::{audio_play_directive, audio_stop_directive, player_pause_directives};
    use crate::maind::Phrase;
    use crate::session::Reply;

    /// Records what it is asked; `hang` keeps the first playback going
    /// until it is dropped. Answers find maind's player turned down.
    struct Fake {
        seen: Arc<StdMutex<Vec<String>>>,
        hang: bool,
        /// The earcon never ends, as when aplay cannot get the device.
        mute_earcon: bool,
        earcons: AtomicUsize,
        ducker: Arc<Ducker>,
        master: Arc<AtomicU8>,
        ring: Arc<Ring>,
        shown: tokio::sync::watch::Receiver<(u64, Show)>,
    }

    impl Default for Fake {
        fn default() -> Self {
            let (ducker, master, _) = duck::tests::ducker(82);
            let (ring, shown) = Ring::idle();
            Self {
                ring,
                shown,
                seen: Arc::default(),
                hang: false,
                mute_earcon: false,
                earcons: AtomicUsize::new(0),
                ducker,
                master,
            }
        }
    }

    struct Noted(Arc<StdMutex<Vec<String>>>, &'static str);

    impl Drop for Noted {
        fn drop(&mut self) {
            self.0.lock().unwrap().push(self.1.into());
        }
    }

    impl Fake {
        fn seen(&self) -> Vec<String> {
            self.seen.lock().unwrap().clone()
        }

        fn master(&self) -> u8 {
            self.master.load(Ordering::SeqCst)
        }
    }

    fn reply(progress: &mpsc::UnboundedSender<Progress>, text: &str) {
        let reply = Reply {
            text: text.into(),
            audio: text.as_bytes().to_vec(),
        };
        let id = "x".to_owned();
        let _ = progress.send(Progress::Answered { id, reply });
    }

    impl Mouth for Fake {
        fn listen(&self, _: mpsc::UnboundedReceiver<Arc<[i16]>>) -> Option<Live> {
            None
        }

        fn answer(
            &self,
            ogg: Vec<u8>,
            player: Option<Player>,
            _: Option<Live>,
            progress: mpsc::UnboundedSender<Progress>,
        ) -> BoxFuture<'static, ()> {
            assert!(ogg.starts_with(b"OggS"));
            assert_eq!(self.master(), 18, "ducked while answering");
            assert_eq!(self.shown.borrow().1, Show::Thinking);
            let state = player.map_or("none", |p| p.state);
            self.seen.lock().unwrap().push(format!("answer, {state}"));
            reply(&progress, "answer");
            Box::pin(async {})
        }

        fn say(
            &self,
            text: String,
            progress: mpsc::UnboundedSender<Progress>,
        ) -> BoxFuture<'static, ()> {
            reply(&progress, &text);
            Box::pin(async {})
        }

        fn play(&self, mut audio: mpsc::UnboundedReceiver<Vec<u8>>) -> BoxFuture<'static, ()> {
            let seen = self.seen.clone();
            let hang = self.hang && seen.lock().unwrap().len() == 1;
            let shown = self.shown.clone();
            Box::pin(async move {
                let _cut = Noted(seen.clone(), "play over");
                while let Some(piece) = audio.recv().await {
                    assert_eq!(
                        shown.borrow().1,
                        Show::Speaking,
                        "speaking once the answer sounds"
                    );
                    let piece = String::from_utf8(piece).unwrap();
                    seen.lock().unwrap().push(format!("play {piece}"));
                }
                if hang {
                    std::future::pending::<()>().await;
                }
            })
        }

        fn earcon(&self) -> BoxFuture<'static, ()> {
            self.earcons.fetch_add(1, Ordering::SeqCst);
            if self.mute_earcon {
                return Box::pin(std::future::pending());
            }
            Box::pin(async {})
        }

        fn chime(&self, alarm: bool) -> BoxFuture<'static, ()> {
            assert_eq!(self.master(), 18, "ducked while ringing");
            assert_eq!(self.shown.borrow().1, Show::Ringing);
            let what = if alarm { "ring alarm" } else { "ring timer" };
            self.seen.lock().unwrap().push(what.into());
            let seen = self.seen.clone();
            Box::pin(async move {
                let _cut = Noted(seen, "ring over");
                std::future::pending::<()>().await;
            })
        }

        fn duck(&self) -> Duck {
            self.ducker.hold()
        }

        fn ring(&self, show: Show) -> Option<ring::Hold> {
            Some(self.ring.show(show))
        }

        fn cancel(&self) -> BoxFuture<'static, ()> {
            self.seen.lock().unwrap().push("cancel".into());
            Box::pin(async {})
        }
    }

    fn spot(end: End) -> Spot {
        let phrase = Phrase {
            pcm: vec![0; 16_000],
            end,
            listened: Duration::from_secs(1),
            speech: Duration::from_millis(500),
        };
        Spot {
            phrase: Box::pin(async move { Ok(phrase) }),
            audio: mpsc::unbounded_channel().1,
            confirm: None,
            verdict: None,
            button: false,
        }
    }

    #[tokio::test]
    async fn a_word_asr_did_not_hear_shows_nothing() {
        let mouth = Arc::new(Fake::default());
        let (spots, rx) = mpsc::unbounded_channel();
        let (_push, pushes) = broadcast::channel(4);
        let running = tokio::spawn(run(mouth.clone(), rx, pushes, Arc::default()));
        let shown = *mouth.shown.borrow();
        let (said, verdict) = tokio::sync::oneshot::channel();
        spots
            .send(Spot {
                phrase: Box::pin(std::future::pending()),
                verdict: Some(Box::pin(async { verdict.await.unwrap() })),
                ..spot(End::Spoken)
            })
            .unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        said.send(false).unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(*mouth.shown.borrow(), shown, "no ring");
        assert_eq!(mouth.earcons.load(Ordering::SeqCst), 0);
        assert_eq!(mouth.master(), 82, "the player was never turned down");
        spots
            .send(Spot {
                verdict: Some(Box::pin(async { true })),
                ..spot(End::Spoken)
            })
            .unwrap();
        until(|| mouth.seen().len() >= 3).await;
        assert_eq!(mouth.seen(), ["answer, none", "play answer", "play over"]);
        assert_eq!(mouth.earcons.load(Ordering::SeqCst), 1);
        drop(spots);
        running.await.unwrap();
    }

    #[tokio::test]
    async fn the_button_listens_when_idle_and_stops_when_busy() {
        let mouth = Arc::new(Fake {
            hang: true,
            ..Fake::default()
        });
        let (spots, rx) = mpsc::unbounded_channel();
        let (_push, pushes) = broadcast::channel(4);
        let running = tokio::spawn(run(mouth.clone(), rx, pushes, Arc::default()));
        let button = || Spot {
            button: true,
            ..spot(End::Spoken)
        };
        spots.send(button()).unwrap();
        until(|| mouth.seen().len() >= 2).await;
        assert_eq!(mouth.seen(), ["answer, none", "play answer"]);
        spots.send(button()).unwrap();
        until(|| mouth.seen().len() >= 3 && mouth.master() == 82).await;
        assert_eq!(mouth.seen(), ["answer, none", "play answer", "play over"]);
        assert_eq!(mouth.earcons.load(Ordering::SeqCst), 1);
        drop(spots);
        running.await.unwrap();
    }

    async fn settle() {
        for _ in 0..50 {
            tokio::task::yield_now().await;
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    /// A loaded CI runner can take longer than `settle` to finish an answer.
    async fn until(done: impl Fn() -> bool) {
        for _ in 0..500 {
            if done() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_stuck_earcon_does_not_stop_the_phrase_being_answered() {
        let mouth = Arc::new(Fake {
            mute_earcon: true,
            ..Fake::default()
        });
        let (spots, rx) = mpsc::unbounded_channel();
        let (_push, pushes) = broadcast::channel(4);
        let running = tokio::spawn(run(mouth.clone(), rx, pushes, Arc::default()));
        for n in 1..=2 {
            spots.send(spot(End::Spoken)).unwrap();
            until(|| mouth.seen().len() >= 3 * n).await;
        }
        let answered = ["answer, none", "play answer", "play over"];
        assert_eq!(mouth.seen(), [answered, answered].concat());
        drop(spots);
        running.await.unwrap();
    }

    #[tokio::test]
    async fn a_new_wake_word_cuts_the_answer_off() {
        let mouth = Arc::new(Fake {
            hang: true,
            ..Fake::default()
        });
        let (spots, rx) = mpsc::unbounded_channel();
        let (_push, pushes) = broadcast::channel(4);
        let running = tokio::spawn(run(mouth.clone(), rx, pushes, Arc::default()));
        spots.send(spot(End::Spoken)).unwrap();
        until(|| mouth.seen().len() >= 2).await;
        assert_eq!(mouth.seen(), ["answer, none", "play answer"]);
        assert_eq!(mouth.master(), 18, "ducked while the answer plays");
        spots.send(spot(End::Spoken)).unwrap();
        until(|| mouth.seen().len() >= 6 && mouth.master() == 82).await;
        assert_eq!(
            mouth.seen(),
            [
                "answer, none",
                "play answer",
                "play over",
                "answer, none",
                "play answer",
                "play over"
            ]
        );
        assert_eq!(mouth.earcons.load(Ordering::SeqCst), 2);
        assert_eq!(mouth.master(), 82);
        drop(spots);
        running.await.unwrap();
    }

    #[tokio::test]
    async fn an_answer_that_ended_is_not_cut_off() {
        let ended = tokio::spawn(async {});
        settle().await;
        assert!(!busy(&[ended]));
        let running = tokio::spawn(std::future::pending::<()>());
        assert!(busy(&[running]));
    }

    #[tokio::test]
    async fn silence_after_the_wake_word_is_left_unanswered() {
        let mouth = Arc::new(Fake::default());
        let (spots, rx) = mpsc::unbounded_channel();
        let (_push, pushes) = broadcast::channel(4);
        let running = tokio::spawn(run(mouth.clone(), rx, pushes, Arc::default()));
        spots.send(spot(End::Silent)).unwrap();
        settle().await;
        assert_eq!(mouth.seen(), ["cancel"]);
        assert_eq!(mouth.shown.borrow().1, Show::Off);
        assert_eq!(mouth.earcons.load(Ordering::SeqCst), 1);
        assert_eq!(mouth.master(), 82);
        drop(spots);
        running.await.unwrap();
    }

    #[tokio::test]
    async fn reminders_are_spoken_and_the_player_is_followed() {
        let mouth = Arc::new(Fake::default());
        let (spots, rx) = mpsc::unbounded_channel();
        let (push, pushes) = broadcast::channel(4);
        let running = tokio::spawn(run(mouth.clone(), rx, pushes, Arc::default()));
        push.send(vec![crate::device::say_directive("Напоминаю: чай")])
            .unwrap();
        push.send(vec![audio_play_directive("s1", "http://x/a.mp3", "", 0)])
            .unwrap();
        until(|| mouth.seen().len() >= 2).await;
        spots.send(spot(End::Spoken)).unwrap();
        until(|| mouth.seen().len() >= 5).await;
        assert_eq!(
            mouth.seen(),
            [
                "play Напоминаю: чай",
                "play over",
                "answer, playing",
                "play answer",
                "play over"
            ]
        );
        drop(spots);
        running.await.unwrap();
    }

    #[tokio::test]
    async fn a_ring_goes_on_until_the_wake_word() {
        let mouth = Arc::new(Fake::default());
        let (spots, rx) = mpsc::unbounded_channel();
        let (push, pushes) = broadcast::channel(4);
        let running = tokio::spawn(run(mouth.clone(), rx, pushes, Arc::default()));
        push.send(vec![crate::device::ring_directive(true, "")])
            .unwrap();
        until(|| !mouth.seen().is_empty()).await;
        settle().await;
        assert_eq!(mouth.seen(), ["ring alarm"]);
        assert_eq!(mouth.master(), 18);
        spots.send(spot(End::Spoken)).unwrap();
        until(|| mouth.seen().len() >= 5).await;
        assert_eq!(
            mouth.seen(),
            [
                "ring alarm",
                "ring over",
                "answer, none",
                "play answer",
                "play over"
            ]
        );
        drop(spots);
        running.await.unwrap();
    }

    #[tokio::test]
    async fn the_action_button_stops_a_ring() {
        let mouth = Arc::new(Fake::default());
        let (spots, rx) = mpsc::unbounded_channel();
        let (push, pushes) = broadcast::channel(4);
        let running = tokio::spawn(run(mouth.clone(), rx, pushes, Arc::default()));
        push.send(vec![crate::device::ring_directive(false, "")])
            .unwrap();
        until(|| !mouth.seen().is_empty()).await;
        push.send(vec![crate::device::stop_directive()]).unwrap();
        until(|| mouth.seen().len() >= 2 && mouth.master() == 82).await;
        assert_eq!(mouth.seen(), ["ring timer", "ring over"]);
        drop(spots);
        running.await.unwrap();
    }

    #[test]
    fn an_alarm_grows_smoothly_from_level_1_and_a_timer_does_not() {
        let loud = Some(0.5);
        let db = |ms| {
            let rise = alarm_rise(Duration::from_millis(ms));
            20.0 * ring_level(Some(rise), loud).log10()
        };
        assert!(
            (db(0) - -39.7).abs() < 0.01,
            "level 1 even when maind is louder"
        );
        assert!((db(119_999) - -14.4).abs() < 0.01);
        // Looked at every 250 ms as it plays.
        for ms in (0..120_000).step_by(250) {
            let up = db(ms + 250) - db(ms);
            assert!(up > 0.0 && up < 0.1, "{ms} ms: {up} dB");
        }
        assert!((db(600_000) - -14.4).abs() < 0.01, "then stays at level 7");
        assert_eq!(ring_level(None, loud), 0.5);
        assert!((20.0 * ring_level(None, Some(0.0)).log10() - -39.7).abs() < 0.01);
    }

    #[test]
    fn follows_the_player_through_its_directives() {
        let t0 = Instant::now();
        let mut tracked = Tracked::default();
        assert_eq!(tracked.now(t0), None);
        tracked.follow(
            &[audio_play_directive("s1", "http://x/a.mp3", "", 4_000)],
            t0,
        );
        let later = t0 + Duration::from_secs(10);
        let playing = tracked.now(later).unwrap();
        assert_eq!(
            (playing.state, playing.stream_id.as_str(), playing.offset_ms),
            ("playing", "s1", 14_000)
        );
        tracked.follow(&player_pause_directives(), later);
        let paused = tracked.now(later + Duration::from_secs(60)).unwrap();
        assert_eq!((paused.state, paused.offset_ms), ("paused", 14_000));
        tracked.follow(&[audio_stop_directive()], later);
        assert_eq!(tracked.now(later).unwrap().state, "stopped");
    }

    #[test]
    fn only_the_stream_playing_can_end() {
        use crate::device::played_directive;
        let t0 = Instant::now();
        let mut tracked = Tracked::default();
        tracked.follow(&[audio_play_directive("s2", "http://x/a.mp3", "", 0)], t0);
        tracked.follow(&[played_directive("s1")], t0);
        assert_eq!(tracked.now(t0).unwrap().state, "playing");
        tracked.follow(&[played_directive("s2")], t0);
        assert_eq!(tracked.now(t0).unwrap().state, "finished");
    }

    #[test]
    fn a_resumed_stream_plays_on_from_where_it_was_paused() {
        let t0 = Instant::now();
        let at = |s| t0 + Duration::from_secs(s);
        let go_on = [crate::device::player_continue_directive()];
        let mut tracked = Tracked::default();
        tracked.follow(&go_on, t0);
        assert!(tracked.now(t0).is_none());
        tracked.follow(&[audio_play_directive("s", "http://x/a.mp3", "", 0)], t0);
        tracked.follow(&player_pause_directives(), at(5));
        tracked.follow(&go_on, at(60));
        let now = tracked.now(at(62)).unwrap();
        assert_eq!((now.state, now.offset_ms), ("playing", 7_000));
    }

    #[tokio::test]
    async fn sounds_while_it_speaks_or_plays() {
        let sounding = Sounding::default();
        assert!(!sounding.now());
        let turn = sounding.speaking.lock().await;
        assert!(sounding.now());
        drop(turn);
        sounding.playing.store(true, Ordering::Relaxed);
        assert!(sounding.now());
    }

    #[tokio::test]
    async fn heeds_commands_over_a_ring_or_the_player_alone() {
        let sounding = Sounding::default();
        assert_eq!(sounding.heeding(), None);
        sounding.playing.store(true, Ordering::Relaxed);
        assert_eq!(sounding.heeding(), Some(Heeding::Player));
        let turn = sounding.speaking.lock().await;
        assert_eq!(sounding.heeding(), None);
        let ringing = Raised::new(&sounding.ringing);
        assert_eq!(sounding.heeding(), Some(Heeding::Ring));
        drop((ringing, turn));
        assert_eq!(sounding.heeding(), Some(Heeding::Player));
        let answering = Raised::new(&sounding.answering);
        assert_eq!(sounding.heeding(), None);
        drop(answering);
        assert_eq!(sounding.heeding(), Some(Heeding::Player));
    }
}
