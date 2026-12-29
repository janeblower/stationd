//! What the parts of stationd say to each other.

use std::sync::Arc;

use tokio::sync::mpsc;

mod category;
mod error;
pub mod legacy;
mod mic;
pub mod profile;
pub mod schedule;
mod sounding;
mod speaker;
mod spot;
#[cfg(any(test, feature = "testing"))]
pub mod testing;

pub use category::Category;
pub use error::{ProviderError, Transcript};
pub use mic::{Cut, KEEP, Mic};
pub use profile::Profile;
pub use schedule::{Entry, Kind, Schedule};
pub use sounding::{Heeding, Phase, Sounding};
pub use speaker::{
    BtMedia, By, Command, Done, Noise, Now, PlayerEvent, Rewind, Source, Speaker, State, Stream,
    What,
};
pub use spot::{End, Phrase, Spot, Word};

/// Of the microphone and of everything the recognizers take.
pub const MIC_RATE: u32 = 16_000;

/// A piece of the microphone's stream, 16 kHz mono.
pub type Block = Arc<[i16]>;
pub type Blocks = mpsc::UnboundedReceiver<Block>;

/// Mono sound.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Pcm {
    pub rate: u32,
    pub samples: Vec<i16>,
}

pub type PcmTx = mpsc::UnboundedSender<Pcm>;
/// Closed, it is the end of the sound.
pub type PcmRx = mpsc::UnboundedReceiver<Pcm>;
