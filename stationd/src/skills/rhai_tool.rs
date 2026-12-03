//! `rhai` tools: a user script run in a sandboxed engine. It reaches the
//! outside only through host functions, and those only through the
//! connections its tool `uses`, with auth added by stationd.
//!
//! The engine runs on a blocking thread; host functions wait there for the
//! async calls they make, each bounded by what is left of the deadline.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::future::Future;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rhai::{Dynamic, Engine, EvalAltResult, Map, Scope};
use serde_json::{Value, json};
use tokio::runtime::Handle;

use super::home::Home;
use super::{timers, volume, web};
use crate::config::RHAI_MAX_SCRIPT_BYTES;
use crate::schedule::Schedule;

const MAX_OPERATIONS: u64 = 1_000_000;
const MAX_EXPR_DEPTH: usize = 32;
const MAX_FUNCTION_EXPR_DEPTH: usize = 16;
const MAX_CALL_LEVELS: usize = 24;
const MAX_STRING_BYTES: usize = 64 << 10;
const MAX_ARRAY_ITEMS: usize = 4096;
const MAX_MAP_ITEMS: usize = 1024;
const MAX_HOST_CALLS: u32 = 32;
const MAX_HTTP_BYTES: u64 = 256 << 10;
const MAX_LOG_LINES: usize = 20;
const MAX_LOG_CHARS: usize = 300;
/// Reading the clock on every operation would slow every script down.
const CLOCK_EVERY_OPS: u64 = 256;

/// What a script may reach; the caller fills in only what the tool `uses`.
pub struct Host {
    pub apis: BTreeMap<String, web::Api>,
    pub home: Option<Arc<Home>>,
    pub schedule: Option<Arc<Schedule>>,
    pub tz: jiff::tz::TimeZone,
    /// Volume and timers are only logged: trying a tool from the panel must
    /// not act on the speaker.
    pub dry_run: bool,
}

pub struct Outcome {
    pub result: anyhow::Result<Value>,
    pub logs: Vec<String>,
    pub elapsed: Duration,
}

/// Compiles `script` as a run would, without running it.
pub fn check(script: &str) -> Result<(), String> {
    compile_error(script).map_or(Ok(()), |(error, _)| Err(error))
}

/// Why `script` does not compile, and on which line if the parser knows.
pub fn compile_error(script: &str) -> Option<(String, Option<usize>)> {
    if script.len() > RHAI_MAX_SCRIPT_BYTES {
        return Some((
            format!("the script is longer than {RHAI_MAX_SCRIPT_BYTES} bytes"),
            None,
        ));
    }
    let err = engine().compile(script).err()?;
    Some((err.to_string(), err.position().line()))
}

/// Runs `script` with `args` until it returns or `limit` runs out.
pub async fn run(host: Host, script: String, args: Value, limit: Duration) -> Outcome {
    let started = Instant::now();
    let handle = Handle::current();
    let deadline = started + limit;
    let joined =
        tokio::task::spawn_blocking(move || execute(host, &script, args, deadline, handle)).await;
    let (result, logs) =
        joined.unwrap_or_else(|e| (Err(anyhow::anyhow!("the script failed: {e}")), Vec::new()));
    Outcome {
        result,
        logs,
        elapsed: started.elapsed(),
    }
}

fn engine() -> Engine {
    let mut engine = Engine::new();
    engine
        .set_max_operations(MAX_OPERATIONS)
        .set_max_expr_depths(MAX_EXPR_DEPTH, MAX_FUNCTION_EXPR_DEPTH)
        .set_max_call_levels(MAX_CALL_LEVELS)
        .set_max_string_size(MAX_STRING_BYTES)
        .set_max_array_size(MAX_ARRAY_ITEMS)
        .set_max_map_size(MAX_MAP_ITEMS)
        .disable_symbol("eval");
    engine.on_print(|_| {}).on_debug(|_, _, _| {});
    engine
}

struct Ctx {
    host: Host,
    handle: Handle,
    deadline: Instant,
    logs: RefCell<Vec<String>>,
    calls: Cell<u32>,
}

type Fail = Box<EvalAltResult>;

impl Ctx {
    fn log(&self, text: &str) {
        let mut logs = self.logs.borrow_mut();
        if logs.len() < MAX_LOG_LINES {
            logs.push(cut(text, MAX_LOG_CHARS));
        }
    }

    /// Waits for a host call on this blocking thread, within the deadline.
    fn block<T>(&self, call: impl Future<Output = anyhow::Result<T>>) -> Result<T, Fail> {
        let n = self.calls.get() + 1;
        self.calls.set(n);
        if n > MAX_HOST_CALLS {
            return Err(format!("more than {MAX_HOST_CALLS} host calls").into());
        }
        let left = self.deadline.saturating_duration_since(Instant::now());
        match self
            .handle
            .block_on(async { tokio::time::timeout(left, call).await })
        {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(err)) => Err(format!("{err:#}").into()),
            Err(_) => Err("timed out".into()),
        }
    }

    fn api(&self, id: &str) -> Result<&web::Api, Fail> {
        self.host
            .apis
            .get(id)
            .ok_or_else(|| format!("connection {id} is not in the tool's uses").into())
    }

    fn home(&self) -> Result<&Home, Fail> {
        self.host
            .home
            .as_deref()
            .ok_or_else(|| "home_assistant is not in the tool's uses".into())
    }

    fn schedule(&self) -> Result<&Arc<Schedule>, Fail> {
        self.host
            .schedule
            .as_ref()
            .ok_or_else(|| "device is not in the tool's uses".into())
    }
}

fn execute(
    host: Host,
    script: &str,
    args: Value,
    deadline: Instant,
    handle: Handle,
) -> (anyhow::Result<Value>, Vec<String>) {
    let ctx = Rc::new(Ctx {
        host,
        handle,
        deadline,
        logs: RefCell::new(Vec::new()),
        calls: Cell::new(0),
    });
    let mut engine = engine();
    engine.on_progress(move |ops| {
        (ops % CLOCK_EVERY_OPS == 0 && Instant::now() >= deadline)
            .then(|| Dynamic::from("timed out"))
    });
    register(&mut engine, &ctx);
    let result = evaluate(&engine, script, args);
    drop(engine);
    let logs = ctx.logs.take();
    (result, logs)
}

fn evaluate(engine: &Engine, script: &str, args: Value) -> anyhow::Result<Value> {
    let ast = engine.compile(script).map_err(|e| anyhow::anyhow!("{e}"))?;
    let mut scope = Scope::new();
    let args = rhai::serde::to_dynamic(args).map_err(|e| anyhow::anyhow!("args: {e}"))?;
    scope.push_constant("args", args);
    let out = engine
        .eval_ast_with_scope::<Dynamic>(&mut scope, &ast)
        .map_err(|e| anyhow::anyhow!("{}", failure(&e)))?;
    Ok(result(out))
}

fn failure(err: &EvalAltResult) -> String {
    match err {
        EvalAltResult::ErrorTooManyOperations(_) => {
            format!("the script ran more than {MAX_OPERATIONS} operations")
        }
        EvalAltResult::ErrorTerminated(..) => "timed out".into(),
        other => other.to_string(),
    }
}

/// The script's value for the model: text as is, `()` as done, anything
/// else as JSON, cut like the results of other tools.
fn result(out: Dynamic) -> Value {
    let value = if out.is_unit() {
        json!({ "ok": true })
    } else if out.is_string() {
        Value::String(out.to_string())
    } else {
        rhai::serde::from_dynamic::<Value>(&out).unwrap_or_else(|_| Value::String(out.to_string()))
    };
    let shown = match &value {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    if shown.chars().count() > web::RESULT_MAX_CHARS {
        Value::String(format!("{}…", cut(&shown, web::RESULT_MAX_CHARS)))
    } else {
        value
    }
}

fn register(engine: &mut Engine, ctx: &Rc<Ctx>) {
    let c = ctx.clone();
    engine.on_print(move |text| c.log(text));
    let c = ctx.clone();
    engine.register_fn("log", move |text: &str| c.log(text));
    let c = ctx.clone();
    engine.register_fn("now", move || now(&c.host.tz));
    let c = ctx.clone();
    engine.register_fn(
        "http",
        move |id: &str, method: &str, path: &str, query: Map, body: Dynamic| {
            http(&c, id, method, path, query, body)
        },
    );
    let c = ctx.clone();
    engine.register_fn("ha_state", move |entity: &str| -> Result<Dynamic, Fail> {
        let home = c.home()?;
        let state = c.block(home.state_value(entity))?;
        to_dynamic(state)
    });
    let c = ctx.clone();
    engine.register_fn(
        "ha_call",
        move |domain: &str, service: &str, target: Dynamic, data: Dynamic| {
            ha_call(&c, domain, service, target, data)
        },
    );
    let c = ctx.clone();
    engine.register_fn("set_volume", move |level: i64| -> Result<Dynamic, Fail> {
        let args = json!({ "level": level });
        device(&c, "set_volume", &args, |s| {
            volume::call(
                s,
                std::path::Path::new(volume::QUASAR_DATA),
                "set_volume",
                &args,
            )
        })
    });
    let c = ctx.clone();
    engine.register_fn(
        "set_timer",
        move |seconds: i64, label: &str| -> Result<Dynamic, Fail> {
            let args = json!({ "seconds": seconds, "title": label });
            device(&c, "set_timer", &args, |s| {
                timers::call(s, "set_timer", &args)
            })
        },
    );
}

fn http(
    ctx: &Ctx,
    id: &str,
    method: &str,
    path: &str,
    query: Map,
    body: Dynamic,
) -> Result<Dynamic, Fail> {
    let api = ctx.api(id)?;
    let query: Vec<(String, String)> = query
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    let body = if body.is_unit() {
        None
    } else {
        Some(rhai::serde::from_dynamic::<Value>(&body)?)
    };
    let (status, body) = ctx.block(web::script_request(
        api,
        method,
        path,
        &query,
        body,
        MAX_HTTP_BYTES,
    ))?;
    let body = match body {
        Value::String(text) if text.len() > MAX_STRING_BYTES => {
            Value::String(cut(&text, MAX_STRING_BYTES / 4))
        }
        other => other,
    };
    to_dynamic(json!({ "status": status, "body": body }))
}

fn ha_call(
    ctx: &Ctx,
    domain: &str,
    service: &str,
    target: Dynamic,
    data: Dynamic,
) -> Result<Dynamic, Fail> {
    let home = ctx.home()?;
    let ids: Vec<String> = if target.is_string() {
        vec![target.to_string()]
    } else {
        rhai::serde::from_dynamic(&target)
            .map_err(|_| Fail::from("target is an entity id or a list of them"))?
    };
    let data: Option<serde_json::Map<String, Value>> = if data.is_unit() {
        None
    } else {
        Some(rhai::serde::from_dynamic(&data).map_err(|_| Fail::from("data must be a map"))?)
    };
    let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
    let out = ctx.block(home.call_service(domain, service, &ids, data.as_ref()))?;
    to_dynamic(out)
}

fn device(
    ctx: &Ctx,
    name: &str,
    args: &Value,
    act: impl FnOnce(&Arc<Schedule>) -> anyhow::Result<Value>,
) -> Result<Dynamic, Fail> {
    let schedule = ctx.schedule()?;
    if ctx.host.dry_run {
        ctx.log(&format!("{name} {args}: not done in a test"));
        return to_dynamic(json!({ "dry_run": true }));
    }
    let out = act(schedule).map_err(|e| Fail::from(format!("{e:#}")))?;
    to_dynamic(out)
}

fn now(tz: &jiff::tz::TimeZone) -> Dynamic {
    let now = jiff::Timestamp::now().to_zoned_datetime(tz.clone());
    let mut map = Map::new();
    map.insert("unix".into(), now.timestamp().as_second().into());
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

fn to_dynamic(value: Value) -> Result<Dynamic, Fail> {
    rhai::serde::to_dynamic(value)
}

fn cut(text: &str, max_chars: usize) -> String {
    text.chars().take(max_chars).collect()
}

#[cfg(test)]
mod tests;
