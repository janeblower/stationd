//! What the code not rewritten yet still says; it goes with that code.

pub mod device;
pub mod profile;
pub mod schedule;
mod sounding;
mod speaker;
mod spot;
#[cfg(any(test, feature = "testing"))]
pub mod testing;

pub use crate::category::Category;
pub use crate::error::ProviderError;
pub use crate::mic::{Cut, KEEP, Mic};
pub use sounding::{Heeding, Sounding};
pub use speaker::{By, Command, Event, NOISES, Speaker, Stream};
pub use spot::{End, Phrase, Spot};

pub const SAMPLE_RATE: u32 = crate::MIC_RATE;
