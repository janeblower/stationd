//! A volume control in memory.

use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

use crate::legacy::duck::{Ducker, Mixer};

/// A Master control in memory; `Arc` so the test still sees it.
#[derive(Clone)]
pub struct Fake(pub Arc<AtomicU8>);

impl Mixer for Fake {
    fn get(&self) -> io::Result<u8> {
        Ok(self.0.load(Ordering::SeqCst))
    }

    fn set(&self, value: u8) -> io::Result<()> {
        self.0.store(value, Ordering::SeqCst);
        Ok(())
    }
}

pub fn ducker(value: u8) -> (Arc<Ducker>, Arc<AtomicU8>, PathBuf) {
    let master = Arc::new(AtomicU8::new(value));
    let left = std::env::temp_dir().join(format!("stationd-duck-{}", uuid::Uuid::new_v4()));
    let ducker = Arc::new(Ducker::new(Box::new(Fake(master.clone())), &left));
    (ducker, master, left)
}
