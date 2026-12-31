//! The microphones: raw frames of the microphones and of what the speaker
//! plays, turned into 16 kHz mono without the echo.

mod aec;
mod capture;
mod chain;
mod chebyshev;
mod health;
mod high_pass;
mod pcm;
mod presets;

use stationd_core::{Mic, Profile};
use stationd_helpers::journal::log;

/// Feeds the stream it returns from the microphones for good, on a thread of
/// its own, also while they are switched off.
pub fn start(p: &'static Profile) -> Mic {
    let mic = Mic::new();
    let fed = mic.clone();
    let thread = std::thread::Builder::new()
        .name("mic".into())
        .spawn(move || capture::run(&p.mic, &fed));
    if let Err(err) = thread {
        log(format_args!("capture: {err}"));
    }
    mic
}
