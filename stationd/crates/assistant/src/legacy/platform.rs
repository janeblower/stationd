//! The volume as it is shown and heard, and the words heard without the wake
//! word.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use stationd_core::legacy::{By, Command, Heeding, Sounding, Speaker};
use stationd_helpers::journal::log;
use stationd_hw::legacy::ring::{Flash, Ring};
use stationd_player::legacy::{playback, volume};
use tokio::sync::mpsc;

const VOLUME_STEP: i8 = 1;

/// A volume change shown on `ring` and the clock, and heard at the new
/// volume, as maind's.
pub fn volume_cue(ring: Arc<Ring>, clock: mpsc::UnboundedSender<u32>) -> volume::Cue {
    let rt = tokio::runtime::Handle::current();
    // A held button does not pile its sounds up.
    let chiming = Arc::new(AtomicBool::new(false));
    Box::new(move |level| {
        ring.flash(Flash::Volume(level));
        // maind shows level 4 as 40; a clock turned off takes none.
        let _ = clock.send(u32::from(level) * 10);
        if chiming.swap(true, Ordering::SeqCst) {
            return;
        }
        let chiming = chiming.clone();
        rt.spawn(async move {
            playback::play_stock(playback::VOLUME).await;
            chiming.store(false, Ordering::SeqCst);
        });
    })
}

const NO_NEXT_TRACK: &str = "Следующего трека нет";

/// «стоп» ends a ring, as the action button does; over the player it
/// pauses, as «Алиса, стоп» does, so that «продолжи» can resume it.
/// Nothing comes after a station or a track: «дальше» says so rather
/// than leave the word unanswered.
fn command(word: &str, heeding: Heeding) -> Option<Command> {
    Some(match (heeding, word) {
        (Heeding::Ring, "стоп" | "хватит") => Command::Stop,
        (Heeding::Player, "стоп" | "хватит" | "пауза") => Command::Pause,
        (Heeding::Player, "тише") => Command::VolumeStep(-VOLUME_STEP),
        (Heeding::Player, "громче") => Command::VolumeStep(VOLUME_STEP),
        (Heeding::Player, "дальше" | "следующий") => {
            Command::Say(NO_NEXT_TRACK.into())
        }
        _ => return None,
    })
}

/// Carries out the words of `platform.commands`, heard without the wake
/// word over a ring or the player.
pub async fn obey(
    mut words: mpsc::UnboundedReceiver<String>,
    sounding: Arc<Sounding>,
    speaker: Arc<dyn Speaker>,
) {
    while let Some(word) = words.recv().await {
        let Some(heeding) = sounding.heeding() else {
            continue;
        };
        log(format_args!("commands: «{word}» over {heeding:?}"));
        if let Some(command) = command(&word, heeding) {
            let _ = speaker.run(command, By::Button);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_words_stop_the_ring_and_steer_the_player() {
        assert_eq!(command("стоп", Heeding::Ring), Some(Command::Stop));
        assert_eq!(command("хватит", Heeding::Ring), Some(Command::Stop));
        assert_eq!(command("тише", Heeding::Ring), None);
        for word in ["стоп", "хватит", "пауза"] {
            assert_eq!(command(word, Heeding::Player), Some(Command::Pause));
        }
        let step = |delta| Some(Command::VolumeStep(delta));
        assert_eq!(command("тише", Heeding::Player), step(-1));
        assert_eq!(command("громче", Heeding::Player), step(1));
        let no_next = Some(Command::Say(NO_NEXT_TRACK.into()));
        assert_eq!(command("дальше", Heeding::Player), no_next);
        assert_eq!(command("следующий", Heeding::Player), no_next);
        assert_eq!(command("дальше", Heeding::Ring), None);
    }
}
