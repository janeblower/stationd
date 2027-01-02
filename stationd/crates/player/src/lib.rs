//! All sound: speech, cues, media, the volume and Bluetooth.

mod aplay;
mod bluetooth;
mod cue;
mod decode;
mod fetch;
mod hls;
mod noise;
mod output;
mod player;
mod shape;
mod volume;

pub use bluetooth::{Bluetooth, BtStatus};
pub use cue::Cue;
pub use output::{Output, Playing};
#[cfg(any(test, feature = "testing"))]
pub use output::{Played, Sound, recorder};
pub use player::Player;
pub use volume::{Duck, Level, Volume};
