//! What the tests of the other crates stand on.

use std::sync::{Arc, Mutex};

use crate::schedule::Schedule;
use crate::{By, Command, Speaker};

/// Keeps the commands instead of carrying them out.
pub struct Recorder {
    pub schedule: Arc<Schedule>,
    commands: Mutex<Vec<Command>>,
}

impl Recorder {
    pub fn new() -> Arc<Self> {
        let schedule = Schedule::load(None, jiff::tz::TimeZone::UTC).unwrap();
        Arc::new(Self {
            schedule: Arc::new(schedule),
            commands: Mutex::default(),
        })
    }

    /// The commands since the last call.
    pub fn sent(&self) -> Vec<Command> {
        std::mem::take(&mut *self.commands.lock().unwrap())
    }
}

impl Speaker for Recorder {
    fn run(&self, command: Command, _: By) -> Result<(), String> {
        self.schedule.follow(&command);
        self.commands.lock().unwrap().push(command);
        Ok(())
    }
}
