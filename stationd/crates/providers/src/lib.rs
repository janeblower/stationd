//! Other people's models: chat, hearing and voices.

mod account;
mod api;
mod chat;
mod decide;
mod engines;
pub mod fallback;
pub mod gemini_live;
mod home_assistant;
mod local;
mod models;
mod presets;
mod settings;
mod speech;
mod status;
#[cfg(any(test, feature = "testing"))]
pub mod testing;
mod types;
mod vosk;
mod wyoming;

pub use engines::Engines;
pub use gemini_live::{
    LiveAuth, LiveEndpoint, LiveEvent, LiveFunctionCall, LiveSetup, LiveSink, LiveStream,
    LiveToolResult,
};
pub use local::Local;
pub use models::{AskError, ListAsk, Model, ModelList};
pub use presets::{Account, Decisions, Need, PRESETS, Preset, Proto, preset};
pub use settings::*;
pub use status::{ProviderStatus, RouteState, describe};
pub use types::*;
