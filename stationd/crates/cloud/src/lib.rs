//! Alice without Yandex's programs.

mod contract;
pub mod glagol;
pub mod keymaster;
pub mod legacy;
pub mod mdns;
pub mod proto;
#[cfg(any(test, feature = "testing"))]
pub mod testing;

pub use contract::*;
