//! The wake word, its check, the command words and the end of a phrase. The
//! spotters are the speaker's own (`spotter_models`), read from it and never
//! shipped.

use std::path::Path;
use std::sync::Arc;

use futures_util::future::BoxFuture;
use stationd_core::{Blocks, Mic, Sounding, Spot, Word};
use stationd_helpers::journal::log;
use tokio::sync::{mpsc, watch};

mod check;
mod eou;
mod fbank;
mod listen;
mod model;
mod nnet;
mod spotter;
#[cfg(test)]
mod testing;
mod verify;

use listen::{Ears, Listener};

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
/// holds `wake-verify/`. Must run inside a tokio runtime. Gives what is heard
/// and those of `words` that have no working model.
pub fn start(
    dir: &Path,
    words: watch::Receiver<Vec<String>>,
    mic: Mic,
    s: watch::Receiver<Sounding>,
    mic_off: watch::Receiver<bool>,
    mut listen: mpsc::UnboundedReceiver<()>,
    check: Check,
) -> (mpsc::UnboundedReceiver<Heard>, watch::Receiver<Vec<String>>) {
    let (out, heard) = mpsc::unbounded_channel();
    let (failed, deaf) = watch::channel(Vec::new());
    let live = mic.live();
    let listener = Arc::new(Listener {
        mic,
        sounding: s,
        mic_off,
        check,
        out,
    });
    let button = listener.clone();
    tokio::spawn(async move {
        while listen.recv().await.is_some() {
            button.take(None);
        }
    });
    let (dir, runtime) = (dir.to_owned(), tokio::runtime::Handle::current());
    let spotters = move || {
        let _context = runtime.enter();
        Ears::run(listener, &dir, words, live, &failed);
    };
    if let Err(err) = std::thread::Builder::new()
        .name("wake".into())
        .spawn(spotters)
    {
        log(format_args!("wake: {err}"));
    }
    (heard, deaf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_speaker_without_models_still_hears_the_button() {
        let mic = Mic::new();
        let words = watch::channel(vec!["nonexistent".to_owned()]).1;
        let sounding = watch::channel(Sounding::default()).1;
        let mic_off = watch::channel(false).1;
        let (button, listen) = mpsc::unbounded_channel();
        let check = testing::hears(Ok(""));
        let dir = Path::new("nowhere");
        let (mut heard, mut deaf) =
            start(dir, words, mic.clone(), sounding, mic_off, listen, check);
        let nonexistent = |words: &Vec<String>| *words == ["nonexistent"];
        deaf.wait_for(nonexistent).await.unwrap();
        mic.push(&[1000; 512]);
        button.send(()).unwrap();
        let spot = heard.recv().await;
        assert!(matches!(spot, Some(Heard::Spot(_))), "{spot:?}");
    }
}
