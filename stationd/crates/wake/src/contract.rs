#![allow(dead_code, unused_variables)]

use std::path::Path;
use std::sync::Arc;

use futures_util::future::BoxFuture;
use stationd_core::{Blocks, Mic, Sounding, Spot, Word};
use tokio::sync::{mpsc, watch};

#[derive(Debug)]
pub enum Heard {
    Spot(Spot),
    /// Without the wake word, while [`Sounding::heeding`] names something.
    Word(Word),
}

/// The words another recognizer hears in the audio around a wake word; an
/// error is «nobody could tell», which counts as a yes.
pub type Check = Arc<dyn Fn(Blocks) -> BoxFuture<'static, Result<String, String>> + Send + Sync>;

/// Listens for ever. `words` are the wake words of the config; each message of
/// `listen` starts a phrase without a wake word, as the button does. `dir`
/// holds `wake-verify/`. Must run inside a tokio runtime.
pub fn start(
    dir: &Path,
    words: watch::Receiver<Vec<String>>,
    mic: Mic,
    s: watch::Receiver<Sounding>,
    mic_off: watch::Receiver<bool>,
    listen: mpsc::UnboundedReceiver<()>,
    check: Check,
) -> mpsc::UnboundedReceiver<Heard> {
    todo!()
}
