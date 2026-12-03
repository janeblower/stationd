//! Tests of the built-in tools, each run as a script the way stationd runs
//! it, with the same inputs, results and errors the Rust tools had.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};

use super::rhai_tool::{self, Host};
use crate::config::{self, BUILTIN};
use crate::schedule::Schedule;

mod device;
mod music;
mod news;
mod radio;
mod weather;

/// Runs built-in tool `name` on `host`; the error is what the model reads.
pub(super) async fn call(name: &str, mut host: Host, args: Value) -> Result<Value, String> {
    let Some((package, script)) = config::builtin_script(name) else {
        return rust(name, &host, &args).await.map_err(|e| format!("{e:#}"));
    };
    let tool = BUILTIN
        .iter()
        .flat_map(|p| p.tools)
        .find(|t| t.name == name)
        .expect("a built-in tool");
    host.uses = tool.uses.iter().map(|u| (*u).to_owned()).collect();
    host.package = package.to_owned();
    host.builtin = true;
    let out = rhai_tool::run(host, script.to_owned(), args, Duration::from_secs(5)).await;
    out.result.map_err(|e| format!("{e:#}"))
}

fn schedule() -> Arc<Schedule> {
    Arc::new(Schedule::load(None, jiff::tz::TimeZone::UTC).unwrap())
}

fn device(schedule: &Arc<Schedule>) -> Host {
    Host {
        schedule: Some(schedule.clone()),
        ..Host::default()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn script_errors_reach_the_model_as_thrown() {
    let err = call("set_timer", device(&schedule()), json!({}))
        .await
        .unwrap_err();
    assert_eq!(err, "seconds is required");
}

async fn rust(name: &str, _host: &Host, _args: &Value) -> anyhow::Result<Value> {
    anyhow::bail!("{name} has no script")
}

#[test]
fn every_builtin_script_compiles() {
    for tool in BUILTIN.iter().flat_map(|p| p.tools) {
        if let Some(script) = tool.script {
            assert_eq!(rhai_tool::check(script), Ok(()), "{}", tool.name);
        }
    }
}
