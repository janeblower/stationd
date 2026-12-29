//! The LEDs, the clock, the buttons and the time.

mod buttons;
mod clock;
mod leds;
mod pad;
mod pattern;
mod screen;
mod time;

pub use buttons::{Act, Buttons};
pub use clock::Clock;
pub use leds::{Flash, Hold, Leds, Show};
pub use time::keep_time;

use stationd_helpers::journal::log;

/// Runs `task` on a thread of its own. A write to the LEDs waits for their
/// I2C, 3 to 15 ms: on the shared runtime that held up the player, and a busy
/// runtime froze the lights.
fn spawn(name: &str, task: impl Future<Output = ()> + Send + 'static) {
    let run = move || match tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
    {
        Ok(runtime) => runtime.block_on(task),
        Err(err) => log(format_args!("runtime of a thread: {err}")),
    };
    let spawned = std::thread::Builder::new().name(name.into()).spawn(run);
    if let Err(err) = spawned {
        log(format_args!("{name}: {err}"));
    }
}
