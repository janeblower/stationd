//! OpenAI's `/chat/completions`.

use serde_json::{Map, Value, json};

use super::{Event, MAX_TOKENS, text, with_tools};
use crate::api::usage;
use crate::{ChatMessage, Preset};

/// Gemini 3 and later refuse calls without the signature of the thought behind
/// them. The calls here may be of other models, or of a turn read back from
/// our own history; this value turns the check off.
pub(super) const NO_SIGNATURE: &str = "skip_thought_signature_validator";

pub(super) fn body(
    preset: &Preset,
    messages: &[ChatMessage],
    tools: &[Value],
) -> Map<String, Value> {
    let mut messages = json!(messages);
    if preset.id == "gemini" {
        let messages = messages.as_array_mut().into_iter().flatten();
        let calls = messages.filter_map(|m| m.get_mut("tool_calls")?.as_array_mut());
        for call in calls.flatten() {
            call["extra_content"] = json!({"google": {"thought_signature": NO_SIGNATURE}});
        }
    }
    let mut body = json!({"messages": messages, "max_tokens": MAX_TOKENS});
    if !preset.strict {
        // Streams report the usage only when asked, in a last chunk of its own.
        body["stream_options"] = json!({"include_usage": true});
    }
    with_tools(body, tools, Value::clone)
}

pub(super) fn events(chunk: &Value) -> Vec<Event> {
    let choice = &chunk["choices"][0];
    let delta = &choice["delta"];
    let mut out = Vec::new();
    if let Some(piece) = delta["content"].as_str().filter(|p| !p.is_empty()) {
        out.push(Event::Text(piece.to_owned()));
    }
    for call in delta["tool_calls"].as_array().into_iter().flatten() {
        out.push(Event::Call {
            index: call["index"].as_u64(),
            id: text(&call["id"]),
            name: text(&call["function"]["name"]),
            arguments: text(&call["function"]["arguments"]),
        });
    }
    if choice["finish_reason"] == "length" {
        out.push(Event::Cut);
    }
    out.extend(usage(chunk).map(Event::Usage));
    out
}
