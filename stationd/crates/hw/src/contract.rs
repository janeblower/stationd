#![allow(dead_code, unused_variables)]

use std::path::Path;
use std::sync::Arc;

use jiff::tz::TimeZone;
use stationd_core::{Profile, Sounding};
use tokio::sync::{mpsc, watch};

/// What a person did with the buttons.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Act {
    Volume(i8),
    /// A swipe began on a volume key: back to the level before it.
    VolumeBack,
    Action,
    Next,
    Previous,
    /// The action button held for the setup network.
    SetupHeld,
    MicOff(bool),
}

pub struct Buttons {
    acts: mpsc::UnboundedSender<Act>,
    mic_off: watch::Sender<bool>,
}

impl Buttons {
    /// Off a speaker nothing is ever pressed.
    pub fn start(
        p: &'static Profile,
        s: watch::Receiver<Sounding>,
    ) -> (Self, mpsc::UnboundedReceiver<Act>) {
        let (acts, pressed) = mpsc::unbounded_channel();
        let mic_off = watch::channel(false).0;
        (Self { acts, mic_off }, pressed)
    }

    /// Whether the microphones are switched off.
    pub fn mic_off(&self) -> watch::Receiver<bool> {
        self.mic_off.subscribe()
    }

    /// The child lock: no button acts but the microphones' own. It outlives a
    /// restart.
    pub fn block(&self, on: bool) {}
}

/// A lasting light.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Show {
    Listening,
    Thinking,
    Speaking,
    Ringing,
    /// The setup network is up.
    Setup,
    /// Joining a Wi-Fi network.
    Connecting,
    BluetoothPairing,
    BluetoothConnected,
    BluetoothPlaying,
    /// Unread notifications of the cloud.
    NotificationAvailable,
    NotificationPassive,
}

/// Shown once over whatever is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flash {
    /// 0–10; the clock shows it too.
    Volume(u8),
    Mute,
    Unmute,
    /// The wake word heard, then no phrase.
    Cancel,
    Error,
    PlayerContinue,
    PlayerPause,
    PlayerNext,
    PlayerPrev,
}

pub struct Leds(());

/// Keeps a [`Show`] lit; of several the newest is seen, and dropped it gives
/// way to the one before.
#[must_use = "dropped, the light goes out"]
pub struct Hold(Arc<Leds>);

impl Leds {
    /// `color` is the color of the speaker's body.
    pub fn start(p: &'static Profile, color: Option<&str>) -> Arc<Self> {
        Arc::new(Self(()))
    }

    pub fn show(self: &Arc<Self>, s: Show) -> Hold {
        Hold(self.clone())
    }

    pub fn flash(&self, f: Flash) {}

    pub fn mic_off(&self, on: bool) {}

    /// Alice Pro has lights of its own.
    pub fn pro(&self, on: bool) {}

    pub fn color(&self, c: Option<&str>) {}
}

/// The segment clock. It follows `leds` for a ring and for the brightness.
pub struct Clock(());

impl Clock {
    /// `None` on a speaker without a clock.
    pub fn start(p: &'static Profile, tz: TimeZone, leds: &Leds) -> Option<Self> {
        None
    }

    pub fn set_tz(&self, tz: TimeZone) {}

    /// Shows `n` for two seconds.
    pub fn number(&self, n: u32) {}

    /// While there is a password: `SEt`, then its digits four at a time.
    pub fn setup(&self, password: Option<String>) {}
}

/// For ever: sets the clock from an HTTP `Date` when NTP is dead, and keeps
/// the file the clock starts from after a reboot.
pub async fn keep_time(dir: &Path) {
    todo!()
}
