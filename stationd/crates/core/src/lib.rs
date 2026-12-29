//! What the parts of stationd say to each other.

mod category;
pub mod device;
mod error;
mod mic;
pub mod profile;
pub mod schedule;
mod sounding;
mod speaker;
mod spot;
#[cfg(any(test, feature = "testing"))]
pub mod testing;

pub use category::Category;
pub use error::ProviderError;
pub use mic::{Cut, KEEP, Mic, SAMPLE_RATE};
pub use sounding::{Heeding, Sounding};
pub use speaker::{By, Command, Event, NOISES, Speaker, Stream};
pub use spot::{End, Phrase, Spot};
