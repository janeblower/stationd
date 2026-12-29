//! What the assistant can do: folders with tools, their scripts and MCP servers.

mod args;
mod catalog;
mod connection;
mod dry;
mod fits;
mod folder;
mod home;
mod host;
mod manifest;
mod mcp;
mod rss;
mod rules;
mod script;
mod set;
mod skills;
#[cfg(any(test, feature = "testing"))]
pub mod testing;
#[cfg(test)]
mod tests;
mod values;
mod view;

pub use fits::Folders;
pub use rules::{Hit, Rule, RuleSpec};
pub use set::{Deps, Route, ToolSet};
pub use skills::{CheckAsk, Choice, FileError, Files, OptionsAsk, Origin, Skills, TryAsk};
pub use values::{Values, ha_access};
