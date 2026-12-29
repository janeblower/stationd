//! What the parts of stationd tell the speaker to do, and what it tells
//! them back.

/// A stream for the speaker's player.
#[derive(Debug, Clone, PartialEq)]
pub struct Stream {
    pub id: String,
    pub url: String,
    pub hls: bool,
    pub title: String,
    pub offset_ms: u64,
    pub speed: f64,
    /// Loudness normalisation.
    pub gain_db: f64,
}

impl Stream {
    pub fn new(id: &str, url: &str, title: &str, offset_ms: u64) -> Self {
        Self {
            id: id.to_owned(),
            url: url.to_owned(),
            hls: url.contains(".m3u8"),
            title: title.to_owned(),
            offset_ms,
            speed: 1.0,
            gain_db: 0.0,
        }
    }
}

/// Generated sounds: path name and what the user calls it.
pub const NOISES: [(&str, &str); 5] = [
    ("rain", "дождь"),
    ("sea", "море"),
    ("white", "белый шум"),
    ("pink", "розовый шум"),
    ("brown", "коричневый шум"),
];

/// Who gave a command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum By {
    Skill,
    Cloud,
    Button,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    /// 0–10.
    Volume(u8),
    VolumeStep(i8),
    Mute(bool),
    /// Replaces what plays; the same id with an offset goes on.
    Play(Stream),
    Pause,
    Resume,
    StopPlayer,
    Next,
    Previous,
    Say(String),
    /// Ends the ring or the answer, not the player.
    Stop,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// A command that did not fail.
    Done(Command, By),
    /// A timer or an alarm is due.
    Ring { alarm: bool },
    /// The player came to the end of the stream with this id, or lost it.
    Ended(String),
}

pub trait Speaker: Send + Sync {
    /// May be called from any thread; waits for neither sound nor network.
    /// The error may be told to the user.
    fn run(&self, command: Command, by: By) -> Result<(), String>;
}
