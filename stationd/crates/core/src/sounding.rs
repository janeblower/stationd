use std::sync::atomic::{AtomicBool, Ordering};

use tokio::sync::Mutex;

/// What stationd itself makes heard: its wake word may come back from
/// the speaker.
#[derive(Default)]
pub struct Sounding {
    pub playing: AtomicBool,
    /// Held while an answer, a reminder or a ring is heard; a reminder
    /// waits for the answer before it, and the other way round.
    pub speaking: Mutex<()>,
    pub ringing: AtomicBool,
    /// From the wake word to the end of its answer.
    pub answering: AtomicBool,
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
