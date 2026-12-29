//! stationd's own answers. One at a time: a new wake word cuts the current
//! one off, speech and all. Reminders are spoken here too, and timers and
//! alarms ring here until the wake word. The player is turned down until the
//! answer ends.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use futures_util::future::{BoxFuture, maybe_done};
use tokio::sync::{broadcast, mpsc};
use tokio::task::JoinHandle;

use crate::legacy::brain::Brain;
use crate::legacy::capture::Capture;
use crate::legacy::request::{self, Speech, VoiceRequest};
use stationd_core::legacy::Sounding;
use stationd_core::legacy::device::Player;
use stationd_core::legacy::{Command, End, Event, SAMPLE_RATE, Spot};
use stationd_helpers::audio::encode_ogg_opus;
use stationd_helpers::journal::log;
use stationd_hw::legacy::ring::{self, Flash, Ring, Show};
use stationd_player::legacy::duck::{self, Duck, Ducker};
use stationd_player::legacy::playback;
use stationd_player::legacy::ring_gain::ring_gain;
use stationd_providers::legacy::speech::Live;

/// What answers and plays; the real one is [`Speaker`].
pub trait Mouth: Send + Sync + 'static {
    /// Starts recognizing the phrase from its `audio` while it is said, if
    /// the first stt route can.
    fn listen(&self, audio: mpsc::UnboundedReceiver<Arc<[i16]>>) -> Option<Live>;
    /// Answers `ogg`.
    fn answer(
        &self,
        ogg: Vec<u8>,
        player: Option<Player>,
        live: Option<Live>,
        speech: Speech,
    ) -> BoxFuture<'static, ()>;
    fn say(&self, text: String, speech: Speech) -> BoxFuture<'static, ()>;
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
    /// Turns the player down until the result is dropped.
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
}

/// A player at the volume the media player has, ducked or not, also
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
        self.brain.listen_live(audio, SAMPLE_RATE)
    }

    fn answer(
        &self,
        ogg: Vec<u8>,
        player: Option<Player>,
        live: Option<Live>,
        speech: Speech,
    ) -> BoxFuture<'static, ()> {
        let req = VoiceRequest {
            id: uuid::Uuid::new_v4().to_string(),
            audio: ogg,
            player,
        };
        let (brain, capture) = (self.brain.clone(), self.capture.clone());
        Box::pin(request::handle(brain, live, capture, req, speech))
    }

    fn say(&self, text: String, speech: Speech) -> BoxFuture<'static, ()> {
        Box::pin(request::say(self.brain.clone(), text, speech))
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

/// Plays a short sound at the speaker's volume, past the duck.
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

/// Answers each wake word from `spots`, rings and speaks the reminders
/// among `events`, until `spots` closes. Keeps `sounding.playing` set while the
/// player plays.
pub async fn run<M: Mouth>(
    mouth: Arc<M>,
    mut spots: mpsc::UnboundedReceiver<Spot>,
    mut events: broadcast::Receiver<Event>,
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
            event = events.recv() => match event {
                Ok(event) => {
                    player.follow(&event, Instant::now());
                    let now = player.now(Instant::now());
                    sounding.playing.store(now.is_some_and(|p| p.state == "playing"), Ordering::Relaxed);
                    match event {
                        Event::Done(Command::Stop, _) => {
                            if busy(&jobs) {
                                log(format_args!("own: stopped by the button"));
                            }
                            jobs.drain(..).for_each(|j| j.abort());
                        }
                        Event::Done(Command::Say(text), _) => {
                            jobs.push(tokio::spawn(say(mouth.clone(), sounding.clone(), text)));
                        }
                        Event::Ring { alarm } => {
                            jobs.push(tokio::spawn(ring_out(mouth.clone(), sounding.clone(), alarm)));
                        }
                        _ => {}
                    }
                }
                Err(broadcast::error::RecvError::Lagged(n)) => {
                    log(format_args!("own: {n} events missed"));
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
    let ogg = tokio::task::spawn_blocking(move || encode_ogg_opus(&pcm, SAMPLE_RATE, serial))
        .await
        .map_err(|e| e.to_string())
        .and_then(|r| r.map_err(|e| e.to_string()));
    let ogg = match ogg {
        Ok(ogg) => ogg,
        Err(err) => return log(format_args!("own: cannot encode the phrase: {err}")),
    };
    let _turn = sounding.speaking.lock().await;
    let (speech, heard) = mpsc::unbounded_channel();
    let (audio, played) = mpsc::unbounded_channel();
    tokio::join!(
        mouth.answer(ogg, player, live, speech),
        forward(heard, audio, ring.as_ref()),
        mouth.play(played)
    );
}

async fn say<M: Mouth>(mouth: Arc<M>, sounding: Arc<Sounding>, text: String) {
    let _turn = sounding.speaking.lock().await;
    let _duck = mouth.duck();
    let _ring = mouth.ring(Show::Speaking);
    let (speech, played) = mpsc::unbounded_channel();
    tokio::join!(mouth.say(text, speech), mouth.play(played));
}

/// Rings with the player turned down until the wake word cuts it off.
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

/// Passes on the speech; the ring turns to «speaking» as it starts.
async fn forward(
    mut speech: mpsc::UnboundedReceiver<Vec<u8>>,
    audio: mpsc::UnboundedSender<Vec<u8>>,
    ring: Option<&ring::Hold>,
) {
    while let Some(piece) = speech.recv().await {
        if let Some(ring) = ring {
            ring.speak();
        }
        let _ = audio.send(piece);
    }
}

/// The speaker's player as the commands left it.
#[derive(Default)]
struct Tracked {
    player: Option<Player>,
    since: Option<Instant>,
}

impl Tracked {
    fn follow(&mut self, event: &Event, now: Instant) {
        let state = match event {
            Event::Done(Command::Play(stream), _) => {
                self.player = Some(Player {
                    state: "playing",
                    stream_id: stream.id.clone(),
                    offset_ms: i64::try_from(stream.offset_ms).unwrap_or_default(),
                });
                self.since = Some(now);
                return;
            }
            Event::Done(Command::Resume, _) => {
                if let Some(p) = self.player.as_mut().filter(|p| p.state == "paused") {
                    p.state = "playing";
                    self.since = Some(now);
                }
                return;
            }
            Event::Done(Command::Pause, _) => "paused",
            Event::Done(Command::StopPlayer, _) => "stopped",
            // A stream that ended after another began says nothing.
            Event::Ended(id) if self.player.as_ref().is_some_and(|p| p.stream_id == *id) => {
                "finished"
            }
            _ => return,
        };
        self.player = self.now(now).map(|p| Player { state, ..p });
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
    use stationd_core::legacy::Heeding;
    use stationd_core::legacy::{By, Phrase, Stream};

    fn done(command: Command) -> Event {
        Event::Done(command, By::Skill)
    }

    fn play(id: &str, offset_ms: u64) -> Event {
        done(Command::Play(Stream::new(
            id,
            "http://x/a.mp3",
            "",
            offset_ms,
        )))
    }

    /// Records what it is asked; `hang` keeps the first playback going
    /// until it is dropped. Answers find the player turned down.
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
            let (ducker, master, _) = stationd_player::legacy::testing::ducker(82);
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

    impl Mouth for Fake {
        fn listen(&self, _: mpsc::UnboundedReceiver<Arc<[i16]>>) -> Option<Live> {
            None
        }

        fn answer(
            &self,
            ogg: Vec<u8>,
            player: Option<Player>,
            _: Option<Live>,
            speech: Speech,
        ) -> BoxFuture<'static, ()> {
            assert!(ogg.starts_with(b"OggS"));
            assert_eq!(self.master(), 18, "ducked while answering");
            assert_eq!(self.shown.borrow().1, Show::Thinking);
            let state = player.map_or("none", |p| p.state);
            self.seen.lock().unwrap().push(format!("answer, {state}"));
            let _ = speech.send(b"answer".to_vec());
            Box::pin(async {})
        }

        fn say(&self, text: String, speech: Speech) -> BoxFuture<'static, ()> {
            let _ = speech.send(text.into_bytes());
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
            verdict: None,
            button: false,
        }
    }

    #[tokio::test]
    async fn a_word_asr_did_not_hear_shows_nothing() {
        let mouth = Arc::new(Fake::default());
        let (spots, rx) = mpsc::unbounded_channel();
        let (_told, events) = broadcast::channel(4);
        let running = tokio::spawn(run(mouth.clone(), rx, events, Arc::default()));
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
        let (_told, events) = broadcast::channel(4);
        let running = tokio::spawn(run(mouth.clone(), rx, events, Arc::default()));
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
        let (_told, events) = broadcast::channel(4);
        let running = tokio::spawn(run(mouth.clone(), rx, events, Arc::default()));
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
        let (_told, events) = broadcast::channel(4);
        let running = tokio::spawn(run(mouth.clone(), rx, events, Arc::default()));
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
        let (_told, events) = broadcast::channel(4);
        let running = tokio::spawn(run(mouth.clone(), rx, events, Arc::default()));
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
        let (told, events) = broadcast::channel(4);
        let running = tokio::spawn(run(mouth.clone(), rx, events, Arc::default()));
        told.send(done(Command::Say("Напоминаю: чай".into())))
            .unwrap();
        told.send(play("s1", 0)).unwrap();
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
        let (told, events) = broadcast::channel(4);
        let running = tokio::spawn(run(mouth.clone(), rx, events, Arc::default()));
        told.send(Event::Ring { alarm: true }).unwrap();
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
        let (told, events) = broadcast::channel(4);
        let running = tokio::spawn(run(mouth.clone(), rx, events, Arc::default()));
        told.send(Event::Ring { alarm: false }).unwrap();
        until(|| !mouth.seen().is_empty()).await;
        told.send(done(Command::Stop)).unwrap();
        until(|| mouth.seen().len() >= 2 && mouth.master() == 82).await;
        assert_eq!(mouth.seen(), ["ring timer", "ring over"]);
        drop(spots);
        running.await.unwrap();
    }

    #[test]
    fn follows_the_player_through_its_commands() {
        let t0 = Instant::now();
        let mut tracked = Tracked::default();
        assert_eq!(tracked.now(t0), None);
        tracked.follow(&play("s1", 4_000), t0);
        let later = t0 + Duration::from_secs(10);
        let playing = tracked.now(later).unwrap();
        assert_eq!(
            (playing.state, playing.stream_id.as_str(), playing.offset_ms),
            ("playing", "s1", 14_000)
        );
        tracked.follow(&done(Command::Pause), later);
        let paused = tracked.now(later + Duration::from_secs(60)).unwrap();
        assert_eq!((paused.state, paused.offset_ms), ("paused", 14_000));
        tracked.follow(&done(Command::StopPlayer), later);
        assert_eq!(tracked.now(later).unwrap().state, "stopped");
    }

    #[test]
    fn only_the_stream_playing_can_end() {
        let t0 = Instant::now();
        let mut tracked = Tracked::default();
        tracked.follow(&play("s2", 0), t0);
        tracked.follow(&Event::Ended("s1".into()), t0);
        assert_eq!(tracked.now(t0).unwrap().state, "playing");
        tracked.follow(&Event::Ended("s2".into()), t0);
        assert_eq!(tracked.now(t0).unwrap().state, "finished");
    }

    #[test]
    fn a_resumed_stream_plays_on_from_where_it_was_paused() {
        let t0 = Instant::now();
        let at = |s| t0 + Duration::from_secs(s);
        let go_on = done(Command::Resume);
        let mut tracked = Tracked::default();
        tracked.follow(&go_on, t0);
        assert!(tracked.now(t0).is_none());
        tracked.follow(&play("s", 0), t0);
        tracked.follow(&done(Command::Pause), at(5));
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
