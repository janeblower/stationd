//! What the assistant can do: tool packages, their scripts and MCP servers.

mod contract;
pub mod legacy;
pub mod mcp;
pub mod rss;
mod rules;
#[cfg(any(test, feature = "testing"))]
pub mod testing;

pub use contract::*;
pub use rules::{Hit, Rule, RuleSpec};
