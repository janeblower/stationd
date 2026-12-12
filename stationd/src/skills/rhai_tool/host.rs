//! The host functions scripts call; docs/rhai-host.md describes each one.

use std::sync::atomic::Ordering;

use rhai::{Array, Dynamic, Engine, Map};
use serde_json::{Value, json};

use super::{Ctx, Fail, MAX_LOG_CHARS, with_ctx};
use crate::device::{
    audio_play_directive, audio_stop_directive, player_pause_directives, sound_mute_directive,
    sound_set_level_directive,
};
use crate::journal::log;
use crate::schedule::{Entry, Schedule};
use crate::skills::{Health, lock, sounds, web};

const MAX_HTTP_BYTES: u64 = 256 << 10;
const MAX_VOLUME: i64 = 10;
/// A store is for a little state between calls, such as the track playing.
const MAX_STORE_KEYS: usize = 64;
const MAX_STORE_BYTES: usize = 64 << 10;

type Out = Result<Dynamic, Fail>;

pub(super) fn register(engine: &mut Engine) {
    general(engine);
    connections(engine);
    home(engine);
    schedule(engine);
    device(engine);
}

fn general(engine: &mut Engine) {
    engine.register_fn("log", |text: &str| {
        let _ = with_ctx(|c| {
            c.log(text);
            Ok(())
        });
    });
    engine.register_fn("now", || with_ctx(|c| Ok(now(&c.host.tz))));
    engine.register_fn("json_encode", |value: Dynamic| -> Result<String, Fail> {
        Ok(json(&value)?.to_string())
    });
    engine.register_fn("skill_settings", |id: &str| {
        with_ctx(|c| match c.host.settings.get(id) {
            Some(settings) => to_dynamic(settings.clone()),
            None => Ok(Dynamic::UNIT),
        })
    });
    engine.register_fn("store_get", |key: &str| {
        with_ctx(|c| {
            let store = lock(&c.host.local.store);
            match store.get(&c.host.package).and_then(|s| s.get(key)) {
                Some(value) => to_dynamic(value.clone()),
                None => Ok(Dynamic::UNIT),
            }
        })
    });
    engine.register_fn("store_set", |key: &str, value: Dynamic| {
        with_ctx(|c| store_set(c, key, &value))
    });
}

fn store_set(c: &Ctx, key: &str, value: &Dynamic) -> Result<(), Fail> {
    let mut store = lock(&c.host.local.store);
    let own = store.entry(c.host.package.clone()).or_default();
    if value.is_unit() {
        own.remove(key);
        return Ok(());
    }
    let value = json(value)?;
    if value.to_string().len() > MAX_STORE_BYTES {
        return Err(format!("a stored value is limited to {MAX_STORE_BYTES} bytes").into());
    }
    if !own.contains_key(key) && own.len() >= MAX_STORE_KEYS {
        return Err(format!("a store holds at most {MAX_STORE_KEYS} keys").into());
    }
    own.insert(key.to_owned(), value);
    Ok(())
}

fn connections(engine: &mut Engine) {
    engine.register_fn(
        "http",
        |id: &str, method: &str, path: &str, query: Map, body: Dynamic| {
            with_ctx(|c| http(c, id, method, path, query, body))
        },
    );
    engine.register_fn("connection", |id: &str| {
        with_ctx(|c| {
            c.used(id)?;
            match c.host.connections.get(id) {
                Some(settings) => to_dynamic(settings.clone()),
                None => Err(format!("connection {id} has no settings to read").into()),
            }
        })
    });
    engine.register_fn("connection_error", |id: &str| {
        with_ctx(|c| {
            c.used(id)?;
            Ok(match lock(&c.host.local.health).get(id) {
                Some(Health::Down { error }) => error.clone().into(),
                _ => Dynamic::UNIT,
            })
        })
    });
    engine.register_fn("connection_fail", |id: &str, reason: &str| {
        with_ctx(|c| {
            c.used(id)?;
            let error: String = reason.chars().take(MAX_LOG_CHARS).collect();
            log(format_args!("connection {id}: down: {error}"));
            lock(&c.host.local.health).insert(id.to_owned(), Health::Down { error });
            Ok(())
        })
    });
    engine.register_fn("rss_fetch", || {
        with_ctx(|c| {
            let news = c
                .host
                .rss
                .as_ref()
                .ok_or_else(|| Fail::from("rss is not in the tool's uses"))?;
            let (feeds, failures) =
                c.block(async { Ok::<_, anyhow::Error>(news.fetch_all().await) })?;
            to_dynamic(json!({ "feeds": feeds, "failures": failures }))
        })
    });
}

fn http(c: &Ctx, id: &str, method: &str, path: &str, query: Map, body: Dynamic) -> Out {
    let api = c.api(id)?;
    let query: Vec<(String, String)> = query
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    let body = if body.is_unit() {
        None
    } else {
        Some(json(&body)?)
    };
    let (status, body) = c.block(web::script_request(
        api,
        method,
        path,
        &query,
        body,
        MAX_HTTP_BYTES,
    ))?;
    let max = super::USER.strings;
    let body = match body {
        Value::String(text) if text.len() > max => Value::String(super::cut(&text, max / 4)),
        other => other,
    };
    to_dynamic(json!({ "status": status, "body": body }))
}

fn home(engine: &mut Engine) {
    engine.register_fn("ha_state", |entity: &str| {
        with_ctx(|c| {
            let home = c.home()?;
            to_dynamic(c.block(home.state_value(entity))?)
        })
    });
    engine.register_fn(
        "ha_call",
        |domain: &str, service: &str, target: Dynamic, data: Dynamic| {
            with_ctx(|c| ha_call(c, domain, service, &target, &data))
        },
    );
    engine.register_fn("ha_entities", || {
        with_ctx(|c| {
            let home = c.home()?;
            let entities = c.block(home.entities())?;
            let list: Array = entities
                .iter()
                .map(|e| {
                    let mut m = Map::new();
                    m.insert("id".into(), e.id.clone().into());
                    m.insert("name".into(), e.name.clone().into());
                    m.insert("state".into(), e.state.clone().into());
                    m.insert("area".into(), e.area.clone().into());
                    m.into()
                })
                .collect();
            Ok(Dynamic::from_array(list))
        })
    });
    engine.register_fn("ha_services", || {
        with_ctx(|c| {
            let home = c.home()?;
            to_dynamic(c.block(home.get("services"))?)
        })
    });
    engine.register_fn("ha_phones", || {
        with_ctx(|c| {
            c.home()?;
            match lock(&c.host.local.phones).clone() {
                Some(phones) => to_dynamic(json!(phones)),
                None => Ok(Dynamic::UNIT),
            }
        })
    });
    engine.register_fn("ha_domains", || {
        with_ctx(|c| to_dynamic(json!(c.home()?.domains())))
    });
    engine.register_fn("ha_notify", |service: &str, data: Dynamic| {
        with_ctx(|c| {
            let home = c.home()?;
            let data = json(&data)?;
            to_dynamic(c.block(home.notify(service, &data))?)
        })
    });
    engine.register_fn("ha_todo_items", |list: &str| {
        with_ctx(|c| {
            let home = c.home()?;
            let items = c.block(home.todo_items(list))?;
            let items: Vec<Value> = items
                .into_iter()
                .map(|(summary, uid)| json!({"summary": summary, "uid": uid}))
                .collect();
            to_dynamic(json!(items))
        })
    });
    engine.register_fn("ha_todo_add", |list: &str, item: &str| {
        with_ctx(|c| {
            let home = c.home()?;
            c.block(home.todo_add(list, item)).map(drop)
        })
    });
    engine.register_fn("ha_todo_remove", |list: &str, uid: &str| {
        with_ctx(|c| {
            let home = c.home()?;
            c.block(home.todo_remove(list, uid)).map(drop)
        })
    });
}

fn ha_call(c: &Ctx, domain: &str, service: &str, target: &Dynamic, data: &Dynamic) -> Out {
    let home = c.home()?;
    let ids: Vec<String> = if target.is_string() {
        vec![target.to_string()]
    } else {
        rhai::serde::from_dynamic(target)
            .map_err(|_| Fail::from("target is an entity id or a list of them"))?
    };
    let data: Option<serde_json::Map<String, Value>> = if data.is_unit() {
        None
    } else {
        Some(rhai::serde::from_dynamic(data).map_err(|_| Fail::from("data must be a map"))?)
    };
    let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
    to_dynamic(c.block(home.call_service(domain, service, &ids, data.as_ref()))?)
}

fn schedule(engine: &mut Engine) {
    engine.register_fn("schedule_list", || {
        with_ctx(|c| {
            let schedule = c.schedule()?;
            let now = jiff::Timestamp::now();
            let list: Vec<Value> = schedule
                .list()
                .iter()
                .map(|e| describe(schedule, e, now))
                .collect();
            to_dynamic(json!(list))
        })
    });
    engine.register_fn("schedule_timer", |seconds: i64, title: &str| {
        with_ctx(|c| timer(c, seconds, title))
    });
    engine.register_fn("set_timer", |seconds: i64, title: &str| {
        with_ctx(|c| timer(c, seconds, title))
    });
    engine.register_fn("schedule_reminder", |at: &str, text: &str| {
        with_ctx(|c| {
            let args = json!({"at": at, "text": text});
            entry(c, "schedule_reminder", &args, |s, now| {
                s.add_reminder(now, at, text)
            })
        })
    });
    engine.register_fn(
        "schedule_alarm",
        |time: &str, date: Dynamic, days: Array, title: &str| {
            with_ctx(|c| {
                let date = date.into_string().ok();
                let days: Vec<u8> = days
                    .iter()
                    .map(|d| d.as_int().ok().and_then(|d| u8::try_from(d).ok()))
                    .collect::<Option<_>>()
                    .ok_or_else(|| Fail::from("days are numbers 1 to 7"))?;
                let args = json!({"time": time, "date": date, "days": days, "title": title});
                entry(c, "schedule_alarm", &args, |s, now| {
                    s.add_alarm(now, time, date.as_deref(), &days, title)
                })
            })
        },
    );
    engine.register_fn("schedule_cancel", |id: i64| {
        with_ctx(|c| by_id(c, "schedule_cancel", id, |s, _, id| s.cancel(id)))
    });
    engine.register_fn("schedule_pause", |id: i64| {
        with_ctx(|c| by_id(c, "schedule_pause", id, |s, now, id| s.pause(now, id, true)))
    });
    engine.register_fn("schedule_resume", |id: i64| {
        with_ctx(|c| {
            by_id(c, "schedule_resume", id, |s, now, id| {
                s.pause(now, id, false)
            })
        })
    });
    engine.register_fn("schedule_sleep", |minutes: i64, title: &str| {
        with_ctx(|c| {
            let args = json!({"minutes": minutes, "title": title});
            entry(c, "schedule_sleep", &args, |s, now| {
                s.add_stop(now, minutes.saturating_mul(60), title)
            })
        })
    });
    engine.register_fn("schedule_stop", |seconds: i64, title: &str| {
        with_ctx(|c| {
            let args = json!({"seconds": seconds, "title": title});
            entry(c, "schedule_stop", &args, |s, now| {
                s.add_stop(now, seconds, title)
            })
        })
    });
    engine.register_fn("schedule_sleep_clear", || {
        with_ctx(|c| act(c, "schedule_sleep_clear", &json!({}), |s| s.clear_stop()))
    });
}

fn timer(c: &Ctx, seconds: i64, title: &str) -> Out {
    let args = json!({"seconds": seconds, "title": title});
    entry(c, "schedule_timer", &args, |s, now| {
        s.add_timer(now, seconds, title)
    })
}

fn by_id(
    c: &Ctx,
    name: &str,
    id: i64,
    change: impl FnOnce(&Schedule, jiff::Timestamp, u32) -> anyhow::Result<Entry>,
) -> Out {
    let id = u32::try_from(id).map_err(|_| Fail::from("id is required"))?;
    entry(c, name, &json!({ "id": id }), |s, now| change(s, now, id))
}

/// Changes the schedule and describes the entry changed.
fn entry(
    c: &Ctx,
    name: &str,
    args: &Value,
    change: impl FnOnce(&Schedule, jiff::Timestamp) -> anyhow::Result<Entry>,
) -> Out {
    let schedule = c.schedule()?;
    if c.host.dry_run {
        return dry(c, name, args);
    }
    let now = jiff::Timestamp::now();
    let entry = change(schedule, now).map_err(|e| Fail::from(format!("{e:#}")))?;
    to_dynamic(describe(schedule, &entry, now))
}

fn describe(schedule: &Schedule, e: &Entry, now: jiff::Timestamp) -> Value {
    let mut out = json!({
        "id": e.id,
        "kind": e.kind,
        "text": e.text,
        "at": schedule.local_time(e.at),
        "seconds_left": e.paused_left.unwrap_or((e.at - now.as_second()).max(0)),
    });
    if !e.days.is_empty() {
        out["weekdays"] = json!(e.days);
    }
    if e.paused_left.is_some() {
        out["paused"] = json!(true);
    }
    out
}

fn device(engine: &mut Engine) {
    engine.register_fn("player_play", |id: &str, url: &str, title: &str| {
        with_ctx(|c| play(c, id, url, title, 0))
    });
    engine.register_fn(
        "player_play",
        |id: &str, url: &str, title: &str, offset_ms: i64| {
            with_ctx(|c| play(c, id, url, title, offset_ms))
        },
    );
    engine.register_fn("device_player", || {
        with_ctx(|c| {
            c.schedule()?;
            let player = lock(&c.host.local.player).clone();
            player.map_or(Ok(Dynamic::UNIT), |p| {
                to_dynamic(json!({
                    "state": p.state, "stream_id": p.stream_id, "offset_ms": p.offset_ms,
                }))
            })
        })
    });
    engine.register_fn("player_pause", || {
        with_ctx(|c| {
            act(c, "player_pause", &json!({}), |s| {
                s.send(player_pause_directives())
            })
        })
    });
    engine.register_fn("player_stop", || {
        with_ctx(|c| {
            act(c, "player_stop", &json!({}), |s| {
                s.send(vec![audio_stop_directive()])
            })
        })
    });
    engine.register_fn("volume_get", || {
        with_ctx(|c| {
            c.schedule()?;
            let (level, muted) = crate::device::volume_now(&c.host.volume_data)
                .map_err(|e| Fail::from(format!("{e:#}")))?;
            to_dynamic(json!({ "level": level, "muted": muted }))
        })
    });
    engine.register_fn("volume_set", |level: i64| {
        with_ctx(|c| set_volume(c, level))
    });
    engine.register_fn("set_volume", |level: i64| {
        with_ctx(|c| set_volume(c, level))
    });
    engine.register_fn("volume_mute", |muted: bool| {
        with_ctx(|c| {
            let args = json!({ "muted": muted });
            act(c, "volume_mute", &args, |s| {
                s.send(vec![sound_mute_directive(muted)])
            })
            .map(drop)?;
            done(c, args)
        })
    });
    engine.register_fn("whisper_set", |on: bool| {
        with_ctx(|c| {
            act(c, "whisper_set", &json!({ "on": on }), |_| {
                c.host.local.whisper.store(on, Ordering::Relaxed);
                Ok(())
            })
        })
    });
    engine.register_fn("whisper_once", || {
        with_ctx(|c| {
            act(c, "whisper_once", &json!({}), |_| {
                c.host.local.whisper_once.store(true, Ordering::Relaxed);
                Ok(())
            })
        })
    });
    engine.register_fn("sound_noises", || {
        with_ctx(|c| {
            c.schedule()?;
            let noises: Vec<Value> = sounds::NOISES
                .iter()
                .map(|(key, name)| json!({"key": key, "name": name}))
                .collect();
            to_dynamic(json!(noises))
        })
    });
    engine.register_fn("sound_url", |key: &str| {
        with_ctx(|c| {
            c.schedule()?;
            if !sounds::NOISES.iter().any(|(k, _)| *k == key) {
                return Err(format!("no generated sound {key:?}").into());
            }
            let port = c
                .host
                .sound_port
                .ok_or_else(|| Fail::from("the sound server is not running"))?;
            Ok(Dynamic::from(format!("http://127.0.0.1:{port}/{key}.wav")))
        })
    });
}

fn play(c: &Ctx, id: &str, url: &str, title: &str, offset_ms: i64) -> Out {
    let offset = u64::try_from(offset_ms).unwrap_or_default();
    let args = json!({"id": id, "url": url, "title": title, "offset_ms": offset});
    act(c, "player_play", &args, |s| {
        s.send(vec![audio_play_directive(id, url, title, offset)])
    })
}

fn set_volume(c: &Ctx, level: i64) -> Out {
    if !(0..=MAX_VOLUME).contains(&level) {
        return Err(
            format!("volume goes from 0 to {MAX_VOLUME}, not {level}; ask the user again").into(),
        );
    }
    let args = json!({ "level": level });
    let level = u8::try_from(level).map_err(|_| Fail::from("level out of range"))?;
    act(c, "volume_set", &args, |s| {
        s.send(vec![sound_set_level_directive(level)])
    })
    .map(drop)?;
    done(c, args)
}

/// `out`, or the dry-run mark when nothing was done.
fn done(c: &Ctx, out: Value) -> Out {
    if c.host.dry_run {
        return to_dynamic(json!({ "dry_run": true }));
    }
    to_dynamic(out)
}

/// Acts on the speaker, or only logs `name` with its `args` in a dry run.
fn act(
    c: &Ctx,
    name: &str,
    args: &Value,
    action: impl FnOnce(&Schedule) -> anyhow::Result<()>,
) -> Out {
    let schedule = c.schedule()?;
    if c.host.dry_run {
        return dry(c, name, args);
    }
    action(schedule).map_err(|e| Fail::from(format!("{e:#}")))?;
    Ok(Dynamic::UNIT)
}

fn dry(c: &Ctx, name: &str, args: &Value) -> Out {
    c.log(&format!("{name} {args}: not done in a test"));
    to_dynamic(json!({ "dry_run": true }))
}

fn now(tz: &jiff::tz::TimeZone) -> Dynamic {
    let now = jiff::Timestamp::now().to_zoned_datetime(tz.clone());
    let mut map = Map::new();
    map.insert("unix".into(), now.timestamp().as_second().into());
    map.insert("unix_ms".into(), now.timestamp().as_millisecond().into());
    map.insert("date".into(), now.strftime("%Y-%m-%d").to_string().into());
    map.insert("time".into(), now.strftime("%H:%M:%S").to_string().into());
    map.insert("hour".into(), i64::from(now.hour()).into());
    map.insert("minute".into(), i64::from(now.minute()).into());
    map.insert(
        "weekday".into(),
        i64::from(now.weekday().to_monday_one_offset()).into(),
    );
    map.into()
}

fn json(value: &Dynamic) -> Result<Value, Fail> {
    rhai::serde::from_dynamic::<Value>(value)
}

fn to_dynamic(value: Value) -> Out {
    rhai::serde::to_dynamic(value)
}
