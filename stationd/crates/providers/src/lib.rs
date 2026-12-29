//! Other people's models: chat, hearing and voices.

mod contract;
pub mod fallback;
pub mod legacy;
mod presets;
mod settings;
#[cfg(any(test, feature = "testing"))]
pub mod testing;
mod types;

pub use contract::*;
pub use presets::{Need, PRESETS, Preset, Proto, preset};
pub use settings::*;
pub use types::*;
