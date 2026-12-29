//! Keeps the cloud's streams and timers known while the pipeline answers:
//! it rings, speaks and drives the player, and the runtime only takes note.

use std::sync::Arc;

use tokio::sync::broadcast;

use super::execute::fire_callback;
use super::state::{SharedState, StackCallback};
use super::voice::{stream_ended, switch_track};
use stationd_core::legacy::{By, Command, Event};
use stationd_helpers::journal::log;

pub(super) async fn follow(shared: Arc<SharedState>, mut events: broadcast::Receiver<Event>) {
    loop {
        match events.recv().await {
            Ok(event) => note(&shared, &event).await,
            Err(broadcast::error::RecvError::Lagged(n)) => {
                log(format_args!("yandex: {n} events missed"));
            }
            Err(broadcast::error::RecvError::Closed) => return,
        }
    }
}

pub(super) async fn note(shared: &Arc<SharedState>, event: &Event) {
    match event {
        Event::Ring { .. } => shared.forget_gone_schedule_ids(),
        Event::Ended(id) => stream_ended(shared, id),
        // The runtime does the rest itself for its own commands.
        Event::Done(_, By::Cloud) => {}
        Event::Done(command, _) => {
            switch_track(shared, command).await;
            if let Some(callback) = stopped(shared, command) {
                fire_callback(shared, &callback).await;
            }
        }
    }
}

/// What to tell the cloud if `command` stops, pauses or replaces its stream.
pub(super) fn stopped(shared: &SharedState, command: &Command) -> Option<StackCallback> {
    let mut current = shared.current_player.lock().ok()?;
    match command {
        Command::StopPlayer => {
            let stopped = current.take()?;
            shared.set_pending_next(None);
            stopped.on_stopped
        }
        Command::Pause => {
            let playing = current.as_mut().filter(|p| p.started.is_some())?;
            playing.offset_ms = playing.position_ms();
            playing.started = None;
            playing.on_stopped.clone()
        }
        Command::Play(stream) => {
            if current.as_ref().is_some_and(|p| p.stream_id == stream.id) {
                return None;
            }
            let replaced = current.take()?;
            shared.set_pending_next(None);
            replaced.on_stopped
        }
        _ => None,
    }
}
