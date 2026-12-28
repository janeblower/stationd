//! Commands from Glagol clients.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;

use tokio::sync::mpsc;

use super::AbortOnDrop;
use super::state::SharedState;
use super::turn::{run_server_action, run_text_turn};
use crate::journal::log;
use crate::platform::player::RewindMode;
use crate::ring::Flash;
use crate::yandex::glagol::GlagolCommand;

/// What a Glagol command asks the cloud for.
enum Asked {
    Text(String),
    Action {
        name: String,
        payload: Option<prost_types::Struct>,
    },
}

/// Asks the cloud one thing at a time beside the command loop, so that a stop
/// or a volume change does not wait for the answer.
struct Asker {
    queue: mpsc::UnboundedSender<Asked>,
    _task: AbortOnDrop,
}

impl Asker {
    pub(super) fn new(shared: Arc<SharedState>) -> Self {
        let (queue, mut asked) = mpsc::unbounded_channel();
        let task = tokio::spawn(async move {
            while let Some(asked) = asked.recv().await {
                match asked {
                    Asked::Text(text) => {
                        run_text_turn(&shared, &text).await;
                    }
                    Asked::Action { name, payload } => {
                        run_server_action(shared.clone(), name, payload).await;
                    }
                }
            }
        });
        Self {
            queue,
            _task: AbortOnDrop(task),
        }
    }

    pub(super) fn text(&self, text: impl Into<String>) {
        let _ = self.queue.send(Asked::Text(text.into()));
    }

    fn action(&self, name: String, payload: Option<prost_types::Struct>) {
        let _ = self.queue.send(Asked::Action { name, payload });
    }
}

pub(super) async fn glagol_command_loop(
    shared: Arc<SharedState>,
    mut cmds: mpsc::UnboundedReceiver<GlagolCommand>,
) {
    let mut asker = Asker::new(shared.clone());
    while let Some(cmd) = cmds.recv().await {
        match cmd {
            GlagolCommand::Ping => {}
            GlagolCommand::SendText(text) => {
                log(format_args!("glagol: sendText {text:?}"));
                asker.text(text);
            }
            GlagolCommand::SetVolume(vol) => {
                let level = (vol.clamp(0.0, 1.0) * 10.0).round() as u8;
                if let Err(err) = shared.deps.volume.set(level) {
                    log(format_args!("glagol: setVolume: {err:#}"));
                } else {
                    shared.update_volume_state(level);
                }
            }
            GlagolCommand::Stop => {
                asker = Asker::new(shared.clone());
                let _ = shared.stop_ring().await;
                let _ = shared
                    .deps
                    .player
                    .carry_out(&crate::device::audio_stop_directive());
                shared.set_current_player(None);
                shared.set_pending_next(None);
                shared.deps.sounding.playing.store(false, Ordering::Relaxed);
                shared.deps.ring.flash(Flash::PlayerPause);
                shared.set_alice_state("IDLE");
            }
            GlagolCommand::Play => {
                if matches!(shared.deps.player.resume(), Ok(true)) {
                    if let Ok(mut g) = shared.current_player.lock()
                        && let Some(p) = g.as_mut()
                    {
                        p.started = Some(Instant::now());
                    }
                    shared.deps.sounding.playing.store(true, Ordering::Relaxed);
                    shared.deps.ring.flash(Flash::PlayerContinue);
                    shared.set_alice_state("IDLE");
                } else {
                    asker.text("продолжи");
                }
            }
            GlagolCommand::Next => {
                if let Some(cb) = shared.take_pending_next() {
                    shared.deps.ring.flash(Flash::PlayerNext);
                    asker.action(cb.name, cb.payload);
                } else {
                    asker.text("следующий трек");
                }
            }
            GlagolCommand::Prev => {
                asker.text("предыдущий трек");
            }
            GlagolCommand::Rewind(pos_secs) => {
                let target_ms = (pos_secs.max(0.0) * 1000.0) as u64;
                if matches!(
                    shared.deps.player.rewind(RewindMode::Absolute, target_ms),
                    Ok(true)
                ) {
                    if let Ok(mut g) = shared.current_player.lock()
                        && let Some(p) = g.as_mut()
                    {
                        p.offset_ms = target_ms as i64;
                        p.started = Some(Instant::now());
                    }
                    shared.deps.sounding.playing.store(true, Ordering::Relaxed);
                    shared.deps.ring.flash(Flash::PlayerContinue);
                    shared.set_alice_state("IDLE");
                }
            }
            GlagolCommand::Repeat(mode) => {
                let phrase = match mode.to_ascii_lowercase().as_str() {
                    "one" => "повтори этот трек",
                    "all" => "включи повтор",
                    _ => "выключи повтор",
                };
                asker.text(phrase);
            }
            GlagolCommand::Shuffle(on) => {
                let phrase = if on {
                    "перемешай треки"
                } else {
                    "выключи перемешивание"
                };
                asker.text(phrase);
            }
            GlagolCommand::StopAlarm => {
                if shared.stop_ring().await {
                    log(format_args!("glagol: stopped ringing alarm/timer"));
                }
            }
            GlagolCommand::ServerAction { name, payload } => {
                let payload = payload.as_object().cloned().map(crate::device::json_struct);
                asker.action(name, payload);
            }
            GlagolCommand::UpdateState => {
                let state = shared.glagol_state.borrow().alice_state.clone();
                shared.set_alice_state(&state);
            }
        }
    }
}
