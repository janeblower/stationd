//! Keeps the cloud's streams and timers known while the pipeline answers:
//! it rings, speaks and drives the player, and the runtime only takes note.

use std::sync::Arc;

use prost_types::value::Kind;
use tokio::sync::broadcast;

use super::execute::fire_callback;
use super::state::{ActivePlayer, OWN_PUSH, SharedState, StackCallback};
use super::voice::{stream_ended, switch_track};
use crate::device::{played_id, rings_alarm, stream_field};
use crate::journal::log;
use crate::proto::Directive;

pub(super) async fn follow(
    shared: Arc<SharedState>,
    mut pushes: broadcast::Receiver<Vec<Directive>>,
) {
    loop {
        match pushes.recv().await {
            Ok(directives) => {
                for d in &directives {
                    note(&shared, d).await;
                }
            }
            Err(broadcast::error::RecvError::Lagged(n)) => {
                log(format_args!("yandex: {n} pushes missed"));
            }
            Err(broadcast::error::RecvError::Closed) => return,
        }
    }
}

pub(super) async fn note(shared: &Arc<SharedState>, d: &Directive) {
    if rings_alarm(d).is_some() {
        shared.forget_gone_schedule_ids();
    }
    if let Some(id) = played_id(d) {
        stream_ended(shared, id);
    }
    switch_track(shared, d).await;
    if let Some(callback) = stopped(shared, d) {
        fire_callback(shared, &callback).await;
    }
}

/// What to tell the cloud if `d` stops, pauses or replaces its stream; the
/// runtime does that itself for its own directives.
fn stopped(shared: &SharedState, d: &Directive) -> Option<StackCallback> {
    if d.analytics_type == OWN_PUSH {
        return None;
    }
    let mut current = shared.current_player.lock().ok()?;
    match d.name.as_str() {
        "audio_stop" => {
            let stopped = current.take()?;
            shared.set_pending_next(None);
            stopped.on_stopped
        }
        "player_pause" => {
            let playing = current.as_mut().filter(|p| p.started.is_some())?;
            playing.offset_ms = playing.position_ms();
            playing.started = None;
            playing.on_stopped.clone()
        }
        "audio_play" => {
            let same = |p: &mut ActivePlayer| matches!(stream_field(d, "id"), Some(Kind::StringValue(id)) if *id == p.stream_id);
            if current.as_mut().is_some_and(same) {
                return None;
            }
            let replaced = current.take()?;
            shared.set_pending_next(None);
            replaced.on_stopped
        }
        _ => None,
    }
}
