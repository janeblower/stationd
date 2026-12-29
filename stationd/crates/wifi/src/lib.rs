//! The one owner of the speaker's Wi-Fi: [`Wifi`] hands everything that
//! touches wlan0 to one task, which keeps the connection up, tries every
//! switch before saving it and runs the setup network.

mod ap;
mod change;
mod dhcp;
mod dns;
#[cfg(test)]
mod fake;
mod health;
mod portal;
mod region;
mod system;
mod task;
mod wifi;
mod wpa;

pub use change::Change;
pub use task::{Ask, Mode, State};
pub use wifi::Wifi;
pub use wpa::Seen;
