//! What the tests of the other crates stand on.

use std::sync::{Arc, Mutex};

use jiff::tz::TimeZone;
use stationd_helpers::lock;
use tokio::sync::{broadcast, watch};

use crate::{By, Command, Done, PlayerEvent, Profile, Schedule, Speaker, State};

/// A speaker that keeps the commands. Those about entries work on a schedule
/// of its own, volume commands answer with the level; nothing else changes
/// the state but [`Recorder::set`].
pub struct Recorder {
    pub schedule: Schedule,
    state: Mutex<State>,
    sent: Mutex<Vec<(Command, By)>>,
    events: broadcast::Sender<PlayerEvent>,
    changed: watch::Sender<u64>,
}

impl Recorder {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            schedule: Schedule::load(None, TimeZone::UTC),
            state: Mutex::default(),
            sent: Mutex::default(),
            events: broadcast::channel(64).0,
            changed: watch::channel(0).0,
        })
    }

    pub fn set(&self, change: impl FnOnce(&mut State)) {
        change(&mut lock(&self.state));
        self.changed.send_modify(|n| *n += 1);
    }

    /// The commands since the last call.
    pub fn sent(&self) -> Vec<(Command, By)> {
        std::mem::take(&mut lock(&self.sent))
    }

    /// Tells an event of the player, as a real one would.
    pub fn emit(&self, event: PlayerEvent) {
        let _ = self.events.send(event);
    }
}

impl Speaker for Recorder {
    fn run(&self, command: Command, by: By) -> Result<Done, String> {
        let state = self.state();
        let playing = state.now.filter(|n| n.playing).map(|n| n.id);
        let done = match (&command, self.schedule.act(&command, playing.as_deref())) {
            (_, Some(done)) => done?,
            (Command::Volume(level), None) => Done::Level(*level),
            (Command::VolumeStep(by), None) => {
                Done::Level(state.volume.saturating_add_signed(*by).min(10))
            }
            _ => Done::Nothing,
        };
        lock(&self.sent).push((command, by));
        Ok(done)
    }

    fn state(&self) -> State {
        State {
            entries: self.schedule.list(),
            ..lock(&self.state).clone()
        }
    }

    fn events(&self) -> broadcast::Receiver<PlayerEvent> {
        self.events.subscribe()
    }

    fn changed(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }
}

/// The profile of the model `id`, with nothing read from a speaker.
pub fn profile(id: &str) -> &'static Profile {
    Box::leak(Box::new(Profile::of(id)))
}
