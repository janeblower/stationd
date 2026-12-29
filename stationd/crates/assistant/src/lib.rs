//! From a phrase to its answer.

pub mod config;
mod contract;
pub mod dialog;
mod home;
pub mod legacy;
pub mod sentences;
#[cfg(any(test, feature = "testing"))]
pub mod testing;
mod turns;

pub use config::{Chains, Config, Edit, EditError, Who, chains};
pub use contract::{Assistant, CHECK_PHRASE, Parts, start};
pub use home::{Fix, Problem, Severity};
pub use turns::{Answerer, Outcome, Step, StepStage, Tokens, Turn, Turns};
