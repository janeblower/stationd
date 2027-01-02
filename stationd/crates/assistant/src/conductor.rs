//! One thing sounds at a time. A wake word cuts what is heard now, never what
//! waits: a queued alarm rings after the turn.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use stationd_core::{By, Command, Heeding, Mic, Phase, PlayerEvent, Speaker, Stream, What, Word};
use stationd_helpers::journal::log;
use stationd_player::{Cue, Level, Player};
use stationd_wake::Heard;
use tokio::sync::{broadcast, mpsc};
use tokio::task::JoinHandle;
use tokio::time::{Instant, timeout, timeout_at};

use crate::brain::Brain;
use crate::clips::NO_NETWORK;
use crate::station::{NO_NEXT, Notice, Order, Station};
use crate::turn;

/// A ring nobody stops ends by itself after this long.
const RING_FOR: Duration = Duration::from_secs(10 * 60);
/// The stock `minimumReminderUserVolume`: a reminder is heard on a speaker
/// turned down, too.
const REMINDER_LEVEL: u8 = 7;
/// The melody of the cloud has this long to begin.
const MELODY_WITHIN: Duration = Duration::from_secs(8);

pub(crate) struct Conductor {
    brain: Arc<Brain>,
    station: Arc<Station>,
    mic: Mic,
    heard: mpsc::UnboundedReceiver<Heard>,
    orders: mpsc::UnboundedReceiver<Order>,
    /// Starts a phrase without a wake word.
    listen: mpsc::UnboundedSender<()>,
    waiting: VecDeque<Notice>,
    job: Option<Job>,
}

struct Job {
    kind: Kind,
    /// Gives whether to listen again.
    task: JoinHandle<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Turn,
    /// A ring or something said unasked.
    Notice,
}

#[derive(Debug, PartialEq)]
enum Act {
    /// Ends what is heard now, if anything.
    Cut,
    Listen,
    /// Pauses the player.
    Pause,
    Start,
    Queue,
    Nothing,
}

/// What an order does while `job` runs.
fn act(order: &Order, job: Option<Kind>, playing: bool) -> Act {
    match (order, job) {
        // A turn asks for no stop of itself: it means the ring before it.
        (Order::Stop(By::Cloud | By::Skill), Some(Kind::Turn)) => Act::Nothing,
        (Order::Button | Order::Stop(_), Some(_)) => Act::Cut,
        (Order::Button, None) if playing => Act::Pause,
        (Order::Button, None) => Act::Listen,
        (Order::Stop(_), None) => Act::Nothing,
        (Order::Notice(_), Some(_)) => Act::Queue,
        (Order::Notice(_), None) => Act::Start,
    }
}

/// A word heard without the wake word. «Стоп» over the player pauses, so that
/// «продолжи» can go on.
fn command(word: Word, over: Heeding) -> Option<Command> {
    Some(match (over, word) {
        (Heeding::Ring | Heeding::Speech, Word::Stop) => Command::Stop,
        (Heeding::Ring | Heeding::Speech, _) => return None,
        (Heeding::Player, Word::Stop | Word::Pause) => Command::Pause,
        (Heeding::Player, Word::Quieter) => Command::VolumeStep(-1),
        (Heeding::Player, Word::Louder) => Command::VolumeStep(1),
        (Heeding::Player, Word::Next) => Command::Next,
        (Heeding::Player, Word::Previous) => Command::Previous,
    })
}

impl Conductor {
    pub fn new(
        brain: Arc<Brain>,
        station: Arc<Station>,
        mic: Mic,
        heard: mpsc::UnboundedReceiver<Heard>,
        orders: mpsc::UnboundedReceiver<Order>,
        listen: mpsc::UnboundedSender<()>,
    ) -> Self {
        Self {
            brain,
            station,
            mic,
            heard,
            orders,
            listen,
            waiting: VecDeque::new(),
            job: None,
        }
    }

    /// Until nothing is heard any more.
    pub async fn run(mut self) {
        loop {
            tokio::select! {
                heard = self.heard.recv() => match heard {
                    Some(Heard::Spot(spot)) => {
                        self.cut("the wake word").await;
                        let turn = turn::run(
                            self.brain.clone(),
                            self.station.clone(),
                            self.mic.clone(),
                            spot,
                        );
                        self.start(Kind::Turn, turn);
                    }
                    Some(Heard::Word(word)) => self.obey(word),
                    None => return self.cut("the end").await,
                },
                Some(order) = self.orders.recv() => self.take(order).await,
                again = over(&mut self.job) => self.ended(again),
            }
        }
    }

    async fn take(&mut self, order: Order) {
        let playing = self.station.sounding().borrow().playing;
        match act(&order, self.job.as_ref().map(|j| j.kind), playing) {
            Act::Cut => {
                self.cut("the user").await;
                self.next();
            }
            Act::Listen => self.listen(),
            Act::Pause => {
                let _ = self.station.run(Command::Pause, By::Button);
            }
            Act::Start | Act::Queue => {
                if let Order::Notice(notice) = order {
                    self.waiting.push_back(notice);
                    self.tell_due();
                }
                if self.job.is_none() {
                    self.next();
                }
            }
            Act::Nothing => {}
        }
    }

    fn obey(&mut self, word: Word) {
        let Some(over) = self.station.sounding().borrow().heeding() else {
            return;
        };
        log(format_args!("«{word:?}» over {over:?}"));
        let Some(command) = command(word, over) else {
            return;
        };
        if let Err(err) = self.station.run(command, By::Button)
            && err == NO_NEXT
        {
            // Rather than leave the word unanswered.
            let _ = self.station.run(Command::Say(err), By::Button);
        }
    }

    fn listen(&self) {
        if !self.station.mic_off() {
            let _ = self.listen.send(());
        }
    }

    fn start(&mut self, kind: Kind, job: impl Future<Output = bool> + Send + 'static) {
        let task = tokio::spawn(job);
        self.job = Some(Job { kind, task });
    }

    /// Waits for the job to be gone, so that its lights and sounds are too.
    async fn cut(&mut self, by: &str) {
        if let Some(job) = self.job.take() {
            log(format_args!("{:?} cut off by {by}", job.kind));
            job.task.abort();
            let _ = job.task.await;
        }
        self.station.phase(Phase::Idle);
    }

    fn ended(&mut self, listen_again: bool) {
        self.job = None;
        self.station.phase(Phase::Idle);
        if !self.next() && listen_again {
            self.listen();
        }
    }

    /// A live conversation is too long for an alarm to wait for.
    fn tell_due(&self) {
        let due = |notice: &Notice| matches!(notice, Notice::Ring { .. } | Notice::Remind(_));
        let due = self.waiting.iter().any(due);
        self.station.due.send_replace(due);
    }

    /// Starts what waits longest.
    fn next(&mut self) -> bool {
        let Some(notice) = self.waiting.pop_front() else {
            return false;
        };
        self.tell_due();
        let job = tell(self.brain.clone(), self.station.clone(), notice);
        self.start(Kind::Notice, job);
        true
    }
}

async fn over(job: &mut Option<Job>) -> bool {
    match job {
        Some(job) => (&mut job.task).await.unwrap_or_else(|err| {
            log(format_args!("a turn failed: {err}"));
            false
        }),
        None => std::future::pending().await,
    }
}

async fn tell(b: Arc<Brain>, st: Arc<Station>, notice: Notice) -> bool {
    if !matches!(notice, Notice::Ring { .. }) {
        // Before its first sound, too, a wake word is checked before it cuts.
        st.phase(Phase::Speaking);
    }
    match notice {
        Notice::Say(text) => {
            turn::say(&b, &st, &text).await;
        }
        Notice::Remind(text) => {
            let level = Level::Fixed(st.volume.now().0.max(REMINDER_LEVEL));
            st.output.cue(Cue::Notification, level).wait().await;
            if !turn::say(&b, &st, &text).await {
                ring(&b, &st, false).await;
            }
        }
        Notice::Setup => {
            if !turn::say(&b, &st, NO_NETWORK).await {
                let level = Level::User { percent: 100 };
                st.output.cue(Cue::NoInternet, level).wait().await;
            }
        }
        Notice::Ring { alarm } => ring(&b, &st, alarm).await,
    }
    false
}

async fn ring(b: &Brain, st: &Station, alarm: bool) {
    let what = if alarm { "an alarm" } else { "a timer" };
    log(format_args!("ringing {what}"));
    st.phase(Phase::Ringing { alarm });
    let _light = st.leds.show(stationd_hw::Show::Ringing);
    let ringing = async {
        // The melody plays at the user's volume.
        if !alarm || silent(st) || !melody(b, st).await {
            sound(st, alarm).await;
        }
    };
    if timeout(RING_FOR, ringing).await.is_err() {
        log(format_args!("{what} rang unanswered"));
    }
}

fn silent(st: &Station) -> bool {
    matches!(st.volume.now(), (0, _) | (_, true))
}

async fn sound(st: &Station, alarm: bool) {
    let _duck = st.volume.duck();
    let level = match alarm {
        true => Level::Rising {
            max: st.alarm_level(),
        },
        // Of a speaker turned down, too, a ring makes itself heard.
        false => Level::User { percent: 100 },
    };
    st.output.cue(Cue::Ring, level).wait().await;
}

/// Stops the melody, however the ring ends.
struct Melody<'a> {
    player: &'a Player,
    id: String,
}

impl Drop for Melody<'_> {
    fn drop(&mut self) {
        if self.player.now().is_some_and(|n| n.id == self.id) {
            self.player.stop();
        }
    }
}

/// Plays the music chosen for alarms in the app; false when there is none or it
/// does not begin in time.
async fn melody(b: &Brain, st: &Station) -> bool {
    let by = Instant::now() + MELODY_WITHIN;
    let Ok(Some(stream)) = timeout_at(by, b.cloud.alarm_melody()).await else {
        return false;
    };
    let Stream { id, .. } = stream.clone();
    let mut events = st.player.events();
    if let Err(err) = st.player.play(stream, By::Cloud) {
        log(format_args!("alarm melody: {err}"));
        return false;
    }
    let playing = Melody {
        player: &st.player,
        id,
    };
    let started = timeout_at(by, told(&mut events, &playing.id)).await;
    if !matches!(started, Ok(Some(What::Started))) {
        log(format_args!("alarm melody: it did not begin"));
        return false;
    }
    !ran_out(&mut events, &playing.id).await
}

/// Waits for the melody `id` to be over; true when it was not stopped and no
/// next track follows it.
async fn ran_out(events: &mut broadcast::Receiver<PlayerEvent>, id: &str) -> bool {
    loop {
        match told(events, id).await {
            Some(What::Started) => {}
            Some(What::Ended | What::Failed(_)) => break,
            _ => return false,
        }
    }
    let next = async {
        loop {
            match events.recv().await {
                Ok(event) if event.what == What::Started => return,
                Err(broadcast::error::RecvError::Closed) => return,
                _ => {}
            }
        }
    };
    timeout(MELODY_WITHIN, next).await.is_err()
}

/// What the player tells next of the stream `id`.
async fn told(events: &mut broadcast::Receiver<PlayerEvent>, id: &str) -> Option<What> {
    loop {
        match events.recv().await {
            Ok(event) if event.id == id => return Some(event.what),
            Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
            Err(broadcast::error::RecvError::Closed) => return None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{Fakes, phrase, station};
    use crate::turns::Outcome;
    use futures_util::FutureExt;
    use serde_json::json;
    use stationd_core::{Block, End, Phrase, Spot};
    use stationd_helpers::lock;
    use stationd_player::{Played, Sound};
    use std::sync::Mutex;
    use tokio::sync::oneshot;

    #[test]
    fn the_table() {
        let (turn, notice) = (Some(Kind::Turn), Some(Kind::Notice));
        let ring = Order::Notice(Notice::Ring { alarm: true });
        let button = Order::Button;
        let stop = Order::Stop;
        for (order, job, playing, does) in [
            (&button, None, false, Act::Listen),
            (&button, None, true, Act::Pause),
            (&button, turn, true, Act::Cut),
            (&button, notice, false, Act::Cut),
            (&stop(By::Panel), None, true, Act::Nothing),
            (&stop(By::Button), turn, false, Act::Cut),
            (&stop(By::Cloud), turn, false, Act::Nothing),
            (&stop(By::Cloud), notice, false, Act::Cut),
            (&ring, None, true, Act::Start),
            (&ring, turn, false, Act::Queue),
            (&ring, notice, false, Act::Queue),
        ] {
            assert_eq!(
                act(order, job, playing),
                does,
                "{order:?} {job:?} {playing}"
            );
        }
    }

    #[test]
    fn command_words_stop_the_ring_and_steer_the_player() {
        assert_eq!(command(Word::Stop, Heeding::Ring), Some(Command::Stop));
        assert_eq!(command(Word::Quieter, Heeding::Ring), None);
        assert_eq!(command(Word::Stop, Heeding::Speech), Some(Command::Stop));
        assert_eq!(command(Word::Next, Heeding::Speech), None);
        for word in [Word::Stop, Word::Pause] {
            assert_eq!(command(word, Heeding::Player), Some(Command::Pause));
        }
        let step = command(Word::Quieter, Heeding::Player);
        assert_eq!(step, Some(Command::VolumeStep(-1)));
        assert_eq!(command(Word::Next, Heeding::Player), Some(Command::Next));
        assert_eq!(
            command(Word::Previous, Heeding::Player),
            Some(Command::Previous)
        );
    }

    struct Rig {
        brain: Arc<Brain>,
        station: Arc<Station>,
        played: Arc<Mutex<Vec<Played>>>,
        heard: mpsc::UnboundedSender<Heard>,
        listens: mpsc::UnboundedReceiver<()>,
        _fakes: Fakes,
    }

    /// A phrase being said.
    struct Saying {
        over: oneshot::Sender<Result<Phrase, String>>,
        _audio: mpsc::UnboundedSender<Block>,
    }

    impl Saying {
        fn end(self, end: End) {
            self.over.send(Ok(phrase(&[], end))).unwrap();
        }
    }

    impl Rig {
        async fn new(mut fakes: Fakes) -> Self {
            let brain = fakes.brain().await;
            let (station, played, orders) = station(&fakes.dir);
            let station = Arc::new(station);
            let (heard, spots) = mpsc::unbounded_channel();
            let (listen, listens) = mpsc::unbounded_channel();
            let conductor = Conductor::new(
                brain.clone(),
                station.clone(),
                Mic::new(),
                spots,
                orders,
                listen,
            );
            tokio::spawn(conductor.run());
            Self {
                brain,
                station,
                played,
                heard,
                listens,
                _fakes: fakes,
            }
        }

        fn wake(&self) -> Saying {
            let (over, phrase) = oneshot::channel();
            let (_audio, audio) = mpsc::unbounded_channel();
            let spot = Spot {
                word: Some("alisa".into()),
                before: Vec::new(),
                audio,
                phrase,
                verdict: oneshot::channel().1,
                server_eou: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            };
            self.heard.send(Heard::Spot(spot)).unwrap();
            Saying { over, _audio }
        }

        async fn until(&self, phase: Phase) {
            let mut sounding = self.station.sounding();
            let reached = sounding.wait_for(|s| s.phase == phase);
            let reached = timeout(Duration::from_secs(5), reached).await;
            assert!(reached.is_ok(), "never {phase:?}");
        }

        fn rings(&self) -> Vec<Played> {
            let mut played = lock(&self.played).clone();
            played.retain(|p| p.sound == Sound::Cue(Cue::Ring));
            played
        }
    }

    fn whole() -> Fakes {
        Fakes::new("conductor", json!({}))
    }

    const ALARM: Phase = Phase::Ringing { alarm: true };

    #[tokio::test]
    async fn an_alarm_due_during_a_turn_rings_after_it_whatever_cuts_the_turn() {
        let rig = Rig::new(whole()).await;
        let _first = rig.wake();
        rig.until(Phase::Listening).await;
        let ring = Order::Notice(Notice::Ring { alarm: true });
        rig.station.order(ring);
        let second = rig.wake();
        tokio::task::yield_now().await;
        rig.until(Phase::Listening).await;
        assert!(rig.rings().is_empty() && *rig.station.due.borrow());
        second.end(End::NoSpeech);
        rig.until(ALARM).await;
        assert!(!*rig.station.due.borrow());
        tokio::task::yield_now().await;
        assert_eq!(rig.rings()[0].level, Level::Rising { max: 7 });

        rig.station.run(Command::Stop, By::Button).unwrap();
        rig.until(Phase::Idle).await;
        assert!(!rig.rings()[0].whole, "cut off");
        let turns = rig.brain.turns.page(5, None).0;
        let outcomes: Vec<Outcome> = turns.iter().map(|t| t.outcome).collect();
        assert_eq!(outcomes, [Outcome::Dropped, Outcome::Cancelled]);
    }

    #[tokio::test]
    async fn the_wake_word_ends_a_ring_and_the_button_a_turn() {
        let mut rig = Rig::new(whole()).await;
        rig.station
            .order(Order::Notice(Notice::Ring { alarm: false }));
        rig.until(Phase::Ringing { alarm: false }).await;
        let _saying = rig.wake();
        rig.until(Phase::Listening).await;
        rig.station.order(Order::Button);
        rig.until(Phase::Idle).await;
        assert!(rig.listens.try_recv().is_err(), "it only stopped");
        rig.station.order(Order::Button);
        assert_eq!(rig.listens.recv().await, Some(()));
    }

    #[tokio::test]
    async fn a_question_back_is_listened_to() {
        use stationd_cloud::testing::Said;
        let mut fakes = whole();
        fakes.cloud.turns = [vec![Said::Done { listen_again: true }]].into();
        let mut rig = Rig::new(fakes).await;
        rig.wake().end(End::Silence);
        assert_eq!(rig.listens.recv().await, Some(()));
    }

    #[tokio::test]
    async fn a_reminder_nobody_can_say_rings() {
        let mut fakes = whole();
        fakes.cloud.speak = [Err(stationd_core::ProviderError::Timeout)].into();
        let rig = Rig::new(fakes).await;
        let text = "Напоминаю: плита".to_owned();
        rig.station.order(Order::Notice(Notice::Remind(text)));
        rig.until(Phase::Ringing { alarm: false }).await;
        let first = lock(&rig.played)[0].sound.clone();
        assert_eq!(first, Sound::Cue(Cue::Notification));
    }

    /// Else a false wake word cuts it before its first sound.
    #[tokio::test]
    async fn a_reminder_is_busy_from_its_beginning() {
        let rig = Rig::new(whole()).await;
        let notice = Notice::Remind("Напоминаю: плита".into());
        let told = tell(rig.brain.clone(), rig.station.clone(), notice);
        assert_eq!(told.now_or_never(), None);
        assert_eq!(rig.station.state().phase, Phase::Speaking);
    }

    #[tokio::test]
    async fn an_alarm_with_a_melody_is_heard_on_a_muted_speaker() {
        let mut fakes = whole();
        let source = stationd_core::Source::Noise(stationd_core::Noise::Rain);
        fakes.cloud.melody = Some(Stream::new("melody", source, ""));
        let rig = Rig::new(fakes).await;
        rig.station.volume.mute(true);
        rig.station
            .order(Order::Notice(Notice::Ring { alarm: true }));
        rig.until(ALARM).await;
        for _ in 0..100 {
            tokio::task::yield_now().await;
        }
        assert_eq!(rig.rings()[0].level, Level::Rising { max: 7 });
        assert!(rig.station.player.now().is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn a_melody_that_ran_out_is_told_from_one_that_was_stopped() {
        let (tx, _) = broadcast::channel(8);
        let over = async |events: &[(&str, What)]| {
            let mut rx = tx.subscribe();
            for (id, what) in events {
                let _ = tx.send(PlayerEvent {
                    id: (*id).into(),
                    by: By::Cloud,
                    what: what.clone(),
                });
            }
            ran_out(&mut rx, "melody").await
        };
        let (started, ended) = (("melody", What::Started), ("melody", What::Ended));
        assert!(over(&[("other", What::Stopped), started.clone(), ended.clone()]).await);
        assert!(over(&[("melody", What::Failed("404".into()))]).await);
        assert!(!over(&[started, ended, ("next", What::Started)]).await);
        assert!(!over(&[("melody", What::Stopped)]).await);
        assert!(!over(&[("melody", What::Paused)]).await);
    }
}
