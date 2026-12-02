//! Timer and reminder tools over the [`Schedule`].

use std::sync::Arc;

use anyhow::Context;
use serde_json::{Value, json};

use crate::schedule::{Entry, Schedule};

pub fn definitions() -> Vec<Value> {
    let tool = |name: &str, description: &str, properties: Value, required: &[&str]| {
        json!({
            "type": "function",
            "function": {
                "name": name,
                "description": description,
                "parameters": {"type": "object", "properties": properties, "required": required}
            }
        })
    };
    vec![
        tool(
            "set_timer",
            "Start a timer on the speaker; it rings when the time is up.",
            json!({
                "seconds": {"type": "integer", "description": "Duration in seconds, up to 86400"},
                "title": {"type": "string", "description": "What the timer is for, if said"}
            }),
            &["seconds"],
        ),
        tool(
            "set_reminder",
            "Say a reminder aloud at a local date and time.",
            json!({
                "at": {"type": "string", "description": "Local time, YYYY-MM-DDTHH:MM"},
                "text": {"type": "string", "description": "What to remind about"}
            }),
            &["at", "text"],
        ),
        tool(
            "list_timers",
            "List the running timers and pending reminders.",
            json!({}),
            &[],
        ),
        tool(
            "cancel_timer",
            "Cancel a timer or reminder by its id from list_timers.",
            json!({"id": {"type": "integer"}}),
            &["id"],
        ),
    ]
}

pub fn call(schedule: &Arc<Schedule>, name: &str, args: &Value) -> anyhow::Result<Value> {
    let now = jiff::Timestamp::now();
    let text = |key: &str| args.get(key).and_then(Value::as_str).unwrap_or_default();
    let entry = match name {
        "set_timer" => {
            let seconds = args
                .get("seconds")
                .and_then(Value::as_i64)
                .context("seconds is required")?;
            schedule.add_timer(now, seconds, text("title"))?
        }
        "set_reminder" => schedule.add_reminder(now, text("at"), text("text"))?,
        "cancel_timer" => {
            let id = args
                .get("id")
                .and_then(Value::as_u64)
                .and_then(|id| u32::try_from(id).ok())
                .context("id is required")?;
            schedule.cancel(id)?
        }
        "list_timers" => {
            let list: Vec<Value> = schedule
                .list()
                .iter()
                .map(|e| describe(schedule, e, now))
                .collect();
            return Ok(json!({ "items": list }));
        }
        _ => anyhow::bail!("no such tool: {name}"),
    };
    Ok(describe(schedule, &entry, now))
}

fn describe(schedule: &Schedule, e: &Entry, now: jiff::Timestamp) -> Value {
    json!({
        "id": e.id,
        "kind": e.kind,
        "text": e.text,
        "at": schedule.local_time(e.at),
        "seconds_left": (e.at - now.as_second()).max(0),
    })
}
