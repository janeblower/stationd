//! Anthropic's `/messages`.

use serde_json::{Map, Value, json};

use super::{Event, MAX_TOKENS, text, with_tools};
use crate::api::usage;
use crate::{ChatMessage, Role};

pub(super) fn body(messages: &[ChatMessage], tools: &[Value]) -> Map<String, Value> {
    let (system, turns) = conversation(messages);
    let mut body = json!({"messages": turns, "max_tokens": MAX_TOKENS});
    if !system.is_empty() {
        body["system"] = json!(system);
    }
    with_tools(body, tools, |tool| {
        let f = &tool["function"];
        let schema = f.get("parameters").cloned();
        json!({
            "name": f["name"],
            "description": f["description"].as_str().unwrap_or_default(),
            "input_schema": schema.unwrap_or_else(|| json!({"type": "object"})),
        })
    })
}

/// The system prompt and the turns after it. Neighbours of one role share a
/// turn: all results of a round have to come in one.
fn conversation(messages: &[ChatMessage]) -> (String, Value) {
    let (system, said): (Vec<_>, Vec<_>) = messages.iter().partition(|m| m.role == Role::System);
    let system: Vec<&str> = system.iter().map(|m| m.content.as_str()).collect();
    let mut turns: Vec<(&str, Vec<Value>)> = Vec::new();
    for m in said {
        let role = match m.role {
            Role::Assistant => "assistant",
            _ => "user",
        };
        let mut blocks = blocks(m);
        match turns.last_mut() {
            Some((last, all)) if *last == role => all.append(&mut blocks),
            _ if blocks.is_empty() => {}
            _ => turns.push((role, blocks)),
        }
    }
    let turns = turns.into_iter();
    let turns = turns.map(|(role, content)| json!({"role": role, "content": content}));
    (system.join("\n\n"), turns.collect())
}

fn blocks(m: &ChatMessage) -> Vec<Value> {
    if m.role == Role::Tool {
        return vec![json!({
            "type": "tool_result",
            "tool_use_id": m.tool_call_id,
            "content": m.content,
        })];
    }
    let mut out = Vec::new();
    if !m.content.trim().is_empty() {
        out.push(json!({"type": "text", "text": m.content}));
    }
    out.extend(m.tool_calls.iter().map(|c| {
        let input = serde_json::from_str(&c.function.arguments).unwrap_or_else(|_| json!({}));
        json!({"type": "tool_use", "id": c.id, "name": c.function.name, "input": input})
    }));
    out
}

pub(super) fn events(event: &Value) -> Vec<Event> {
    let (block, delta) = (&event["content_block"], &event["delta"]);
    let call = |id: &Value, name: &Value, arguments: &Value| {
        vec![Event::Call {
            index: event["index"].as_u64(),
            id: text(id),
            name: text(name),
            arguments: text(arguments),
        }]
    };
    match event["type"].as_str().unwrap_or_default() {
        "message_start" => {
            let usage = usage(&event["message"]);
            usage.map(Event::Usage).into_iter().collect()
        }
        "content_block_start" if block["type"] == "tool_use" => {
            call(&block["id"], &block["name"], &Value::Null)
        }
        "content_block_delta" if delta["type"] == "input_json_delta" => {
            call(&Value::Null, &Value::Null, &delta["partial_json"])
        }
        "content_block_delta" if delta["type"] == "text_delta" => {
            vec![Event::Text(text(&delta["text"]))]
        }
        "message_delta" => {
            let mut out: Vec<Event> = usage(event).map(Event::Usage).into_iter().collect();
            out.extend((delta["stop_reason"] == "max_tokens").then_some(Event::Cut));
            out
        }
        "message_stop" => vec![Event::Done],
        _ => Vec::new(),
    }
}
