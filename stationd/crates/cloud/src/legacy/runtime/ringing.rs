//! Reminders, and ringing timers and alarms.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use tokio::sync::mpsc;

use super::sound::{play_stock_cue, play_stream};
use super::state::SharedState;
use super::turn::{run_server_action, run_text_turn};
use super::{AbortOnDrop, AnsweringGuard, RingingGuard};
use stationd_helpers::journal::log;
use stationd_hw::legacy::ring::Show;
use stationd_player::legacy::playback;
use stationd_player::legacy::ring_gain::ring_gain_max;

const RING_FOR: Duration = Duration::from_secs(10 * 60);

/// Says a reminder through the cloud, else in stationd's own voice, else
/// rings: it must not pass unnoticed.
pub(super) async fn remind(shared: Arc<SharedState>, text: String) {
    if !shared.is_dnd_active() {
        play_stock_cue(&shared.deps.ducker, playback::NOTIFICATION).await;
    }
    if run_text_turn(&shared, &format!("повтори: {text}")).await {
        return;
    }
    log(format_args!("yandex reminder: not said by the cloud"));
    match (shared.deps.voice)(text).await {
        Ok(speech) => {
            let _answering = AnsweringGuard::new(shared.deps.sounding.clone());
            let _duck = shared.deps.ducker.hold();
            let _ring = shared.deps.ring.show(shared.show_speaking());
            let (audio, played) = mpsc::unbounded_channel();
            let _ = audio.send(speech);
            drop(audio);
            play_stream(shared.deps.ducker.clone(), played, None).await;
        }
        Err(err) => {
            log(format_args!("yandex reminder: ringing, tts failed: {err}"));
            start_ring(&shared, false).await;
        }
    }
}

pub(super) async fn start_ring(shared: &Arc<SharedState>, is_alarm: bool) {
    let _ = shared.stop_ring().await;
    let ring = tokio::spawn(ring_out(shared.clone(), is_alarm));
    *shared.ring_task.lock().await = Some(AbortOnDrop(ring));
}

/// Rings a local timer or alarm until stopped by button, command word, or timeout.
/// For alarms with a configured custom media `ServerAction`, triggers the cloud
/// melody first and falls back to stock `timer.opus` if playback is not confirmed
/// within 8 s (`alarmSoundFallbackMediaNotConfirmed`).
async fn ring_out(shared: Arc<SharedState>, is_alarm: bool) {
    shared.ringing_is_alarm.store(is_alarm, Ordering::Relaxed);
    let _ringing = RingingGuard::new(shared.deps.sounding.clone());
    let _ring = shared.deps.ring.show(Show::Ringing);
    let what = if is_alarm { "an alarm" } else { "a timer" };
    log(format_args!("yandex ring: ringing {what}"));

    if is_alarm
        && let Some(cb) = shared
            .alarm_sound_action
            .lock()
            .ok()
            .and_then(|g| g.clone())
    {
        log(format_args!(
            "yandex ring: starting custom alarm melody {}",
            cb.name
        ));
        let s = shared.clone();
        tokio::spawn(run_server_action(s, cb.name, cb.payload));
        let confirm_deadline = tokio::time::Instant::now() + Duration::from_secs(8);
        while tokio::time::Instant::now() < confirm_deadline {
            if shared.deps.sounding.playing.load(Ordering::Relaxed) {
                log(format_args!("yandex ring: custom alarm melody confirmed"));
                let _ = tokio::time::timeout(RING_FOR, async {
                    while shared.deps.sounding.playing.load(Ordering::Relaxed) {
                        tokio::time::sleep(Duration::from_secs(1)).await;
                    }
                })
                .await;
                return;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        log(format_args!(
            "yandex ring: custom alarm melody not confirmed, falling back to stock sound"
        ));
    }

    let _duck = shared.deps.ducker.hold();
    let Some(sound) = playback::ring_sound() else {
        log(format_args!("yandex ring: no ring sound"));
        return;
    };
    let max_level = shared.alarm_max_level.load(Ordering::Relaxed);
    let gain = ring_gain_max(shared.deps.ducker.clone(), is_alarm, max_level);
    let play = async move {
        let mut player = match playback::Player::spawn(Some(gain)) {
            Ok(p) => p,
            Err(err) => return log(format_args!("yandex ring: player: {err}")),
        };
        loop {
            if let Err(err) = player.pcm(sound).await {
                return log(format_args!("yandex ring: pcm: {err}"));
            }
        }
    };
    if tokio::time::timeout(RING_FOR, play).await.is_err() {
        log(format_args!("yandex ring: {what} rang unanswered"));
    }
}
