//! Tests of the built-in tools. Each runs the tool the way a user package
//! made from it would: the built-in package exported, imported as a user
//! package with its tools renamed, and the copy's script run with the
//! limits of a user tool. The same scripts run as built-in tools in the
//! tests of `Skills`.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};

use super::rhai_tool::{self, Host};
use super::view;
use crate::config::{self, BUILTIN, Implementation, Plugin, Tool};
use crate::schedule::Schedule;

mod device;
mod lists;
mod music;
mod news;
mod radio;
mod weather;

/// Built-in package `id` exported and imported as user package `my_<id>`,
/// its tools and skills renamed `my_<name>`.
pub(super) fn copy(id: &str) -> (String, Plugin) {
    let mine = |name: &str| format!("my_{name}");
    let package = config::builtin_package(id).expect("a built-in package");
    let mut manifest = serde_json::to_value(package).expect("a manifest");
    let m = manifest.as_object_mut().expect("an object");
    m.remove("builtin");
    m.insert("id".into(), json!(mine(id)));
    for key in ["tools", "skills"] {
        if let Some(Value::Object(items)) = m.remove(key) {
            let renamed = items.into_iter().map(|(k, v)| (mine(&k), v)).collect();
            m.insert(key.into(), Value::Object(renamed));
        }
    }
    for skill in m["skills"]
        .as_object_mut()
        .into_iter()
        .flat_map(|s| s.values_mut())
    {
        for tool in skill["tools"].as_array_mut().into_iter().flatten() {
            *tool = json!(mine(tool.as_str().unwrap_or_default()));
        }
    }
    config::parse_manifest(manifest).expect("an importable manifest")
}

/// The copy of built-in tool `name` and the package it is in.
fn copied(name: &str) -> (String, Tool, String) {
    let (package, _) = config::builtin_tool(name).expect("a built-in tool");
    let (id, plugin) = copy(&package.id);
    let tool = plugin.tools[&format!("my_{name}")].clone();
    let Implementation::Rhai(spec) = &tool.implementation else {
        panic!("{name} is not a script");
    };
    let script = spec.script.clone();
    (id, tool, script)
}

fn hosted(mut host: Host, package: String, tool: &Tool) -> Host {
    host.uses = tool.uses.clone();
    host.package = package;
    host.builtin = false;
    host
}

/// Runs the copy of built-in tool `name` on `host`; the error is what the
/// model reads.
pub(super) async fn call(name: &str, host: Host, args: Value) -> Result<Value, String> {
    let (package, tool, script) = copied(name);
    let host = hosted(host, package, &tool);
    let out = rhai_tool::run(host, script, args, Duration::from_secs(5)).await;
    out.result.map_err(|e| format!("{e:#}"))
}

/// What the copy of built-in tool `name` defines itself as on `host`.
pub(super) async fn define(name: &str, host: Host) -> Result<Value, String> {
    let (package, tool, script) = copied(name);
    let host = hosted(host, package, &tool);
    match rhai_tool::define(host, script, Duration::from_secs(5)).await {
        Some(out) => out.map_err(|e| format!("{e:#}")),
        None => Err(format!("{name} has no definition()")),
    }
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

#[test]
fn every_builtin_package_loads_and_its_scripts_compile() {
    let ids: Vec<&str> = BUILTIN.iter().map(|b| b.id.as_str()).collect();
    assert_eq!(
        ids,
        [
            "home_assistant",
            "weather",
            "news",
            "radio",
            "music",
            "search",
            "device"
        ]
    );
    for b in BUILTIN.iter() {
        for (name, tool) in &b.plugin.tools {
            if let Implementation::Rhai(spec) = &tool.implementation {
                assert_eq!(rhai_tool::check(&spec.script), Ok(()), "{name}");
            }
        }
        if let Some(check) = &b.meta.connection.check {
            assert_eq!(rhai_tool::check(check), Ok(()), "{} check", b.id);
        }
    }
}

/// Per-call cost of a built-in tool as a script: `cargo test --release
/// overhead -- --ignored --nocapture`, also on the speaker.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn overhead() {
    let schedule = schedule();
    let _rx = schedule.subscribe();
    let time = |n: u32, name: &'static str, args: Value| {
        let schedule = schedule.clone();
        async move {
            let mut took = Vec::new();
            for _ in 0..n {
                let started = std::time::Instant::now();
                call(name, device(&schedule), args.clone()).await.unwrap();
                took.push(started.elapsed());
            }
            took.sort();
            took[took.len() / 2]
        }
    };
    let first = time(1, "list_timers", json!({})).await;
    let list = time(200, "list_timers", json!({})).await;
    let started = std::time::Instant::now();
    for _ in 0..200 {
        std::hint::black_box(schedule.list());
    }
    let direct = started.elapsed() / 200;
    let set = time(200, "set_volume", json!({"percent": 45})).await;
    println!(
        "first call {first:?}; list_timers median {list:?} (Rust {direct:?}); set_volume {set:?}"
    );
}
