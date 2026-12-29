//! What knows nothing of speakers: the log, files, HTTP, audio and text.

use std::sync::{Mutex, MutexGuard, PoisonError};

pub mod audio;
pub mod child;
pub mod dsp;
pub mod fs;
pub mod gate;
pub mod http;
pub mod http_server;
pub mod journal;
pub mod json;
pub mod legacy;
pub mod sysload;
#[cfg(any(test, feature = "testing"))]
pub mod testing;
pub mod text;
pub mod web;

/// A panic of another holder leaves the data as usable as it was.
pub fn lock<T: ?Sized>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}
