//! Carries out the cloud's directives.

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use anyhow::{Context, Result, bail};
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
use crate::yandex::directives::{DirectiveAction, parse_directive, run_sequence};

const SNOOZE_SECS: i64 = 5 * 60;
const RESTART_AFTER_MS: u64 = 5_000;

/// What became of a directive, by its name.
pub(super) type Outcome = (String, Result<()>);

pub(super) async fn execute_directives(
    shared: &Arc<SharedState>,
    directives: &[Directive],
    tts_task: Option<AbortOnDrop>,
) -> Vec<Outcome> {
    let tts_slot = Arc::new(tokio::sync::Mutex::new(tts_task));
    let mut names = directives
        .iter()
        .filter(|d| parse_directive(d) != DirectiveAction::TtsPlaceholder)
        .map(|d| d.name.clone());
    let outcomes = Arc::new(Mutex::new(Vec::new()));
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
        |action| {
            let (shared, outcomes) = (shared.clone(), outcomes.clone());
            let name = names.next().unwrap_or_default();
            Box::pin(async move {
                let done = execute_one(&shared, action).await;
                if let Err(err) = &done {
                    log(format_args!("yandex directive {name}: {err:#}"));
                }
                if let Ok(mut outcomes) = outcomes.lock() {
                    outcomes.push((name, done));
                }
            })
        },
    )
    .await;
    outcomes
        .lock()
        .map(|mut o| std::mem::take(&mut *o))
        .unwrap_or_default()
}

pub(super) async fn execute_one(shared: &Arc<SharedState>, action: DirectiveAction) -> Result<()> {
    match action {
        DirectiveAction::TtsPlaceholder => {}
        DirectiveAction::VolumeSet(level) => {
            shared.deps.volume.set(level)?;
            shared.update_volume_state(level);
        }
        DirectiveAction::VolumeDelta(delta) => {
            let level = shared.deps.volume.step(delta)?;
            shared.update_volume_state(level);
        }
        DirectiveAction::VolumeMute(muted) => shared.deps.volume.mute(muted)?,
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
            if let Err(err) = shared.drive_player(&directive) {
                if let Some(cb) = extract_audio_callback(&directive, "on_failed") {
                    fire_callback(shared, &cb).await;
                }
                return Err(err);
            }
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
        DirectiveAction::AudioStop => {
            let stopped = shared.drive_player(&crate::device::audio_stop_directive());
            let prev = shared.current_player.lock().ok().and_then(|mut g| g.take());
            shared.set_pending_next(None);
            shared.deps.sounding.playing.store(false, Ordering::Relaxed);
            shared.deps.ring.flash(Flash::PlayerPause);
            shared.set_alice_state("IDLE");
            if let Some(cb) = prev.and_then(|p| p.on_stopped) {
                fire_callback(shared, &cb).await;
            }
            stopped?;
        }
        DirectiveAction::PlayerPause => {
            let pause_dir = crate::device::player_pause_directives()
                .into_iter()
                .next()
                .unwrap_or_else(crate::device::audio_stop_directive);
            let paused = shared.drive_player(&pause_dir);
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
            paused?;
        }
        DirectiveAction::PlayerContinue => {
            if shared.resume_player() {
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
            if past_start(shared)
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
            shared
                .bluetooth(move |bt| bt.set_powered(on, Some(&alias)))
                .await?;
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
                Ok(false) => bail!("no connected device"),
                Err(err) => return Err(err),
            }
        }
        DirectiveAction::TimerSet(ts) => {
            let Some(t) = ts.timer else {
                bail!("empty timer");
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
                Err(err) => return Err(err),
            }
        }
        DirectiveAction::TimerCancel(id) => {
            cancel_scheduled(shared, &id, ScheduleKind::Timer).await?;
        }
        DirectiveAction::TimerPause(id) => {
            let local_id = scheduled(shared, &id, ScheduleKind::Timer)?;
            shared
                .deps
                .schedule
                .pause(Timestamp::now(), local_id, true)?;
            log(format_args!(
                "yandex timer paused: id={id} local={local_id}"
            ));
        }
        DirectiveAction::TimerResume(id) => {
            let local_id = scheduled(shared, &id, ScheduleKind::Timer)?;
            shared
                .deps
                .schedule
                .pause(Timestamp::now(), local_id, false)?;
            log(format_args!(
                "yandex timer resumed: id={id} local={local_id}"
            ));
        }
        DirectiveAction::AlarmAdd(add) => {
            let Some(alarm) = add.alarm else {
                bail!("empty alarm");
            };
            let Some(lt) = alarm.local_time else {
                bail!("missing local_time");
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
                Err(err) => return Err(err),
            }
        }
        DirectiveAction::AlarmCancel(id) => {
            cancel_scheduled(shared, &id, ScheduleKind::Alarm).await?;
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
                Err(err) => return Err(err),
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
        DirectiveAction::Unknown { .. } => bail!("unhandled"),
    }
    Ok(())
}

fn scheduled(shared: &SharedState, id: &str, kind: ScheduleKind) -> Result<u32> {
    let local_id = shared.resolve_schedule_id(id, kind);
    local_id.with_context(|| format!("no {kind:?} with id={id}"))
}

/// Stops the ring, which may be the one meant, and cancels the entry.
async fn cancel_scheduled(shared: &SharedState, id: &str, kind: ScheduleKind) -> Result<()> {
    let rang = shared.stop_ring().await;
    let local_id = match scheduled(shared, id, kind) {
        Err(_) if rang => return Ok(()),
        found => found?,
    };
    shared.deps.schedule.cancel(local_id)?;
    shared.unmap_schedule_id(local_id);
    log(format_args!(
        "yandex {kind:?} cancelled: id={id} local={local_id}"
    ));
    Ok(())
}

/// Whether the track is far enough in for «previous» to start it over.
fn past_start(shared: &SharedState) -> bool {
    let position = shared.deps.player.position_ms();
    position.is_some_and(|ms| ms >= RESTART_AFTER_MS)
}

/// Whether [`execute_one`] would do what the action says with the pipeline
/// answering: not where it only notes or shows it, nor where what the action
/// is about is missing.
pub(super) fn can_execute(shared: &SharedState, action: &DirectiveAction) -> bool {
    match action {
        DirectiveAction::AudioPlay { directive } => stream_field(directive, "url")
            .is_some_and(|k| matches!(k, Kind::StringValue(url) if url.starts_with("http"))),
        DirectiveAction::PlayerContinue | DirectiveAction::PlaybackSpeed(_) => {
            shared.deps.player.loaded()
        }
        // The pipeline keeps the position of its own streams and would lose it.
        DirectiveAction::PlayerRewind { .. } => {
            shared.current_player.lock().is_ok_and(|p| p.is_some())
                && shared.deps.player.seekable()
        }
        DirectiveAction::PlayerPrevious => {
            shared.current_player.lock().is_ok_and(|p| p.is_some())
                && shared.deps.player.seekable()
                && past_start(shared)
        }
        DirectiveAction::PlayerNext => {
            shared.pending_next.lock().is_ok_and(|next| next.is_some())
        }
        DirectiveAction::TimerSet(t) => t.timer.is_some(),
        DirectiveAction::TimerCancel(id)
        | DirectiveAction::TimerPause(id)
        | DirectiveAction::TimerResume(id) => scheduled(shared, id, ScheduleKind::Timer).is_ok(),
        DirectiveAction::AlarmAdd(add) => {
            add.alarm.as_ref().is_some_and(|a| a.local_time.is_some())
        }
        DirectiveAction::AlarmCancel(id) => scheduled(shared, id, ScheduleKind::Alarm).is_ok(),
        DirectiveAction::BluetoothMedia(_) => shared.bt_powered.load(Ordering::Relaxed),
        DirectiveAction::TtsPlaceholder
        | DirectiveAction::LedAnimation(_)
        | DirectiveAction::VolumeSet(_)
        | DirectiveAction::VolumeDelta(_)
        | DirectiveAction::VolumeMute(_)
        | DirectiveAction::AudioStop
        | DirectiveAction::PlayerPause
        | DirectiveAction::ClearQueue
        | DirectiveAction::StackEngineGetNext(_)
        | DirectiveAction::EqualizerFixed(_)
        | DirectiveAction::AlarmStop
        | DirectiveAction::AlarmSnooze
        | DirectiveAction::ButtonsBlocked(_)
        | DirectiveAction::BluetoothSet(_)
        | DirectiveAction::DoNotDisturb(_)
        | DirectiveAction::Notify { .. }
        | DirectiveAction::ServerAction { .. }
        // The pipeline never listens on by itself.
        | DirectiveAction::InvalidateAutoListen => true,
        DirectiveAction::PlayerRepeat(_)
        | DirectiveAction::PlayerShuffle(_)
        | DirectiveAction::PlayerLike(_)
        | DirectiveAction::PlayerDislike(_)
        // The pipeline rings its own way, at its own level.
        | DirectiveAction::AlarmSetMaxLevel(_)
        | DirectiveAction::AlarmSetSound { .. }
        | DirectiveAction::AlarmResetSound
        // Only the turns that take the whole phrase heed these.
        | DirectiveAction::SpeechMode { .. }
        | DirectiveAction::CommandPhrasesEnabled(_)
        | DirectiveAction::AliceBlock(_)
        | DirectiveAction::Unknown { .. } => false,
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
