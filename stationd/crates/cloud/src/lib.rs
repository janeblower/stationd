//! Alice without Yandex's programs.

pub mod glagol;
pub mod keymaster;
pub mod legacy;
pub mod mdns;
pub mod proto;
#[cfg(any(test, feature = "testing"))]
pub mod testing;
