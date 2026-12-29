//! `rhai` tools: a script run in a sandboxed engine. It reaches the outside
//! only through host functions, and those only through the connections its
//! tool `uses`, with auth added by stationd. The built-in tools are such
//! scripts too, with looser size limits.
//!
//! A script may define `fn definition()`: the description and parameters
//! it returns replace those of the tool's config, so they can follow the
//! connections and settings; what it throws keeps the tool off offer.
//!
//! The engines and compiled scripts are kept for the life of the process.
//! A script runs on a blocking thread; host functions find what it may
//! reach in a thread-local and wait there for the async calls they make,
//! each bounded by what is left of the deadline.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use rhai::{AST, CallFnOptions, Dynamic, Engine, EvalAltResult, Scope};
use serde_json::{Value, json};
use tokio::runtime::Handle;

use super::Local;
use super::home::Home;
use super::web;
use crate::legacy::config::RHAI_MAX_SCRIPT_BYTES;
use crate::rss::Rss;
use stationd_core::legacy::Speaker;
use stationd_core::legacy::schedule::Schedule;
use stationd_helpers::legacy::web::Api;

mod host;

/// How far a script may go before it is stopped.
struct Limits {
    operations: u64,
    strings: usize,
    arrays: usize,
    maps: usize,
}

const USER: Limits = Limits {
    operations: 1_000_000,
    strings: 64 << 10,
    arrays: 4096,
    maps: 1024,
};
/// A Home Assistant with thousands of entities must still be searchable.
const BUILTIN: Limits = Limits {
    operations: 10_000_000,
    strings: 1 << 20,
    arrays: 1 << 16,
    maps: 1 << 16,
};
const MAX_EXPR_DEPTH: usize = 32;
const MAX_FUNCTION_EXPR_DEPTH: usize = 16;
const MAX_CALL_LEVELS: usize = 24;
const MAX_HOST_CALLS: u32 = 32;
const MAX_LOG_LINES: usize = 20;
const MAX_LOG_CHARS: usize = 300;
/// Reading the clock on every operation would slow every script down.
const CLOCK_EVERY_OPS: u64 = 256;
/// Compiled scripts kept; edits in the panel would otherwise pile up.
const MAX_CACHED_SCRIPTS: usize = 128;
const DEFINITION: &str = "definition";

/// What a script may reach; the caller fills in only what the tool `uses`.
pub struct Host {
    pub uses: Vec<String>,
    pub apis: BTreeMap<String, Api>,
    pub home: Option<Arc<Home>>,
    pub schedule: Option<Arc<Schedule>>,
    pub speaker: Option<Arc<dyn Speaker>>,
    pub tz: jiff::tz::TimeZone,
    /// Speaker actions are only logged: trying a tool from the panel must
    /// not act on the speaker.
    pub dry_run: bool,
    /// Settings of the built-in connections in `uses`.
    pub connections: BTreeMap<String, Value>,
    pub rss: Option<Arc<Rss>>,
    /// Settings of the enabled skills, by id.
    pub settings: BTreeMap<String, Value>,
    pub local: Arc<Local>,
    pub sound_port: Option<u16>,
    /// Where maind keeps the volume it last set.
    pub volume_data: PathBuf,
    /// The package whose store the script reads and writes.
    pub package: String,
    /// A built-in tool: looser limits, results uncut.
    pub builtin: bool,
}

impl Default for Host {
    fn default() -> Self {
        Self {
            uses: Vec::new(),
            apis: BTreeMap::new(),
            home: None,
            schedule: None,
            speaker: None,
            tz: jiff::tz::TimeZone::UTC,
            dry_run: false,
            connections: BTreeMap::new(),
            rss: None,
            settings: BTreeMap::new(),
            local: Arc::default(),
            sound_port: None,
            volume_data: PathBuf::from(stationd_core::legacy::device::QUASAR_DATA),
            package: String::new(),
            builtin: false,
        }
    }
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
    let err = engine(false).compile(script).err()?;
    Some((err.to_string(), err.position().line()))
}

/// Runs `script` with `args` until it returns or `limit` runs out.
pub async fn run(host: Host, script: String, args: Value, limit: Duration) -> Outcome {
    start(host, limit, move |builtin| evaluate(builtin, &script, args)).await
}

/// What the script's `fn definition()` returns, if it has one.
pub async fn define(host: Host, script: String, limit: Duration) -> Option<anyhow::Result<Value>> {
    let builtin = host.builtin;
    let ast = match compiled(builtin, &script) {
        Ok(ast) => ast,
        Err(err) => return Some(Err(err)),
    };
    if !ast
        .iter_functions()
        .any(|f| f.name == DEFINITION && f.params.is_empty())
    {
        return None;
    }
    let out = start(host, limit, move |builtin| {
        let options = CallFnOptions::new().eval_ast(false);
        let out = engine(builtin)
            .call_fn_with_options::<Dynamic>(options, &mut Scope::new(), &ast, DEFINITION, ())
            .map_err(|e| anyhow::anyhow!("{}", failure(&e, builtin)))?;
        rhai::serde::from_dynamic::<Value>(&out).map_err(|e| anyhow::anyhow!("definition: {e}"))
    })
    .await;
    Some(out.result)
}

async fn start(
    host: Host,
    limit: Duration,
    body: impl FnOnce(bool) -> anyhow::Result<Value> + Send + 'static,
) -> Outcome {
    let started = Instant::now();
    let handle = Handle::current();
    let deadline = started + limit;
    let joined = tokio::task::spawn_blocking(move || execute(host, deadline, handle, body)).await;
    let (result, logs) =
        joined.unwrap_or_else(|e| (Err(anyhow::anyhow!("the script failed: {e}")), Vec::new()));
    Outcome {
        result,
        logs,
        elapsed: started.elapsed(),
    }
}

fn engine(builtin: bool) -> &'static Engine {
    static ENGINES: OnceLock<[Engine; 2]> = OnceLock::new();
    &ENGINES.get_or_init(|| [build(&USER), build(&BUILTIN)])[usize::from(builtin)]
}

fn build(limits: &Limits) -> Engine {
    let mut engine = Engine::new();
    engine
        .set_max_operations(limits.operations)
        .set_max_expr_depths(MAX_EXPR_DEPTH, MAX_FUNCTION_EXPR_DEPTH)
        .set_max_call_levels(MAX_CALL_LEVELS)
        .set_max_string_size(limits.strings)
        .set_max_array_size(limits.arrays)
        .set_max_map_size(limits.maps)
        .disable_symbol("eval");
    engine.on_progress(|ops| {
        let late = ops % CLOCK_EVERY_OPS == 0
            && CTX.with(|c| {
                c.borrow()
                    .as_ref()
                    .is_some_and(|c| Instant::now() >= c.deadline)
            });
        late.then(|| Dynamic::from("timed out"))
    });
    engine
        .on_print(|text| {
            let _ = with_ctx(|c| {
                c.log(text);
                Ok(())
            });
        })
        .on_debug(|_, _, _| {});
    host::register(&mut engine);
    engine
}

/// The compiled `script`, compiled once per engine.
fn compiled(builtin: bool, script: &str) -> anyhow::Result<Arc<AST>> {
    type Cache = Mutex<HashMap<(bool, String), Arc<AST>>>;
    static CACHE: OnceLock<Cache> = OnceLock::new();
    let cache = CACHE.get_or_init(Cache::default);
    let key = (builtin, script.to_owned());
    if let Some(ast) = cache
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&key)
    {
        return Ok(ast.clone());
    }
    let ast = Arc::new(
        engine(builtin)
            .compile(script)
            .map_err(|e| anyhow::anyhow!("{e}"))?,
    );
    let mut cache = cache.lock().unwrap_or_else(PoisonError::into_inner);
    if cache.len() >= MAX_CACHED_SCRIPTS {
        cache.clear();
    }
    cache.insert(key, ast.clone());
    Ok(ast)
}

thread_local! {
    /// The run on this thread, for the host functions of the shared engines.
    static CTX: RefCell<Option<Rc<Ctx>>> = const { RefCell::new(None) };
}

struct Ctx {
    host: Host,
    handle: Handle,
    deadline: Instant,
    logs: RefCell<Vec<String>>,
    calls: Cell<u32>,
}

type Fail = Box<EvalAltResult>;

fn with_ctx<T>(f: impl FnOnce(&Ctx) -> Result<T, Fail>) -> Result<T, Fail> {
    let ctx = CTX
        .with(|c| c.borrow().clone())
        .ok_or_else(|| Fail::from("no script is running"))?;
    f(&ctx)
}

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

    fn used(&self, id: &str) -> Result<(), Fail> {
        if self.host.uses.iter().any(|u| u == id) {
            Ok(())
        } else {
            Err(format!("connection {id} is not in the tool's uses").into())
        }
    }

    fn api(&self, id: &str) -> Result<&Api, Fail> {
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

    fn speaker(&self) -> Result<&dyn Speaker, Fail> {
        self.host
            .speaker
            .as_deref()
            .ok_or_else(|| "device is not in the tool's uses".into())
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
    deadline: Instant,
    handle: Handle,
    body: impl FnOnce(bool) -> anyhow::Result<Value>,
) -> (anyhow::Result<Value>, Vec<String>) {
    let builtin = host.builtin;
    let ctx = Rc::new(Ctx {
        host,
        handle,
        deadline,
        logs: RefCell::new(Vec::new()),
        calls: Cell::new(0),
    });
    CTX.with(|c| *c.borrow_mut() = Some(ctx.clone()));
    let result = body(builtin);
    CTX.with(|c| c.borrow_mut().take());
    let logs = ctx.logs.take();
    (result, logs)
}

fn evaluate(builtin: bool, script: &str, args: Value) -> anyhow::Result<Value> {
    let ast = compiled(builtin, script)?;
    let mut scope = Scope::new();
    let args = rhai::serde::to_dynamic(args).map_err(|e| anyhow::anyhow!("args: {e}"))?;
    scope.push_constant("args", args);
    let out = engine(builtin)
        .eval_ast_with_scope::<Dynamic>(&mut scope, &ast)
        .map_err(|e| anyhow::anyhow!("{}", failure(&e, builtin)))?;
    Ok(result(out, !builtin))
}

fn failure(err: &EvalAltResult, builtin: bool) -> String {
    match err {
        EvalAltResult::ErrorTooManyOperations(_) => {
            let limit = if builtin { &BUILTIN } else { &USER }.operations;
            format!("the script ran more than {limit} operations")
        }
        EvalAltResult::ErrorTerminated(..) => "timed out".into(),
        // What a script throws is meant for the model as it is.
        EvalAltResult::ErrorInFunctionCall(_, _, inner, _) => failure(inner, builtin),
        EvalAltResult::ErrorRuntime(thrown, _) => thrown.to_string(),
        other => other.to_string(),
    }
}

/// The script's value for the model: text as is, `()` as done, anything
/// else as JSON, cut like the results of other tools when `cut`.
fn result(out: Dynamic, cut_long: bool) -> Value {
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
    if cut_long && shown.chars().count() > web::RESULT_MAX_CHARS {
        Value::String(format!("{}…", cut(&shown, web::RESULT_MAX_CHARS)))
    } else {
        value
    }
}

fn cut(text: &str, max_chars: usize) -> String {
    text.chars().take(max_chars).collect()
}

#[cfg(test)]
mod tests;
