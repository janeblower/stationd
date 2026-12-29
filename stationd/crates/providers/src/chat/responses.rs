//! OpenAI's `/responses`.

use serde_json::{Map, Value, json};
use stationd_core::ProviderError;

use super::{Event, MAX_TOKENS, text, with_tools};
use crate::api::{bad, reported_error, usage};
use crate::{ChatMessage, Role};

pub(super) fn body(messages: &[ChatMessage], tools: &[Value]) -> Map<String, Value> {
    let input: Vec<Value> = messages.iter().flat_map(items).collect();
    let body = json!({"input": input, "max_output_tokens": MAX_TOKENS});
    with_tools(body, tools, |tool| {
        let mut flat = tool["function"].clone();
        flat["type"] = json!("function");
        flat
    })
}

fn items(m: &ChatMessage) -> Vec<Value> {
    if m.role == Role::Tool {
        return vec![json!({
            "type": "function_call_output",
            "call_id": m.tool_call_id,
            "output": m.content,
        })];
    }
    let mut out = Vec::new();
    if !m.content.is_empty() || m.tool_calls.is_empty() {
        out.push(json!({"role": m.role, "content": m.content}));
    }
    out.extend(m.tool_calls.iter().map(|c| {
        json!({
            "type": "function_call",
            "call_id": c.id,
            "name": c.function.name,
            "arguments": c.function.arguments,
        })
    }));
    out
}

pub(super) fn events(event: &Value) -> Result<Vec<Event>, ProviderError> {
    let item = &event["item"];
    let response = &event["response"];
    Ok(match event["type"].as_str().unwrap_or_default() {
        "response.output_text.delta" => vec![Event::Text(text(&event["delta"]))],
        "response.output_item.done" if item["type"] == "function_call" => vec![Event::Call {
            index: None,
            id: text(&item["call_id"]),
            name: text(&item["name"]),
            arguments: text(&item["arguments"]),
        }],
        "response.completed" | "response.incomplete" => {
            let cut = response["incomplete_details"]["reason"] == "max_output_tokens";
            let mut out: Vec<Event> = usage(response).map(Event::Usage).into_iter().collect();
            out.extend(cut.then_some(Event::Cut));
            out.push(Event::Done);
            out
        }
        "response.failed" => {
            return Err(reported_error(response).unwrap_or_else(|| bad("the response failed")));
        }
        // The same fields as in an `error`, without one.
        "error" => {
            let err = reported_error(&json!({"error": event}));
            return Err(err.unwrap_or_else(|| bad("stream error")));
        }
        _ => Vec::new(),
    })
}
