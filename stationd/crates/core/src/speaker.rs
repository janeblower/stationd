//! What the parts of stationd tell the speaker to do, and what it tells
//! them back.

use tokio::sync::{broadcast, watch};

use crate::schedule::Entry;
use crate::sounding::Phase;

/// A stream for the speaker's player.
#[derive(Debug, Clone, PartialEq)]
pub struct Stream {
    pub id: String,
    pub source: Source,
    pub title: String,
    pub subtitle: String,
    pub offset_ms: u64,
    pub duration_ms: Option<u64>,
    pub speed: f64,
    /// Loudness normalisation.
    pub gain_db: f64,
}

impl Stream {
    /// At the usual speed and loudness, from the start.
    pub fn new(id: impl Into<String>, source: Source, title: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            source,
            title: title.into(),
            subtitle: String::new(),
            offset_ms: 0,
            duration_ms: None,
            speed: 1.0,
            gain_db: 0.0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    Url { url: String, hls: bool },
    Noise(Noise),
}

/// Generated sounds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Noise {
    White,
    Pink,
    Brown,
    Rain,
    Sea,
}

/// Who gave a command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum By {
    Skill,
    Cloud,
    Button,
    Panel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rewind {
    Forward(u64),
    Back(u64),
    To(u64),
}

/// What the phone that plays over Bluetooth is told.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BtMedia {
    Play,
    Pause,
    Next,
    Previous,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    /// 0–10; above the cap it moves the cap.
    Volume(u8),
    VolumeStep(i8),
    Mute(bool),
    /// Lowers a higher level, never raises one; an alarm ignores it.
    VolumeCap(Option<u8>),
    SmartVolume(bool),
    /// Replaces what plays; the same id with an offset goes on.
    Play(Stream),
    Pause,
    Resume,
    StopPlayer,
    Next,
    Previous,
    Rewind(Rewind),
    Speed(f64),
    Equalizer([f64; 5]),
    /// Behind what sounds now.
    Say(String),
    /// Ends the ring or the answer, not the player.
    Stop,
    AlarmLevel(u8),
    AddTimer {
        seconds: i64,
        title: String,
    },
    AddReminder {
        /// Local, `YYYY-MM-DDTHH:MM`.
        at: String,
        text: String,
    },
    /// Stops the stream that plays now, unless another one plays by then.
    AddStop {
        seconds: i64,
        title: String,
    },
    AddAlarm {
        /// Local, `HH:MM`.
        time: String,
        /// `YYYY-MM-DD`.
        date: Option<String>,
        /// 1 = Monday.
        days: Vec<u8>,
        title: String,
    },
    Cancel(u32),
    PauseEntry(u32, bool),
    ClearStop,
    /// Until told otherwise; `WhisperOnce` is for the answer being made.
    Whisper(bool),
    WhisperOnce,
    SpeechMode {
        percent: u8,
        whisper: bool,
    },
    /// An IANA name from the cloud, for a config that names none.
    TimeZone(String),
    ChildLock(bool),
    AlicePro(bool),
    Bluetooth(bool),
    BluetoothMedia(BtMedia),
    Notify {
        count: usize,
        loud: bool,
    },
}

/// What a command gave.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Done {
    Nothing,
    /// The volume after the command.
    Level(u8),
    /// The entry added, changed or cancelled.
    Entry(Entry),
}

pub trait Speaker: Send + Sync {
    /// May be called from any thread; waits for neither sound nor network.
    /// The error may be told to the user.
    fn run(&self, command: Command, by: By) -> Result<Done, String>;
    fn state(&self) -> State;
    fn events(&self) -> broadcast::Receiver<PlayerEvent>;
    /// Grows with every change of [`State`].
    fn changed(&self) -> watch::Receiver<u64>;
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct State {
    pub volume: u8,
    pub muted: bool,
    pub mic_off: bool,
    pub phase: Phase,
    pub now: Option<Now>,
    pub entries: Vec<Entry>,
    pub bluetooth: bool,
    pub whisper: bool,
}

/// What the player holds, playing or paused.
#[derive(Debug, Clone, PartialEq)]
pub struct Now {
    pub id: String,
    pub title: String,
    pub subtitle: String,
    pub by: By,
    pub playing: bool,
    pub position_ms: u64,
    pub duration_ms: Option<u64>,
    pub seekable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayerEvent {
    pub id: String,
    pub by: By,
    pub what: What,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum What {
    Started,
    Paused,
    Stopped,
    Ended,
    Failed(String),
    /// Only for a stream of the cloud, which knows what comes next.
    NextAsked,
    PreviousAsked,
}
