//! Carries out the cloud's directives.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;

use jiff::Timestamp;
use prost_types::value::Kind;

use super::AbortOnDrop;
use super::cloud::fit_5_bands;
use super::sound::play_stock_cue;
use super::state::{ActivePlayer, SharedState, StackCallback};
use super::turn::run_server_action;
use crate::device::stream_field;
use crate::journal::log;
use crate::platform::player::RewindMode;
use crate::playback;
use crate::proto::{Directive, activation_day::Day};
use crate::ring::{Flash, Show};
use crate::schedule::Kind as ScheduleKind;
use crate::yandex::directives::{DirectiveAction, run_sequence};

const SNOOZE_SECS: i64 = 5 * 60;

pub(super) async fn execute_directives(
    shared: &Arc<SharedState>,
    directives: &[Directive],
    tts_task: Option<AbortOnDrop>,
) {
    let tts_slot = Arc::new(tokio::sync::Mutex::new(tts_task));
    let shared_for_exec = shared.clone();
    run_sequence(
        directives,
        move || {
            let tts_slot = tts_slot.clone();
            Box::pin(async move {
                if let Some(task) = tts_slot.lock().await.take() {
                    task.wait().await;
                }
            })
        },
        move |action| {
            let shared = shared_for_exec.clone();
            Box::pin(async move {
                execute_one(&shared, action).await;
            })
        },
    )
    .await;
}

async fn execute_one(shared: &Arc<SharedState>, action: DirectiveAction) {
    match action {
        DirectiveAction::TtsPlaceholder => {}
        DirectiveAction::VolumeSet(level) => {
            if let Err(err) = shared.deps.volume.set(level) {
                log(format_args!("yandex directive volume set: {err:#}"));
            } else {
                shared.update_volume_state(level);
            }
        }
        DirectiveAction::VolumeDelta(delta) => match shared.deps.volume.step(delta) {
            Ok(level) => shared.update_volume_state(level),
            Err(err) => log(format_args!("yandex directive volume step: {err:#}")),
        },
        DirectiveAction::VolumeMute(muted) => {
            if let Err(err) = shared.deps.volume.mute(muted) {
                log(format_args!("yandex directive mute: {err:#}"));
            }
        }
        DirectiveAction::AudioPlay { directive } => {
            let stream_id = stream_field(&directive, "id")
                .and_then(|k| match k {
                    Kind::StringValue(s) => Some(s.clone()),
                    _ => None,
                })
                .unwrap_or_default();
            let offset_ms = stream_field(&directive, "offset_ms")
                .and_then(|k| match k {
                    Kind::NumberValue(n) => Some(*n as i64),
                    _ => None,
                })
                .unwrap_or_default();
            let (title, subtitle, duration_ms) = extract_audio_metadata(&directive);
            let started_cb = extract_audio_callback(&directive, "on_started");
            let stopped_cb = extract_audio_callback(&directive, "on_stopped");
            let next_cb = extract_audio_callback(&directive, "on_finished");
            if let Some(Err(err)) = shared.deps.player.carry_out(&directive) {
                log(format_args!("yandex directive audio_play: {err:#}"));
                if let Some(cb) = extract_audio_callback(&directive, "on_failed") {
                    fire_callback(shared, &cb).await;
                }
            } else {
                shared.set_current_player(Some(ActivePlayer {
                    stream_id,
                    title,
                    subtitle,
                    duration_ms,
                    started: Some(Instant::now()),
                    offset_ms,
                    on_stopped: stopped_cb,
                }));
                if next_cb.is_some() {
                    shared.set_pending_next(next_cb);
                }
                shared.deps.sounding.playing.store(true, Ordering::Relaxed);
                shared.deps.ring.flash(Flash::PlayerContinue);
                shared.set_alice_state("IDLE");
                if let Some(cb) = started_cb {
                    fire_callback(shared, &cb).await;
                }
            }
        }
        DirectiveAction::AudioStop => {
            let _ = shared
                .deps
                .player
                .carry_out(&crate::device::audio_stop_directive());
            let prev = shared.current_player.lock().ok().and_then(|mut g| g.take());
            shared.set_pending_next(None);
            shared.deps.sounding.playing.store(false, Ordering::Relaxed);
            shared.deps.ring.flash(Flash::PlayerPause);
            shared.set_alice_state("IDLE");
            if let Some(cb) = prev.and_then(|p| p.on_stopped) {
                fire_callback(shared, &cb).await;
            }
        }
        DirectiveAction::PlayerPause => {
            let pause_dir = crate::device::player_pause_directives()
                .into_iter()
                .next()
                .unwrap_or_else(crate::device::audio_stop_directive);
            let _ = shared.deps.player.carry_out(&pause_dir);
            let mut stop_cb = None;
            if let Ok(mut g) = shared.current_player.lock()
                && let Some(p) = g.as_mut()
            {
                p.offset_ms = p.position_ms();
                p.started = None;
                stop_cb = p.on_stopped.clone();
            }
            shared.deps.sounding.playing.store(false, Ordering::Relaxed);
            shared.deps.ring.flash(Flash::PlayerPause);
            shared.set_alice_state("IDLE");
            if let Some(cb) = stop_cb {
                fire_callback(shared, &cb).await;
            }
        }
        DirectiveAction::PlayerContinue => {
            if matches!(shared.deps.player.resume(), Ok(true)) {
                if let Ok(mut g) = shared.current_player.lock()
                    && let Some(p) = g.as_mut()
                {
                    p.started = Some(Instant::now());
                }
                shared.deps.sounding.playing.store(true, Ordering::Relaxed);
                shared.set_alice_state("IDLE");
            }
            shared.deps.ring.flash(Flash::PlayerContinue);
        }
        DirectiveAction::PlayerNext => {
            shared.deps.ring.flash(Flash::PlayerNext);
            if let Some(cb) = shared.take_pending_next() {
                let s = shared.clone();
                tokio::spawn(run_server_action(s, cb.name, cb.payload));
            }
        }
        DirectiveAction::PlayerPrevious => {
            // Stock maind: "Making rewind instead of prev track" when past 5s.
            if shared
                .deps
                .player
                .position_ms()
                .is_some_and(|ms| ms >= 5_000)
                && matches!(shared.deps.player.rewind(RewindMode::Absolute, 0), Ok(true))
            {
                if let Ok(mut g) = shared.current_player.lock()
                    && let Some(p) = g.as_mut()
                {
                    p.offset_ms = 0;
                    p.started = Some(Instant::now());
                }
                shared.deps.sounding.playing.store(true, Ordering::Relaxed);
                shared.deps.ring.flash(Flash::PlayerPrev);
                shared.set_alice_state("IDLE");
                log(format_args!(
                    "yandex player prev: making rewind instead of prev track"
                ));
            } else {
                shared.deps.ring.flash(Flash::PlayerPrev);
            }
        }
        DirectiveAction::PlayerRewind { mode, amount_ms } => {
            if matches!(shared.deps.player.rewind(mode, amount_ms), Ok(true)) {
                if let Ok(mut g) = shared.current_player.lock()
                    && let Some(p) = g.as_mut()
                {
                    let cur = p.position_ms().max(0) as u64;
                    let target = match mode {
                        RewindMode::Forward => cur.saturating_add(amount_ms),
                        RewindMode::Backward => cur.saturating_sub(amount_ms),
                        RewindMode::Absolute => amount_ms,
                    };
                    p.offset_ms = target as i64;
                    p.started = Some(Instant::now());
                }
                shared.deps.sounding.playing.store(true, Ordering::Relaxed);
                shared.deps.ring.flash(Flash::PlayerContinue);
                shared.set_alice_state("IDLE");
            }
        }
        DirectiveAction::PlaybackSpeed(speed) => {
            shared.deps.player.set_speed(speed);
            log(format_args!("yandex player speed: {speed:.2}x"));
        }
        DirectiveAction::PlayerRepeat(mode) => {
            if let Ok(mut g) = shared.repeat_mode.lock() {
                *g = mode.clone();
            }
            log(format_args!("yandex player repeat: {mode}"));
        }
        DirectiveAction::PlayerShuffle(on) => {
            shared.shuffle.store(on, Ordering::Relaxed);
            log(format_args!("yandex player shuffle: {on}"));
        }
        DirectiveAction::PlayerLike(liked) => {
            shared.deps.ring.flash(Flash::PlayerContinue);
            log(format_args!("yandex player like: {liked}"));
        }
        DirectiveAction::PlayerDislike(disliked) => {
            shared.deps.ring.flash(Flash::PlayerNext);
            log(format_args!("yandex player dislike: {disliked}"));
        }
        DirectiveAction::EqualizerFixed(gains) => {
            let bands = fit_5_bands(&gains);
            shared.deps.player.set_equalizer(bands, 0.0);
            log(format_args!("yandex directive equalizer: {bands:?}"));
        }
        DirectiveAction::ClearQueue => {
            shared.set_pending_next(None);
        }
        DirectiveAction::StackEngineGetNext(payload) => {
            shared.set_pending_next(Some(StackCallback {
                name: "@@mm_stack_engine_get_next".into(),
                payload,
            }));
        }
        DirectiveAction::ServerAction { name, payload } => {
            if name == "reminders_on_shoot_semantic_frame" && !shared.is_dnd_active() {
                play_stock_cue(&shared.deps.ducker, playback::NOTIFICATION).await;
            }
            log(format_args!("yandex server_action: {name}"));
            let s = shared.clone();
            tokio::spawn(run_server_action(s, name, payload));
        }
        DirectiveAction::BluetoothSet(on) => {
            let alias = shared.identity.device_name.clone();
            if let Err(err) = shared
                .bluetooth(move |bt| bt.set_powered(on, Some(&alias)))
                .await
            {
                log(format_args!("yandex directive bluetooth({on}): {err:#}"));
            } else {
                shared.bt_powered.store(on, Ordering::Relaxed);
                if on {
                    let _ = shared.bluetooth(|bt| bt.set_pairing(true, 180)).await;
                    let devices = shared.bluetooth(|bt| bt.connected_devices()).await;
                    let show = if devices.unwrap_or_default().is_empty() {
                        Show::BluetoothPairing
                    } else {
                        Show::BluetoothPlaying
                    };
                    *shared.bt_ring_hold.lock().await = Some(shared.deps.ring.show(show));
                    play_stock_cue(&shared.deps.ducker, playback::BT_ON_JINGLE).await;
                    play_stock_cue(&shared.deps.ducker, playback::BT_ON).await;
                } else {
                    let _ = shared.bluetooth(|bt| bt.set_pairing(false, 0)).await;
                    *shared.bt_ring_hold.lock().await = None;
                    play_stock_cue(&shared.deps.ducker, playback::BT_OFF_JINGLE).await;
                    play_stock_cue(&shared.deps.ducker, playback::BT_OFF).await;
                }
            }
        }
        DirectiveAction::BluetoothMedia(action) => {
            match shared.bluetooth(move |bt| bt.avrcp_active(action)).await {
                Ok(true) => {
                    let flash = match action {
                        "Pause" => Flash::PlayerPause,
                        "Next" => Flash::PlayerNext,
                        "Previous" => Flash::PlayerPrev,
                        _ => Flash::PlayerContinue,
                    };
                    shared.deps.ring.flash(flash);
                }
                Ok(false) => log(format_args!("yandex bt {action}: no connected device")),
                Err(err) => log(format_args!("yandex bt {action}: {err:#}")),
            }
        }
        DirectiveAction::TimerSet(ts) => {
            let Some(t) = ts.timer else {
                log(format_args!("yandex timer_set: empty timer"));
                return;
            };
            let secs = i64::from(if t.remaining > 0 {
                t.remaining
            } else {
                t.duration
            })
            .max(1);
            match shared
                .deps
                .schedule
                .add_timer(Timestamp::now(), secs, &t.title)
            {
                Ok(entry) => {
                    shared.map_schedule_id(t.timer_id.clone(), entry.id);
                    log(format_args!(
                        "yandex timer set: id={} local={} secs={secs} title={:?}",
                        t.timer_id, entry.id, t.title
                    ));
                }
                Err(err) => log(format_args!("yandex timer set: {err:#}")),
            }
        }
        DirectiveAction::TimerCancel(id) => {
            let _ = shared.stop_ring().await;
            if let Some(local_id) = shared.resolve_schedule_id(&id, ScheduleKind::Timer) {
                match shared.deps.schedule.cancel(local_id) {
                    Ok(_) => {
                        shared.unmap_schedule_id(local_id);
                        log(format_args!(
                            "yandex timer cancelled: id={id} local={local_id}"
                        ));
                    }
                    Err(err) => log(format_args!("yandex timer cancel: {err:#}")),
                }
            }
        }
        DirectiveAction::TimerPause(id) => {
            if let Some(local_id) = shared.resolve_schedule_id(&id, ScheduleKind::Timer) {
                if let Err(err) = shared.deps.schedule.pause(Timestamp::now(), local_id, true) {
                    log(format_args!("yandex timer pause: {err:#}"));
                } else {
                    log(format_args!(
                        "yandex timer paused: id={id} local={local_id}"
                    ));
                }
            }
        }
        DirectiveAction::TimerResume(id) => {
            if let Some(local_id) = shared.resolve_schedule_id(&id, ScheduleKind::Timer) {
                if let Err(err) = shared
                    .deps
                    .schedule
                    .pause(Timestamp::now(), local_id, false)
                {
                    log(format_args!("yandex timer resume: {err:#}"));
                } else {
                    log(format_args!(
                        "yandex timer resumed: id={id} local={local_id}"
                    ));
                }
            }
        }
        DirectiveAction::AlarmAdd(add) => {
            let Some(alarm) = add.alarm else {
                log(format_args!("yandex alarm_add: empty alarm"));
                return;
            };
            let Some(lt) = alarm.local_time else {
                log(format_args!("yandex alarm_add: missing local_time"));
                return;
            };
            let hhmm = format!("{:02}:{:02}", lt.hours % 24, lt.minutes % 60);
            let mut days: Vec<u8> = Vec::new();
            let mut date: Option<String> = None;
            for ad in &alarm.activation_days {
                match &ad.day {
                    Some(Day::Weekday(w)) if (1..=7).contains(w) => days.push(*w as u8),
                    Some(Day::Date(d)) => {
                        date = Some(format!("{:04}-{:02}-{:02}", d.year, d.month, d.day));
                    }
                    _ => {}
                }
            }
            if !days.is_empty() {
                date = None;
            }
            match shared.deps.schedule.add_alarm(
                Timestamp::now(),
                &hhmm,
                date.as_deref(),
                &days,
                &alarm.title,
            ) {
                Ok(entry) => {
                    shared.map_schedule_id(alarm.alarm_id.clone(), entry.id);
                    log(format_args!(
                        "yandex alarm set: id={} local={} at={hhmm} days={days:?} date={date:?}",
                        alarm.alarm_id, entry.id
                    ));
                }
                Err(err) => log(format_args!("yandex alarm set: {err:#}")),
            }
        }
        DirectiveAction::AlarmCancel(id) => {
            let _ = shared.stop_ring().await;
            if let Some(local_id) = shared.resolve_schedule_id(&id, ScheduleKind::Alarm) {
                match shared.deps.schedule.cancel(local_id) {
                    Ok(_) => {
                        shared.unmap_schedule_id(local_id);
                        log(format_args!(
                            "yandex alarm cancelled: id={id} local={local_id}"
                        ));
                    }
                    Err(err) => log(format_args!("yandex alarm cancel: {err:#}")),
                }
            }
        }
        DirectiveAction::AlarmStop => {
            if shared.stop_ring().await {
                log(format_args!("yandex alarm/timer stopped by directive"));
            }
        }
        DirectiveAction::AlarmSnooze => {
            let _ = shared.stop_ring().await;
            match shared
                .deps
                .schedule
                .add_timer(Timestamp::now(), SNOOZE_SECS, "Будильник")
            {
                Ok(entry) => log(format_args!(
                    "yandex alarm snoozed for {SNOOZE_SECS}s (local={})",
                    entry.id
                )),
                Err(err) => log(format_args!("yandex alarm snooze: {err:#}")),
            }
        }
        DirectiveAction::AlarmSetMaxLevel(level) => {
            let clamped = level.clamp(1, 10);
            shared.alarm_max_level.store(clamped, Ordering::Relaxed);
            shared.alarm_max_level_set.store(true, Ordering::Relaxed);
            log(format_args!("yandex alarm max_level: {clamped}"));
        }
        DirectiveAction::AlarmSetSound {
            server_action,
            max_level,
        } => {
            if let Some(level) = max_level {
                let clamped = level.clamp(1, 10);
                shared.alarm_max_level.store(clamped, Ordering::Relaxed);
                shared.alarm_max_level_set.store(true, Ordering::Relaxed);
            }
            if let Some((name, payload)) = server_action {
                log(format_args!("yandex alarm custom melody set: {name}"));
                if let Ok(mut g) = shared.alarm_sound_action.lock() {
                    *g = Some(StackCallback { name, payload });
                }
            }
        }
        DirectiveAction::AlarmResetSound => {
            if let Ok(mut g) = shared.alarm_sound_action.lock() {
                *g = None;
            }
            log(format_args!("yandex alarm melody reset to default"));
        }
        DirectiveAction::ButtonsBlocked(blocked) => {
            crate::platform::set_buttons_blocked(blocked);
            log(format_args!("yandex buttons blocked: {blocked}"));
        }
        DirectiveAction::DoNotDisturb(on) => {
            if let Ok(mut dnd) = shared.dnd.lock() {
                dnd.set_force_now(on, &shared.deps.timezone);
            }
            log(format_args!("yandex dnd: {on}"));
        }
        DirectiveAction::Notify { count, ring } => {
            if count == 0 {
                *shared.notif_ring_hold.lock().await = None;
                log(format_args!("yandex notify: cleared"));
            } else if ring == 1 && !shared.is_dnd_active() {
                *shared.notif_ring_hold.lock().await =
                    Some(shared.deps.ring.show(Show::NotificationAvailable));
                play_stock_cue(&shared.deps.ducker, playback::NOTIFICATION).await;
                log(format_args!("yandex notify: {count} unread (proactive)"));
            } else {
                *shared.notif_ring_hold.lock().await =
                    Some(shared.deps.ring.show(Show::NotificationPassive));
                log(format_args!("yandex notify: {count} unread (passive/dnd)"));
            }
        }
        DirectiveAction::SpeechMode { whisper } => {
            shared.whisper_mode.store(whisper, Ordering::Relaxed);
            log(format_args!("yandex speech mode: whisper={whisper}"));
        }
        DirectiveAction::InvalidateAutoListen => {
            shared
                .auto_listen_invalidated
                .store(true, Ordering::Relaxed);
            log(format_args!("yandex auto-listen invalidated"));
        }
        DirectiveAction::CommandPhrasesEnabled(on) => {
            log(format_args!("yandex command phrases enabled: {on}"));
        }
        DirectiveAction::AliceBlock(blocked) => {
            shared.alice_blocked.store(blocked, Ordering::Relaxed);
            log(format_args!("yandex alice blocked: {blocked}"));
        }
        DirectiveAction::LedAnimation(name) => {
            log(format_args!("yandex directive led animation: {name}"));
        }
        DirectiveAction::Unknown { name, .. } => {
            log(format_args!("yandex directive unhandled: {name}"));
        }
    }
}

/// Fire-and-forget UniProxy `ServerAction` callback (e.g. `on_started`/`on_stopped`).
pub(super) async fn fire_callback(shared: &Arc<SharedState>, cb: &StackCallback) {
    let Some(handle) = shared.session.read().await.clone() else {
        return;
    };
    let Some(creds) = shared.auth.credentials() else {
        return;
    };
    if let Err(err) = handle.send_server_action(
        &creds.auth_token,
        &cb.name,
        cb.payload.clone(),
        shared.device_state().await,
    ) {
        log(format_args!("yandex callback {}: {err:#}", cb.name));
    }
}

/// Extracts `(title, subtitle, duration_ms)` from an `audio_play` directive.
fn extract_audio_metadata(directive: &Directive) -> (String, String, u64) {
    let meta = directive
        .payload
        .as_ref()
        .and_then(|p| p.fields.get("metadata"))
        .and_then(|v| match v.kind.as_ref() {
            Some(Kind::StructValue(s)) => Some(s),
            _ => None,
        });
    let title = meta
        .and_then(|m| m.fields.get("title"))
        .and_then(|v| match v.kind.as_ref() {
            Some(Kind::StringValue(s)) => Some(s.clone()),
            _ => None,
        })
        .unwrap_or_default();
    let subtitle = meta
        .and_then(|m| m.fields.get("subtitle"))
        .and_then(|v| match v.kind.as_ref() {
            Some(Kind::StringValue(s)) => Some(s.clone()),
            _ => None,
        })
        .unwrap_or_default();
    let duration_ms = stream_field(directive, "duration_ms")
        .and_then(|k| match k {
            Kind::NumberValue(n) if *n > 0.0 => Some(*n as u64),
            _ => None,
        })
        .unwrap_or(0);
    (title, subtitle, duration_ms)
}

/// Extracts a callback (`on_finished` / `on_started`) from an `audio_play`
/// directive's `payload.callbacks.<key>`.
fn extract_audio_callback(directive: &Directive, key: &str) -> Option<StackCallback> {
    let callbacks = match directive
        .payload
        .as_ref()?
        .fields
        .get("callbacks")?
        .kind
        .as_ref()?
    {
        Kind::StructValue(s) => s,
        _ => return None,
    };
    let cb = match callbacks.fields.get(key)?.kind.as_ref()? {
        Kind::StructValue(s) => s,
        _ => return None,
    };
    let name = match cb.fields.get("name")?.kind.as_ref()? {
        Kind::StringValue(s) if !s.is_empty() => s.clone(),
        _ => return None,
    };
    let payload = cb
        .fields
        .get("payload")
        .and_then(|v| match v.kind.as_ref() {
            Some(Kind::StructValue(s)) => Some(s.clone()),
            _ => None,
        });
    Some(StackCallback { name, payload })
}
