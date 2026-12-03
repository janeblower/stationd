//! Timer, alarm and reminder tools over the [`Schedule`].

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
            "set_alarm",
            "Set an alarm on the speaker at a local time: once (the next such time, or on \
             date), or every week on days. It rings by itself, even offline, and raises the \
             volume step by step while ringing.",
            json!({
                "time": {"type": "string", "description": "Local time, HH:MM"},
                "date": {"type": "string", "description": "YYYY-MM-DD, for a one-time alarm on another day"},
                "days": {"type": "array", "items": {"type": "integer"},
                         "description": "Weekdays to repeat on, 1 = Monday … 7 = Sunday; по будням = [1,2,3,4,5]"},
                "title": {"type": "string", "description": "What the alarm is for, if said"}
            }),
            &["time"],
        ),
        tool(
            "list_timers",
            "List the running timers, alarms, pending reminders and the sleep timer.",
            json!({}),
            &[],
        ),
        tool(
            "cancel_timer",
            "Cancel a timer, alarm, reminder or sleep timer by its id from list_timers.",
            json!({"id": {"type": "integer"}}),
            &["id"],
        ),
        tool(
            "pause_timer",
            "Pause a running timer by its id from list_timers.",
            json!({"id": {"type": "integer"}}),
            &["id"],
        ),
        tool(
            "resume_timer",
            "Resume a paused timer by its id from list_timers.",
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
        "set_alarm" => {
            let days: Vec<u8> = match args.get("days") {
                Some(Value::Array(days)) => days
                    .iter()
                    .map(|d| d.as_u64().and_then(|d| u8::try_from(d).ok()))
                    .collect::<Option<_>>()
                    .context("days are numbers 1 to 7")?,
                _ => Vec::new(),
            };
            let date = Some(text("date")).filter(|d| !d.is_empty());
            schedule.add_alarm(now, text("time"), date, &days, text("title"))?
        }
        "cancel_timer" => schedule.cancel(id(args)?)?,
        "pause_timer" => schedule.pause(now, id(args)?, true)?,
        "resume_timer" => schedule.pause(now, id(args)?, false)?,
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

fn id(args: &Value) -> anyhow::Result<u32> {
    args.get("id")
        .and_then(Value::as_u64)
        .and_then(|id| u32::try_from(id).ok())
        .context("id is required")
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
