//! The functions scripts call.

use std::time::Duration;

use jiff::Timestamp;
use jiff::tz::TimeZone;
use rhai::{Array, Dynamic, Engine, Map};
use serde::Deserialize;
use serde_json::{Value, json};
use stationd_core::schedule::Entry;
use stationd_core::{By, Command, Done, Noise, Source, Stream};
use stationd_helpers::lock;
use stationd_helpers::text::normalize;
use stationd_providers::{ChatMessage, ModelRoute, Role};

use crate::connection::Link;
use crate::home::{Home, Service};
use crate::rss;
use crate::script::{Ctx, Fail, note, with};
use crate::set::ModelChoice;

const MAX_HTTP_BYTES: usize = 256 << 10;
const MAX_LEVEL: i64 = 10;
/// A store is for a little state between calls, such as the track playing.
const MAX_STORE_KEYS: usize = 64;
const MAX_STORE_BYTES: usize = 64 << 10;

type Out = Result<Dynamic, Fail>;

/// Registers each function under its name; the body gets the run and gives a
/// `Dynamic`.
macro_rules! functions {
    ($engine:ident, $c:ident; $($name:ident($($arg:ident: $of:ty),*) => $body:expr;)*) => {
        $($engine.register_fn(stringify!($name), |$($arg: $of),*| -> Out { with(|$c| $body) });)*
    };
}

pub fn register(engine: &mut Engine) {
    engine.register_fn("log", note);
    engine.register_fn("normalize", normalize);
    engine.register_fn("url_encode", url_encode);
    engine.register_fn("json_encode", |value: Dynamic| -> Result<String, Fail> {
        Ok(json_of(&value)?.to_string())
    });
    functions! { engine, c;
        now() => now(c);
        settings() => dynamic(&c.job.set.settings(&c.job.folder.id));
        store_get(key: &str) => match lock(&c.job.store).get(key) {
            Some(value) => dynamic(value),
            None => Ok(Dynamic::UNIT),
        };
        store_set(key: &str, value: Dynamic) => store_set(c, key, &value);

        http(id: &str, method: &str, path: &str, query: Map, body: Dynamic) =>
            http(c, id, method, path, query, Map::new(), &body);
        http(id: &str, method: &str, path: &str, query: Map, headers: Map, body: Dynamic) =>
            http(c, id, method, path, query, headers, &body);
        connection_error(id: &str) => {
            allowed(c, id)?;
            Ok(c.job.set.trouble(&c.job.folder, id).map_or(Dynamic::UNIT, Dynamic::from))
        };
        rss(id: &str, urls: Array) => {
            let Link::Http(api) = link(c, id)? else { return Err(format!("{id} is not http").into()) };
            let urls = strings(urls, "urls")?;
            dynamic(&c.block(async { Ok(rss::fetch(api, &urls, c.time_left()).await) })?)
        };
        ask_model(ask: Map) => ask_model(c, ask);
        ask_alice(text: &str, timeout_ms: i64) => ask_alice(c, text, timeout_ms);

        ha_state(entity: &str) => dynamic(&c.block(home(c)?.state(entity))?);
        ha_entities() => {
            let entities = c.block(home(c)?.entities())?;
            rhai::serde::to_dynamic(&*entities)
        };
        ha_services(domain: &str) => dynamic(&c.block(home(c)?.services(domain))?);
        ha_domains() => dynamic(&json!(c.job.domains));
        ha_call(domain: &str, service: &str, target: Dynamic, data: Dynamic) =>
            ha_call(c, domain, service, target, data, false);
        ha_ask(domain: &str, service: &str, target: Dynamic, data: Dynamic) =>
            ha_call(c, domain, service, target, data, true);
    }
    schedule(engine);
    player(engine);
    sound(engine);
}

fn schedule(engine: &mut Engine) {
    functions! { engine, c;
        schedule_list() => {
            allowed(c, "device")?;
            let entries = c.job.speaker.state().entries;
            let tz = c.job.set.time_zone();
            let list: Vec<Value> = entries.iter().map(|e| describe(e, &tz)).collect();
            dynamic(&json!(list))
        };
        schedule_timer(seconds: i64, title: &str) =>
            act(c, Command::AddTimer { seconds, title: title.into() });
        schedule_reminder(at: &str, text: &str) =>
            act(c, Command::AddReminder { at: at.into(), text: text.into() });
        schedule_alarm(time: &str, date: Dynamic, days: Array, title: &str) => {
            let days = days.iter().map(|d| u8::try_from(d.as_int().ok()?).ok());
            let days = days.collect::<Option<_>>().ok_or("days are numbers 1 to 7")?;
            let date = date.into_string().ok();
            act(c, Command::AddAlarm { time: time.into(), date, days, title: title.into() })
        };
        schedule_cancel(id: i64) => act(c, Command::Cancel(entry_id(id)?));
        schedule_pause(id: i64) => act(c, Command::PauseEntry(entry_id(id)?, true));
        schedule_resume(id: i64) => act(c, Command::PauseEntry(entry_id(id)?, false));
        schedule_stop(seconds: i64, title: &str) =>
            act(c, Command::AddStop { seconds, title: title.into() });
        schedule_sleep(minutes: i64, title: &str) =>
            act(c, Command::AddStop { seconds: minutes.saturating_mul(60), title: title.into() });
        schedule_sleep_clear() => act(c, Command::ClearStop);
    }
}

fn player(engine: &mut Engine) {
    functions! { engine, c;
        player_play(id: &str, url: &str, title: &str) => play(c, id, url, title, 0);
        player_play(id: &str, url: &str, title: &str, offset_ms: i64) =>
            play(c, id, url, title, offset_ms);
        player_noise(kind: &str, title: &str) => {
            let noise = match kind {
                "white" => Noise::White,
                "pink" => Noise::Pink,
                "brown" => Noise::Brown,
                "rain" => Noise::Rain,
                "sea" => Noise::Sea,
                _ => return Err(format!("no noise {kind:?}").into()),
            };
            act(c, Command::Play(Stream::new(fresh_id(), Source::Noise(noise), title)))
        };
        player_pause() => act(c, Command::Pause);
        player_stop() => act(c, Command::StopPlayer);
        device_player() => {
            allowed(c, "device")?;
            c.job.speaker.state().now.map_or(Ok(Dynamic::UNIT), |now| {
                let state = if now.playing { "playing" } else { "paused" };
                dynamic(&json!({"state": state, "stream_id": now.id, "title": now.title,
                    "offset_ms": now.position_ms}))
            })
        };
    }
}

fn sound(engine: &mut Engine) {
    functions! { engine, c;
        volume_get() => {
            allowed(c, "device")?;
            let state = c.job.speaker.state();
            dynamic(&json!({"level": state.volume, "muted": state.muted}))
        };
        volume_set(level: i64) => {
            let level = u8::try_from(level).ok().filter(|l| i64::from(*l) <= MAX_LEVEL).ok_or_else(|| {
                format!("volume goes from 0 to {MAX_LEVEL}, not {level}; ask the user again")
            })?;
            act(c, Command::Volume(level))
        };
        volume_mute(muted: bool) => {
            act(c, Command::Mute(muted)).map(drop)?;
            dynamic(&json!({"muted": muted}))
        };
        volume_cap(level: Dynamic) => {
            let cap = if level.is_unit() { None } else {
                Some(level.as_int().ok().and_then(|l| u8::try_from(l).ok()).ok_or("a level is 0 to 10")?)
            };
            act(c, Command::VolumeCap(cap))
        };
        whisper_set(on: bool) => act(c, Command::Whisper(on));
        whisper_once() => act(c, Command::WhisperOnce);
        speech_mode(percent: i64, whisper: bool) => {
            let percent = u8::try_from(percent).map_err(|_| "percent is 0 to 100")?.min(100);
            act(c, Command::SpeechMode { percent, whisper })
        };
    }
}

fn allowed(c: &Ctx, id: &str) -> Result<(), Fail> {
    if c.job.may.iter().any(|used| used == id) {
        return Ok(());
    }
    Err(format!("{id} is not in the tool's uses").into())
}

fn link<'a>(c: &'a Ctx, id: &str) -> Result<&'a Link, Fail> {
    allowed(c, id)?;
    Ok(c.job.set.link(id)?)
}

/// The first Home Assistant among what the tool uses, or why it has none.
fn home(c: &Ctx) -> Result<&Home, Fail> {
    const BUILT_IN: &str = "home_assistant";
    let links = c.job.may.iter().filter_map(|id| c.job.set.link(id).ok());
    let mut homes = links.filter_map(|link| match link {
        Link::Home(home) => Some(home),
        _ => None,
    });
    match homes.next() {
        Some(home) => Ok(home),
        None => Err(match link(c, BUILT_IN) {
            Err(why) => why,
            Ok(_) => format!("{BUILT_IN} is no Home Assistant").into(),
        }),
    }
}

/// Does it on the speaker, unless nobody waits for the script any more.
fn act(c: &Ctx, command: Command) -> Out {
    allowed(c, "device")?;
    if c.over() {
        return Err("timed out".into());
    }
    match c.job.speaker.run(command, By::Skill)? {
        Done::Nothing => Ok(Dynamic::UNIT),
        Done::Level(level) => dynamic(&json!({ "level": level })),
        Done::Entry(entry) => dynamic(&describe(&entry, &c.job.set.time_zone())),
    }
}

fn play(c: &Ctx, id: &str, url: &str, title: &str, offset_ms: i64) -> Out {
    let source = Source::Url {
        url: url.to_owned(),
        hls: url.contains(".m3u8"),
    };
    let stream = Stream {
        offset_ms: u64::try_from(offset_ms).unwrap_or_default(),
        ..Stream::new(id, source, title)
    };
    act(c, Command::Play(stream))
}

fn fresh_id() -> String {
    format!("stationd-noise-{}", Timestamp::now().as_millisecond())
}

fn entry_id(id: i64) -> Result<u32, Fail> {
    u32::try_from(id).map_err(|_| "id is a number from list_timers".into())
}

fn describe(e: &Entry, tz: &TimeZone) -> Value {
    let at = Timestamp::from_second(e.at).unwrap_or_default();
    let at = at
        .to_zoned_datetime(tz.clone())
        .strftime("%Y-%m-%dT%H:%M:%S");
    let left = (e.at - Timestamp::now().as_second()).max(0);
    let mut out = json!({
        "id": e.id,
        "kind": e.kind,
        "text": e.text,
        "at": at.to_string(),
        "seconds_left": e.paused_left.unwrap_or(left),
    });
    if !e.days.is_empty() {
        out["weekdays"] = json!(e.days);
    }
    if e.paused_left.is_some() {
        out["paused"] = json!(true);
    }
    out
}

fn now(c: &Ctx) -> Out {
    let now = Timestamp::now().to_zoned_datetime(c.job.set.time_zone());
    dynamic(&json!({
        "unix": now.timestamp().as_second(),
        "unix_ms": now.timestamp().as_millisecond(),
        "date": now.strftime("%Y-%m-%d").to_string(),
        "time": now.strftime("%H:%M:%S").to_string(),
        "hour": now.hour(),
        "minute": now.minute(),
        "weekday": now.weekday().to_monday_one_offset(),
    }))
}

fn store_set(c: &Ctx, key: &str, value: &Dynamic) -> Out {
    let mut store = lock(&c.job.store);
    if value.is_unit() {
        store.remove(key);
        return Ok(Dynamic::UNIT);
    }
    let value = json_of(value)?;
    if value.to_string().len() > MAX_STORE_BYTES {
        return Err(format!("a stored value is limited to {MAX_STORE_BYTES} bytes").into());
    }
    if !store.contains_key(key) && store.len() >= MAX_STORE_KEYS {
        return Err(format!("a store holds at most {MAX_STORE_KEYS} keys").into());
    }
    store.insert(key.to_owned(), value);
    Ok(Dynamic::UNIT)
}

fn http(
    c: &Ctx,
    id: &str,
    method: &str,
    path: &str,
    query: Map,
    headers: Map,
    body: &Dynamic,
) -> Out {
    let Link::Http(api) = link(c, id)? else {
        return Err(format!("{id} is not http").into());
    };
    let pairs = |map: Map| -> Vec<(String, String)> {
        map.into_iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    };
    let body = if body.is_unit() {
        None
    } else {
        Some(json_of(body)?)
    };
    let query = pairs(query);
    let own = c.job.set.connection(id).map(|c| c.headers().to_vec());
    let headers = [own.unwrap_or_default(), pairs(headers)].concat();
    let (status, body) = c.block(async {
        let call = api.call(method, path, &query, &headers, body, MAX_HTTP_BYTES);
        call.await.map_err(|e| format!("{e:#}"))
    })?;
    dynamic(&json!({ "status": status, "body": body }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AskModel {
    model: Option<ModelChoice>,
    #[serde(default)]
    system: String,
    text: String,
    #[serde(default)]
    max_tokens: Option<u32>,
    #[serde(default)]
    timeout_ms: Option<u64>,
}

fn ask_model(c: &Ctx, ask: Map) -> Out {
    allowed(c, "model")?;
    let ask: AskModel = rhai::serde::from_dynamic(&ask.into())?;
    let model = ask.model.ok_or("модель не выбрана")?;
    let mut extra = serde_json::Map::new();
    if let Some(max) = ask.max_tokens {
        extra.insert("max_tokens".into(), max.into());
    }
    let route = ModelRoute {
        provider: model.provider,
        model: model.model,
        wire: None,
        extra,
        timeout_ms: ask.timeout_ms,
    };
    let mut messages = vec![ChatMessage::new(Role::User, ask.text)];
    if !ask.system.is_empty() {
        messages.insert(0, ChatMessage::new(Role::System, ask.system));
    }
    let engines = c.job.set.engines()?;
    let answer = c.block(async {
        let answer = engines.chat(&route, &messages, &[], &mut |_| {}).await;
        answer.map_err(|e| format!("{}: {e}", route.key()))
    })?;
    answered(&answer.text)
}

fn ask_alice(c: &Ctx, text: &str, timeout_ms: i64) -> Out {
    allowed(c, "alice")?;
    let within = Duration::from_millis(u64::try_from(timeout_ms).unwrap_or_default());
    let cloud = c.job.set.cloud()?;
    let asked = cloud.ask(text, false, within.min(c.time_left()));
    let reply = c.block(async { asked.await.map_err(|e| e.to_string()) })?;
    answered(&reply.text)
}

fn answered(text: &str) -> Out {
    match text.trim() {
        "" => Err("the answer is empty".into()),
        text => Ok(text.to_owned().into()),
    }
}

/// `target` is `()`, an entity or a list of them.
fn ha_call(
    c: &Ctx,
    domain: &str,
    service: &str,
    target: Dynamic,
    data: Dynamic,
    answer: bool,
) -> Out {
    let targets = if target.is_unit() {
        None
    } else if target.is_string() {
        Some(vec![target.to_string()])
    } else {
        let list = target
            .into_array()
            .map_err(|_| "target is an entity or a list")?;
        Some(strings(list, "target")?)
    };
    let data = match json_of(&data)? {
        Value::Null => serde_json::Map::new(),
        Value::Object(data) => data,
        _ => return Err("data must be a map".into()),
    };
    let service = Service {
        domain,
        name: service,
        targets,
        data,
        answer,
    };
    dynamic(&c.block(home(c)?.call(&c.job.domains, service))?)
}

fn strings(list: Array, what: &str) -> Result<Vec<String>, Fail> {
    let texts = list.into_iter().map(|item| item.into_string().ok());
    let texts: Option<Vec<String>> = texts.collect();
    texts.ok_or_else(|| format!("{what} must be strings").into())
}

fn url_encode(text: &str) -> String {
    let pairs = [("", text)];
    let url = reqwest::Url::parse_with_params("http://x/", pairs);
    // The query is `=<text>`, with `+` for a space, which a path does not know.
    let query = url.ok().and_then(|u| u.query().map(str::to_owned));
    let query = query.unwrap_or_default();
    query.trim_start_matches('=').replace('+', "%20")
}

fn json_of(value: &Dynamic) -> Result<Value, Fail> {
    rhai::serde::from_dynamic(value)
}

fn dynamic(value: &Value) -> Out {
    rhai::serde::to_dynamic(value)
}
