//! The panel: its page and its HTTP API.

mod api;
mod auth;
mod models;
mod server;
mod tls;

pub use server::start;
