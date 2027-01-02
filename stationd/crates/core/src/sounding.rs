/// What the speaker is busy with, told by the conductor.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Phase {
    #[default]
    Idle,
    Listening,
    Thinking,
    Speaking,
    Ringing {
        alarm: bool,
    },
}

/// Travels in one `watch` channel.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Sounding {
    pub phase: Phase,
    /// The player plays.
    pub playing: bool,
}

/// What a command word acts on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Heeding {
    Ring,
    Speech,
    Player,
}

impl Sounding {
    /// Sounding, or a phrase is being heard or answered: the wake word may be
    /// the speaker's own voice.
    pub fn busy(&self) -> bool {
        self.playing || self.phase != Phase::Idle
    }

    /// What command words work on without the wake word: a ring, a spoken
    /// answer, or the player with nothing said over it.
    pub fn heeding(&self) -> Option<Heeding> {
        match self.phase {
            Phase::Ringing { .. } => Some(Heeding::Ring),
            Phase::Speaking => Some(Heeding::Speech),
            Phase::Idle if self.playing => Some(Heeding::Player),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_words_work_on_a_ring_speech_and_music() {
        let at = |phase, playing| Sounding { phase, playing };
        let ring = Phase::Ringing { alarm: false };
        assert_eq!(at(ring, true).heeding(), Some(Heeding::Ring));
        assert_eq!(at(Phase::Idle, true).heeding(), Some(Heeding::Player));
        assert_eq!(at(Phase::Speaking, true).heeding(), Some(Heeding::Speech));
        assert_eq!(at(Phase::Listening, true).heeding(), None);
        assert_eq!(at(Phase::Idle, false).heeding(), None);
        assert!(!at(Phase::Idle, false).busy());
        assert!(at(Phase::Idle, true).busy() && at(Phase::Listening, false).busy());
    }
}
