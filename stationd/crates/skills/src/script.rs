//! Scripts of the folders, run in a sandboxed engine. They reach the outside
//! only through host functions, and those only through what the tool `uses`.
//!
//! A script runs on a blocking thread; host functions find what it may reach in
//! a thread-local and wait there for the async calls they make, each bounded by
//! what is left of the deadline.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use rhai::{AST, CallFnOptions, Dynamic, Engine, EvalAltResult, Position, Scope};
use serde_json::{Map, Value, json};
use stationd_core::Speaker;
use stationd_helpers::text::cut;
use tokio::runtime::Handle;
use tokio::sync::Semaphore;

use crate::FileError;
use crate::folder::Folder;
use crate::host;
use crate::set::{Store, ToolSet};

const MAX_OPERATIONS: u64 = 10_000_000;
const MAX_STRING: usize = 1 << 20;
/// Of an array or a map, nested values counted.
const MAX_ITEMS: usize = 1 << 16;
const MAX_EXPR_DEPTH: usize = 32;
const MAX_CALL_LEVELS: usize = 24;
const MAX_HOST_CALLS: u32 = 32;
const MAX_LOG_LINES: usize = 20;
const MAX_LOG_CHARS: usize = 300;
/// What the model gets of a result or an error.
pub const MAX_RESULT_CHARS: usize = 8000;
/// Reading the clock on every operation would slow every script down.
const CLOCK_EVERY_OPS: u64 = 256;
pub const DEFINITION: &str = "definition";

/// Scripts at work at once.
static RUNS: Semaphore = Semaphore::const_new(if cfg!(test) { 64 } else { 8 });

static ENGINE: LazyLock<Engine> = LazyLock::new(|| {
    let mut engine = Engine::new();
    engine
        .set_max_operations(MAX_OPERATIONS)
        .set_max_expr_depths(MAX_EXPR_DEPTH, MAX_EXPR_DEPTH)
        .set_max_call_levels(MAX_CALL_LEVELS)
        .set_max_string_size(MAX_STRING)
        .set_max_array_size(MAX_ITEMS)
        .set_max_map_size(MAX_ITEMS)
        .disable_symbol("eval")
        .on_progress(|ops| {
            let over = ops % CLOCK_EVERY_OPS == 0 && with(|c| Ok(c.over())).unwrap_or(false);
            over.then_some(Dynamic::UNIT)
        })
        .on_print(note)
        .on_debug(|_, _, _| {});
    host::register(&mut engine);
    engine
});

/// A compiled file, with the functions of `lib.rhai`.
pub struct Script {
    file: String,
    ast: AST,
    /// Functions that are in `lib.rhai`, for the place of an error.
    shared: Vec<String>,
}

impl Script {
    pub fn lib(text: &str) -> Result<Self, FileError> {
        Self::compile("lib.rhai", text, None)
    }

    pub fn compile(file: &str, text: &str, lib: Option<&Self>) -> Result<Self, FileError> {
        let own = ENGINE.compile(text).map_err(|e| FileError {
            line: e.position().line(),
            ..FileError::new(file, e.err_type().to_string())
        })?;
        let Some(lib) = lib else {
            return Ok(Self {
                file: file.to_owned(),
                ast: own,
                shared: Vec::new(),
            });
        };
        let is_own = |name: &str| own.iter_functions().any(|f| f.name == name);
        let shared = lib.ast.iter_functions().map(|f| f.name.to_owned());
        Ok(Self {
            file: file.to_owned(),
            shared: shared.filter(|name| !is_own(name)).collect(),
            ast: lib.ast.clone_functions_only().merge(&own),
        })
    }

    pub fn has(&self, function: &str, arguments: usize) -> bool {
        self.ast
            .iter_functions()
            .any(|f| f.name == function && f.params.len() == arguments)
    }

    /// Where and why a run ended; what a script throws is for the model as it is.
    fn failure(&self, err: &EvalAltResult) -> Failure {
        let mut file = self.file.as_str();
        let mut at = err;
        while let EvalAltResult::ErrorInFunctionCall(name, _, inner, _) = at {
            file = if self.shared.contains(name) {
                "lib.rhai"
            } else {
                &self.file
            };
            at = inner;
        }
        let error = match at {
            EvalAltResult::ErrorTooManyOperations(_) => {
                format!("the script ran more than {MAX_OPERATIONS} operations")
            }
            EvalAltResult::ErrorTerminated(..) => "timed out".into(),
            EvalAltResult::ErrorRuntime(thrown, _) => thrown.to_string(),
            other => {
                let mut other = other.to_string();
                if let Some(position) = other.rfind(" (line ") {
                    other.truncate(position);
                }
                other
            }
        };
        Failure {
            error,
            file: Some(file.to_owned()),
            line: at.position().line(),
        }
    }
}

/// What a script may reach.
pub struct Job {
    pub set: Arc<ToolSet>,
    pub folder: Arc<Folder>,
    /// The file without `.rhai`.
    pub script: String,
    /// Connections and capabilities.
    pub may: Vec<String>,
    /// Home Assistant domains.
    pub domains: Vec<String>,
    pub speaker: Arc<dyn Speaker>,
    pub store: Store,
    pub limit: Duration,
}

/// What to run of a script.
pub enum Call {
    /// The whole of it.
    Tool(Map<String, Value>),
    Function(String, Vec<String>),
}

#[derive(Debug, PartialEq, Eq)]
pub struct Failure {
    pub error: String,
    pub file: Option<String>,
    pub line: Option<usize>,
}

impl From<String> for Failure {
    fn from(error: String) -> Self {
        Self {
            error,
            file: None,
            line: None,
        }
    }
}

pub struct Outcome {
    pub result: Result<Value, Failure>,
    pub logs: Vec<String>,
    /// A call to the outside failed on the way.
    pub cut_off: bool,
}

impl From<String> for Outcome {
    fn from(error: String) -> Self {
        Self {
            result: Err(error.into()),
            logs: Vec::new(),
            cut_off: false,
        }
    }
}

/// Tells the script to stop when nobody waits for it any more.
struct Waiting(Arc<AtomicBool>);

impl Drop for Waiting {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

pub async fn run(job: Job, call: Call) -> Outcome {
    let deadline = Instant::now() + job.limit;
    let Ok(Ok(permit)) = tokio::time::timeout(job.limit, RUNS.acquire()).await else {
        return Outcome {
            cut_off: true,
            ..Outcome::from("timed out".to_owned())
        };
    };
    let waiting = Waiting(Arc::default());
    let left = waiting.0.clone();
    let handle = Handle::current();
    let done = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        execute(Ctx::new(job, deadline, left, handle), call)
    });
    let out = done.await;
    drop(waiting);
    out.unwrap_or_else(|e| format!("the script failed: {e}").into())
}

fn execute(ctx: Ctx, call: Call) -> Outcome {
    let ctx = Rc::new(ctx);
    let folder = ctx.job.folder.clone();
    let Some(script) = folder.scripts.get(&ctx.job.script) else {
        return format!("no script {}.rhai", ctx.job.script).into();
    };
    CTX.with(|c| *c.borrow_mut() = Some(ctx.clone()));
    let result = evaluate(script, call);
    CTX.with(|c| c.borrow_mut().take());
    Outcome {
        result: result.map_err(|e| script.failure(&e)),
        logs: ctx.logs.take(),
        cut_off: ctx.cut_off.get(),
    }
}

fn evaluate(script: &Script, call: Call) -> Result<Value, Fail> {
    let mut scope = Scope::new();
    let out = match call {
        Call::Tool(args) => {
            scope.push_constant("args", rhai::serde::to_dynamic(args)?);
            ENGINE.eval_ast_with_scope::<Dynamic>(&mut scope, &script.ast)?
        }
        Call::Function(name, args) => {
            let options = CallFnOptions::new().eval_ast(false);
            let args: Vec<Dynamic> = args.into_iter().map(Dynamic::from).collect();
            ENGINE.call_fn_with_options(options, &mut scope, &script.ast, name, args)?
        }
    };
    if out.is_unit() {
        return Ok(json!({ "ok": true }));
    }
    rhai::serde::from_dynamic(&out)
}

/// A result as the model reads it: a string as it is, anything else as JSON.
pub fn shown(value: &Value) -> String {
    match value {
        Value::String(text) => cut(text, MAX_RESULT_CHARS),
        other => cut(&other.to_string(), MAX_RESULT_CHARS),
    }
}

thread_local! {
    /// The run on this thread, for the host functions of the shared engine.
    static CTX: RefCell<Option<Rc<Ctx>>> = const { RefCell::new(None) };
}

pub type Fail = Box<EvalAltResult>;

pub struct Ctx {
    pub job: Job,
    deadline: Instant,
    left: Arc<AtomicBool>,
    handle: Handle,
    logs: RefCell<Vec<String>>,
    calls: Cell<u32>,
    cut_off: Cell<bool>,
}

/// Calls `f` with the run on this thread.
pub fn with<T>(f: impl FnOnce(&Ctx) -> Result<T, Fail>) -> Result<T, Fail> {
    let ctx = CTX.with(|c| c.borrow().clone());
    f(&*ctx.ok_or_else(|| Fail::from("no script is running"))?)
}

/// Keeps a line for the log and for the panel.
pub fn note(line: &str) {
    let _ = with(|c| {
        let mut logs = c.logs.borrow_mut();
        if logs.len() < MAX_LOG_LINES {
            logs.push(cut(line, MAX_LOG_CHARS));
        }
        Ok(())
    });
}

impl Ctx {
    fn new(job: Job, deadline: Instant, left: Arc<AtomicBool>, handle: Handle) -> Self {
        Self {
            job,
            deadline,
            left,
            handle,
            logs: RefCell::default(),
            calls: Cell::default(),
            cut_off: Cell::default(),
        }
    }

    /// Whether it is too late to do anything.
    pub fn over(&self) -> bool {
        self.left.load(Ordering::Relaxed) || Instant::now() >= self.deadline
    }

    pub fn time_left(&self) -> Duration {
        self.deadline.saturating_duration_since(Instant::now())
    }

    /// Waits for a call to the outside, within the deadline.
    pub fn block<T>(&self, call: impl Future<Output = Result<T, String>>) -> Result<T, Fail> {
        self.calls.set(self.calls.get() + 1);
        if self.calls.get() > MAX_HOST_CALLS {
            return Err(format!("more than {MAX_HOST_CALLS} host calls").into());
        }
        let waited = async { tokio::time::timeout(self.time_left(), call).await };
        let done = match self.handle.block_on(waited) {
            Ok(done) => done.map_err(Fail::from),
            Err(_) => Err(EvalAltResult::ErrorTerminated(Dynamic::UNIT, Position::NONE).into()),
        };
        self.cut_off.set(self.cut_off.get() || done.is_err());
        done
    }
}

/// What a tool's `definition()` gives, laid over the manifest's.
pub fn defined(mut definition: Value, own: &Value) -> Result<Value, String> {
    if own.get("description").is_some_and(|d| !d.is_string()) {
        return Err("definition(): description must be a string".into());
    }
    if own
        .get("parameters")
        .is_some_and(|p| !p["properties"].is_object())
    {
        return Err("definition(): parameters must be an object schema".into());
    }
    for key in ["description", "parameters"] {
        if let Some(value) = own.get(key) {
            definition["function"][key] = value.clone();
        }
    }
    Ok(definition)
}
