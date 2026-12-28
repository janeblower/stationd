//! What the runtime's tasks share.

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use jiff::Timestamp;
use tokio::sync::{RwLock, broadcast, watch};

use super::{AbortOnDrop, YandexDeps};
use crate::device::{QUASAR_DATA, player_continue_directive, stop_directive, volume_now};
use crate::journal::log;
use crate::platform::bluetooth::BluetoothController;
use crate::platform::profile;
use crate::proto::{AudioPlayer, CurrentlyPlaying, Directive};
use crate::ring::{Hold, Show};
use crate::schedule::{Kind as ScheduleKind, Schedule};
use crate::ui::write_atomic;
use crate::yandex::YandexConfig;
use crate::yandex::auth::AuthManager;
use crate::yandex::backend::BackendClient;
use crate::yandex::dnd::DndController;
use crate::yandex::glagol::GlagolState;
use crate::yandex::identity::DeviceIdentity;
use crate::yandex::smart_volume::SmartVolume;
use crate::yandex::uniproxy::UniProxyHandle;
use crate::yandex::uniproxy_proto::{
    ActiveTimerState, AlarmStateFull, BluetoothConnection, BluetoothState, DeviceRemindersState,
    DeviceStateFull, ReminderItem, TimersState,
};

/// Marks the runtime's own player directives among what the schedule pushes.
pub(super) const OWN_PUSH: &str = "yandex";
const BLUETOOTH_STATE_WAIT: Duration = Duration::from_millis(500);

#[derive(Clone)]
pub(super) struct ActivePlayer {
    pub(super) stream_id: String,
    pub(super) title: String,
    pub(super) subtitle: String,
    pub(super) duration_ms: u64,
    pub(super) started: Option<Instant>,
    pub(super) offset_ms: i64,
    pub(super) on_stopped: Option<StackCallback>,
}

impl ActivePlayer {
    pub(super) fn position_ms(&self) -> i64 {
        match self.started {
            Some(s) => self
                .offset_ms
                .saturating_add(s.elapsed().as_millis() as i64),
            None => self.offset_ms,
        }
    }

    fn to_glagol_json(&self, has_next: bool) -> serde_json::Value {
        serde_json::json!({
            "id": self.stream_id,
            "title": self.title,
            "subtitle": self.subtitle,
            "duration": self.duration_ms as f64 / 1000.0,
            "progress": self.position_ms().max(0) as f64 / 1000.0,
            "hasPause": self.started.is_some(),
            "hasPlay": self.started.is_none(),
            "hasNext": has_next,
            "hasPrev": false,
            "hasProgressBar": self.duration_ms > 0,
            "showPlayer": true,
        })
    }
}

#[derive(Clone)]
pub(super) struct StackCallback {
    pub(super) name: String,
    pub(super) payload: Option<prost_types::Struct>,
}

pub(super) struct SharedState {
    pub(super) cfg: YandexConfig,
    pub(super) identity: DeviceIdentity,
    pub(super) auth: Arc<AuthManager>,
    pub(super) backend: Arc<BackendClient>,
    pub(super) deps: Arc<YandexDeps>,
    pub(super) session: RwLock<Option<UniProxyHandle>>,
    pub(super) glagol_state: watch::Sender<GlagolState>,
    pub(super) glagol_updates: broadcast::Sender<GlagolState>,
    pub(super) glagol_task: tokio::sync::Mutex<Option<AbortOnDrop>>,
    pub(super) current_player: Mutex<Option<ActivePlayer>>,
    pub(super) pending_next: Mutex<Option<StackCallback>>,
    pub(super) yandex_schedule_ids: Mutex<HashMap<String, u32>>,
    pub(super) ring_task: tokio::sync::Mutex<Option<AbortOnDrop>>,
    pub(super) ringing_is_alarm: AtomicBool,
    pub(super) alarm_max_level: AtomicU8,
    pub(super) alarm_max_level_set: AtomicBool,
    pub(super) alarm_sound_action: Mutex<Option<StackCallback>>,
    pub(super) repeat_mode: Mutex<String>,
    pub(super) shuffle: AtomicBool,
    pub(super) bt_powered: AtomicBool,
    pub(super) bt_ring_hold: tokio::sync::Mutex<Option<Hold>>,
    pub(super) notif_ring_hold: tokio::sync::Mutex<Option<Hold>>,
    pub(super) dnd: Mutex<DndController>,
    pub(super) alice_pro: AtomicBool,
    pub(super) whisper_mode: AtomicBool,
    pub(super) auto_listen_invalidated: AtomicBool,
    pub(super) alice_blocked: AtomicBool,
    pub(super) smart_volume: SmartVolume,
    pub(super) follow_up_pending: AtomicBool,
}

impl SharedState {
    pub(super) fn new(
        cfg: YandexConfig,
        identity: DeviceIdentity,
        auth: Arc<AuthManager>,
        backend: Arc<BackendClient>,
        deps: YandexDeps,
        glagol_state: watch::Sender<GlagolState>,
    ) -> Self {
        let ids = load_schedule_ids(&deps.schedule_ids).unwrap_or_else(|err| {
            log(format_args!("yandex: timer and alarm IDs: {err:#}"));
            HashMap::new()
        });
        let dnd_path = deps.schedule_ids.with_file_name("dndStorage");
        let shared = Self {
            cfg,
            identity,
            auth,
            backend,
            deps: Arc::new(deps),
            session: RwLock::new(None),
            glagol_state,
            glagol_updates: broadcast::channel(64).0,
            glagol_task: tokio::sync::Mutex::new(None),
            current_player: Mutex::new(None),
            pending_next: Mutex::new(None),
            yandex_schedule_ids: Mutex::new(ids),
            ring_task: tokio::sync::Mutex::new(None),
            ringing_is_alarm: AtomicBool::new(false),
            alarm_max_level: AtomicU8::new(7),
            alarm_max_level_set: AtomicBool::new(false),
            alarm_sound_action: Mutex::new(None),
            repeat_mode: Mutex::new("none".into()),
            shuffle: AtomicBool::new(false),
            bt_powered: AtomicBool::new(false),
            bt_ring_hold: tokio::sync::Mutex::new(None),
            notif_ring_hold: tokio::sync::Mutex::new(None),
            dnd: Mutex::new(DndController::new(dnd_path)),
            alice_pro: AtomicBool::new(false),
            whisper_mode: AtomicBool::new(false),
            auto_listen_invalidated: AtomicBool::new(false),
            alice_blocked: AtomicBool::new(false),
            smart_volume: SmartVolume::new(profile::active().smart_volume, false),
            follow_up_pending: AtomicBool::new(false),
        };
        shared.forget_gone_schedule_ids();
        shared
    }

    pub(super) fn is_dnd_active(&self) -> bool {
        self.dnd
            .lock()
            .ok()
            .is_some_and(|mut d| d.is_active_now(&self.deps.timezone))
    }

    pub(super) fn show_listening(&self) -> Show {
        if self.alice_pro.load(Ordering::Relaxed) {
            Show::AliceProListening
        } else {
            Show::Listening
        }
    }

    pub(super) fn show_thinking(&self) -> Show {
        if self.alice_pro.load(Ordering::Relaxed) {
            Show::AliceProThinking
        } else {
            Show::Thinking
        }
    }

    pub(super) fn show_speaking(&self) -> Show {
        if self.alice_pro.load(Ordering::Relaxed) {
            Show::AliceProSpeaking
        } else {
            Show::Speaking
        }
    }

    pub(super) fn set_alice_state(&self, alice_state: &str) {
        let playing = self.deps.sounding.playing.load(Ordering::Relaxed);
        let has_next = self.pending_next.lock().ok().is_some_and(|g| g.is_some());
        let player_state = self
            .current_player
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|p| p.to_glagol_json(has_next)))
            .unwrap_or(serde_json::Value::Null);
        let mut next = self.glagol_state.borrow().clone();
        next.alice_state = alice_state.to_owned();
        next.playing = playing;
        next.player_state = player_state;
        if let Ok((level, _)) = volume_now(Path::new(QUASAR_DATA)) {
            next.volume = f64::from(level) / 10.0;
        }
        next.time_since_last_voice_activity = 0;
        let _ = self.glagol_state.send(next.clone());
        let _ = self.glagol_updates.send(next);
    }

    pub(super) fn update_volume_state(&self, level: u8) {
        self.smart_volume.note_manual_change();
        let mut next = self.glagol_state.borrow().clone();
        next.volume = f64::from(level) / 10.0;
        let _ = self.glagol_state.send(next.clone());
        let _ = self.glagol_updates.send(next);
    }

    /// Runs a call to BlueZ, which blocks, off the runtime's threads.
    pub(super) async fn bluetooth<T: Send + 'static>(
        &self,
        call: impl FnOnce(&BluetoothController) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let bluetooth = self.deps.bluetooth.clone();
        tokio::task::spawn_blocking(move || call(&bluetooth)).await?
    }

    pub(super) async fn device_state(&self) -> DeviceStateFull {
        let (level, muted) = volume_now(Path::new(QUASAR_DATA)).unwrap_or((5, false));
        let playing = self.deps.sounding.playing.load(Ordering::Relaxed);
        let audio_player = self.current_player.lock().ok().and_then(|g| {
            g.as_ref().map(|p| {
                let state = if playing && p.started.is_some() {
                    2 // Playing
                } else {
                    3 // Paused
                };
                AudioPlayer {
                    player_state: Some(state),
                    offset_ms: Some(p.position_ms().clamp(0, i64::from(i32::MAX)) as i32),
                    currently_playing: Some(CurrentlyPlaying {
                        stream_id: Some(p.stream_id.clone()),
                    }),
                }
            })
        });
        let ringing = self.deps.sounding.ringing.load(Ordering::Relaxed);
        let ringing_alarm = ringing && self.ringing_is_alarm.load(Ordering::Relaxed);
        let ringing_timer = ringing && !ringing_alarm;
        let alarms_state = format_alarms_ical(&self.deps.schedule);
        let max_level_set = self.alarm_max_level_set.load(Ordering::Relaxed);
        let sound_set = self
            .alarm_sound_action
            .lock()
            .ok()
            .is_some_and(|g| g.is_some());
        let alarm_state = if !alarms_state.is_empty() || ringing_alarm || max_level_set || sound_set
        {
            Some(AlarmStateFull {
                icalendar: alarms_state.clone(),
                currently_playing: ringing_alarm,
                max_sound_level: i32::from(self.alarm_max_level.load(Ordering::Relaxed)),
                max_sound_level_is_set: max_level_set,
                sound_alarm_setting_is_set: sound_set,
            })
        } else {
            None
        };
        let timers = self.active_timers_state(ringing_timer);
        let device_reminders = self.device_reminders_state();
        let bluetooth = if self.bt_powered.load(Ordering::Relaxed) {
            // A phrase waits for this.
            let devices = tokio::time::timeout(
                BLUETOOTH_STATE_WAIT,
                self.bluetooth(|bt| bt.connected_devices()),
            );
            let devices = devices.await.ok().and_then(Result::ok).unwrap_or_default();
            Some(BluetoothState {
                current_connections: devices
                    .into_iter()
                    .map(|d| BluetoothConnection { name: d.name })
                    .collect(),
            })
        } else {
            None
        };
        DeviceStateFull {
            device_id: self.identity.device_id.clone(),
            sound_level: i32::from(level),
            sound_muted: muted,
            is_tv_plugged_in: false,
            alarms_state,
            alarm_state,
            timers,
            audio_player,
            bluetooth,
            device_reminders,
        }
    }

    fn device_reminders_state(&self) -> Option<DeviceRemindersState> {
        let items: Vec<ReminderItem> = self
            .deps
            .schedule
            .list()
            .into_iter()
            .filter(|e| e.kind == ScheduleKind::Reminder)
            .map(|e| ReminderItem {
                id: format!("stationd-{}", e.id),
                text: e.text,
                epoch: e.at.to_string(),
                time_zone: self.deps.timezone.clone(),
                origin: self.identity.device_id.clone(),
            })
            .collect();
        (!items.is_empty()).then_some(DeviceRemindersState {
            list: items,
            sync_status: 1,
        })
    }

    fn active_timers_state(&self, ringing_timer: bool) -> Option<TimersState> {
        let now_s = Timestamp::now().as_second();
        let rev_map: HashMap<u32, String> = self
            .yandex_schedule_ids
            .lock()
            .ok()
            .map(|m| m.iter().map(|(k, &v)| (v, k.clone())).collect())
            .unwrap_or_default();
        let mut active: Vec<ActiveTimerState> = self
            .deps
            .schedule
            .list()
            .into_iter()
            .filter(|e| e.kind == ScheduleKind::Timer)
            .map(|e| {
                let remaining = match e.paused_left {
                    Some(left) => left.max(0) as u32,
                    None => (e.at - now_s).max(0) as u32,
                };
                let timer_id = rev_map
                    .get(&e.id)
                    .cloned()
                    .unwrap_or_else(|| format!("stationd-{}", e.id));
                ActiveTimerState {
                    timer_id,
                    start_timestamp: e.at.saturating_sub(i64::from(remaining)).max(0) as u64,
                    duration: remaining,
                    remaining,
                    currently_playing: false,
                    paused: e.paused_left.is_some(),
                }
            })
            .collect();
        if ringing_timer && active.is_empty() {
            active.push(ActiveTimerState {
                timer_id: "ringing".into(),
                start_timestamp: now_s.max(0) as u64,
                duration: 0,
                remaining: 0,
                currently_playing: true,
                paused: false,
            });
        }
        (!active.is_empty()).then_some(TimersState {
            active_timers: active,
        })
    }

    /// Carries out a player directive. The pipeline follows the player by
    /// what the schedule pushes, so there it goes that way.
    pub(super) fn drive_player(&self, d: &Directive) -> Result<()> {
        if self.deps.pipeline {
            let analytics_type = OWN_PUSH.into();
            return self.deps.schedule.send(vec![Directive {
                analytics_type,
                ..d.clone()
            }]);
        }
        self.deps.player.carry_out(d).unwrap_or(Ok(()))
    }

    /// Resumes the paused stream; `false` if there is none.
    pub(super) fn resume_player(&self) -> bool {
        if self.deps.pipeline {
            return self.deps.player.loaded()
                && self.drive_player(&player_continue_directive()).is_ok();
        }
        matches!(self.deps.player.resume(), Ok(true))
    }

    pub(super) async fn stop_ring(&self) -> bool {
        if self.deps.pipeline {
            return self.deps.sounding.ringing.load(Ordering::Relaxed)
                && self.deps.schedule.send(vec![stop_directive()]).is_ok();
        }
        let mut slot = self.ring_task.lock().await;
        match slot.take() {
            Some(task) => {
                let was_active = !task.0.is_finished();
                drop(task);
                was_active
            }
            None => false,
        }
    }

    pub(super) fn set_pending_next(&self, cb: Option<StackCallback>) {
        if let Ok(mut guard) = self.pending_next.lock() {
            *guard = cb;
        }
    }

    pub(super) fn take_pending_next(&self) -> Option<StackCallback> {
        self.pending_next.lock().ok().and_then(|mut g| g.take())
    }

    pub(super) fn set_current_player(&self, player: Option<ActivePlayer>) {
        if let Ok(mut guard) = self.current_player.lock() {
            *guard = player;
        }
    }

    pub(super) fn clear_player_if_matches(&self, stream_id: Option<&str>) -> bool {
        let Ok(mut guard) = self.current_player.lock() else {
            return false;
        };
        let matches = match (&*guard, stream_id) {
            (Some(cur), Some(id)) => cur.stream_id == id || cur.stream_id.is_empty(),
            (Some(_), None) => true,
            (None, _) => false,
        };
        if matches {
            *guard = None;
        }
        matches
    }

    fn change_schedule_ids(&self, change: impl FnOnce(&mut HashMap<String, u32>)) {
        let mut ids = self
            .yandex_schedule_ids
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let old = ids.clone();
        change(&mut ids);
        if *ids == old {
            return;
        }
        let saved = serde_json::to_vec_pretty(&*ids)
            .map_err(Into::into)
            .and_then(|text| write_atomic(&self.deps.schedule_ids, &text, false));
        if let Err(err) = saved {
            log(format_args!("yandex: save timer and alarm IDs: {err}"));
        }
    }

    pub(super) fn map_schedule_id(&self, yandex_id: String, local_id: u32) {
        self.change_schedule_ids(|ids| {
            ids.retain(|_, v| *v != local_id);
            if !yandex_id.is_empty() {
                ids.insert(yandex_id, local_id);
            }
        });
    }

    /// Drops the IDs of entries that rang or were cancelled: the schedule
    /// gives their numbers to new ones.
    pub(super) fn forget_gone_schedule_ids(&self) {
        let entries = self.deps.schedule.list();
        self.change_schedule_ids(|ids| ids.retain(|_, v| entries.iter().any(|e| e.id == *v)));
    }

    pub(super) fn resolve_schedule_id(&self, yandex_id: &str, kind: ScheduleKind) -> Option<u32> {
        let entries = self.deps.schedule.list();
        let mut entries = entries.iter().filter(|e| e.kind == kind).map(|e| e.id);
        if yandex_id.is_empty() {
            return entries.next();
        }
        let mapped = self
            .yandex_schedule_ids
            .lock()
            .ok()
            .and_then(|ids| ids.get(yandex_id).copied());
        let id = mapped.or_else(|| yandex_id.strip_prefix("stationd-")?.parse().ok());
        let found = id.filter(|id| entries.any(|e| e == *id));
        if found.is_none() {
            log(format_args!("yandex: unknown {kind:?} id={yandex_id}"));
        }
        found
    }

    pub(super) fn unmap_schedule_id(&self, local_id: u32) {
        self.change_schedule_ids(|ids| ids.retain(|_, v| *v != local_id));
    }
}

fn load_schedule_ids(path: &Path) -> Result<HashMap<String, u32>> {
    match std::fs::read(path) {
        Ok(text) => {
            serde_json::from_slice(&text).with_context(|| format!("parse {}", path.display()))
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(HashMap::new()),
        Err(err) => Err(err).with_context(|| format!("read {}", path.display())),
    }
}

/// Formats active local alarms into minimal RFC 5545 iCalendar `alarms_state`
/// expected by Alice's `TDeviceState.alarms_state`.
fn format_alarms_ical(schedule: &Schedule) -> String {
    let alarms: Vec<_> = schedule
        .list()
        .into_iter()
        .filter(|e| e.kind == ScheduleKind::Alarm)
        .collect();
    if alarms.is_empty() {
        return String::new();
    }
    let mut out = String::from(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Yandex LTD//NONSGML Quasar//EN\r\n",
    );
    for a in alarms {
        let Ok(ts) = Timestamp::from_second(a.at) else {
            continue;
        };
        let dt = ts.strftime("%Y%m%dT%H%M%SZ");
        out.push_str("BEGIN:VEVENT\r\n");
        out.push_str(&format!("DTSTART:{dt}\r\n"));
        out.push_str(&format!("DTEND:{dt}\r\n"));
        if !a.days.is_empty() {
            let days: Vec<&str> = a
                .days
                .iter()
                .filter_map(|d| match d {
                    1 => Some("MO"),
                    2 => Some("TU"),
                    3 => Some("WE"),
                    4 => Some("TH"),
                    5 => Some("FR"),
                    6 => Some("SA"),
                    7 => Some("SU"),
                    _ => None,
                })
                .collect();
            if !days.is_empty() {
                out.push_str(&format!("RRULE:FREQ=WEEKLY;BYDAY={}\r\n", days.join(",")));
            }
        }
        out.push_str("BEGIN:VALARM\r\nTRIGGER:PT0S\r\nACTION:AUDIO\r\nEND:VALARM\r\n");
        out.push_str("END:VEVENT\r\n");
    }
    out.push_str("END:VCALENDAR\r\n");
    out
}
