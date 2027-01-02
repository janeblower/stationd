//! From a phrase to its answer.

mod assistant;
mod brain;
mod clips;
mod conductor;
pub mod config;
mod corpus;
mod dialog;
mod hear;
mod home;
mod live_turn;
mod router;
mod sentences;
mod smart_volume;
mod speak;
mod station;
#[cfg(any(test, feature = "testing"))]
pub mod testing;
mod think;
mod tone;
mod trace;
mod turn;
mod turns;

pub use assistant::{Assistant, CHECK_PHRASE, Parts, start};
pub use config::{Chains, Config, Edit, EditError, Who, chains};
pub use home::{Fix, Problem, Severity};
pub use router::CHAT;
pub use turns::{Answerer, Outcome, Step, StepStage, Tokens, Turn, Turns};
