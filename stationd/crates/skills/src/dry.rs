//! A speaker for trials: it tells what would be done and does nothing.

use std::sync::{Arc, Mutex};

use jiff::tz::TimeZone;
use stationd_core::{By, Command, Done, Now, PlayerEvent, Schedule, Speaker, State};
use stationd_helpers::lock;
use tokio::sync::{broadcast, watch};

use crate::script::note;

pub struct Dry {
    real: Arc<dyn Speaker>,
    schedule: Schedule,
    state: Mutex<State>,
}

impl Dry {
    pub fn new(real: Arc<dyn Speaker>, tz: TimeZone) -> Self {
        Self {
            state: Mutex::new(real.state()),
            schedule: Schedule::load(None, tz),
            real,
        }
    }
}

impl Speaker for Dry {
    fn run(&self, command: Command, by: By) -> Result<Done, String> {
        note(&format!("на колонке не выполнено: {command:?}"));
        let mut state = lock(&self.state);
        match &command {
            Command::Volume(level) => {
                state.volume = *level;
                return Ok(Done::Level(*level));
            }
            Command::Play(stream) => {
                state.now = Some(Now {
                    id: stream.id.clone(),
                    title: stream.title.clone(),
                    subtitle: stream.subtitle.clone(),
                    by,
                    playing: true,
                    position_ms: stream.offset_ms,
                    duration_ms: stream.duration_ms,
                    seekable: false,
                });
            }
            Command::StopPlayer => state.now = None,
            _ => {}
        }
        let playing = state.now.as_ref().filter(|n| n.playing);
        let done = self.schedule.act(&command, playing.map(|n| n.id.as_str()));
        done.unwrap_or(Ok(Done::Nothing))
    }

    fn state(&self) -> State {
        State {
            entries: self.schedule.list(),
            ..lock(&self.state).clone()
        }
    }

    fn events(&self) -> broadcast::Receiver<PlayerEvent> {
        self.real.events()
    }

    fn changed(&self) -> watch::Receiver<u64> {
        self.real.changed()
    }
}
