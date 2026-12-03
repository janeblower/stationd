//! Definitions of the timer, alarm and reminder tools; their scripts in
//! `builtin/device` act on the [`crate::schedule::Schedule`].

use serde_json::{Value, json};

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
