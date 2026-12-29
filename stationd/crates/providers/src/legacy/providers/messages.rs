//! Anthropic's Messages API, translated to and from chat-completion shapes.

use std::collections::HashMap;

use serde_json::{Value, json};

use super::{ChatMessage, Role, StreamEvent, Usage, reported_error};
use stationd_core::legacy::ProviderError;

/// The system prompt and the turns after it. Neighbours of one role share a
/// turn: all results of a round have to come in one.
pub(super) fn conversation(messages: &[ChatMessage]) -> (String, Value) {
    let mut system = Vec::new();
    let mut turns: Vec<(&str, Vec<Value>)> = Vec::new();
    // Ids repeat between our turns, which this API refuses: calls are renumbered.
    let mut ids: HashMap<&str, String> = HashMap::new();
    let mut calls = 0;
    for m in messages {
        let mut blocks = Vec::new();
        if m.role == Role::Tool {
            let id = m.tool_call_id.as_deref().unwrap_or_default();
            blocks.push(json!({
                "type": "tool_result",
                "tool_use_id": ids.get(id),
                "content": m.content,
            }));
        } else if !m.content.trim().is_empty() {
            blocks.push(json!({"type": "text", "text": m.content}));
        }
        for call in &m.tool_calls {
            let id = format!("call_{calls}");
            calls += 1;
            let input: Value =
                serde_json::from_str(&call.function.arguments).unwrap_or_else(|_| json!({}));
            blocks.push(json!({
                "type": "tool_use", "id": id, "name": call.function.name, "input": input,
            }));
            ids.insert(&call.id, id);
        }
        let role = match m.role {
            Role::System => {
                system.push(m.content.as_str());
                continue;
            }
            Role::Assistant => "assistant",
            Role::User | Role::Tool => "user",
        };
        match turns.last_mut() {
            Some((last, all)) if *last == role => all.append(&mut blocks),
            _ if blocks.is_empty() => {}
            _ => turns.push((role, blocks)),
        }
    }
    let turns = turns
        .into_iter()
        .map(|(role, content)| json!({"role": role, "content": content}))
        .collect();
    (system.join("\n\n"), turns)
}

pub(super) fn tools(tools: &[Value]) -> Value {
    tools
        .iter()
        .map(|tool| {
            let f = &tool["function"];
            let schema = f.get("parameters").cloned();
            json!({
                "name": f["name"],
                "description": f["description"].as_str().unwrap_or_default(),
                "input_schema": schema.unwrap_or_else(|| json!({"type": "object"})),
            })
        })
        .collect()
}

/// Parses one line of a Messages event stream.
pub(super) fn stream_event(line: &str) -> Result<StreamEvent, ProviderError> {
    let Some(data) = line.trim().strip_prefix("data:").map(str::trim) else {
        return Ok(StreamEvent::Other);
    };
    let event: Value = serde_json::from_str(data)
        .map_err(|e| ProviderError::BadResponse(format!("stream event: {e}")))?;
    if let Some(err) = reported_error(&event) {
        return Err(err);
    }
    let call = |id: &Value, name: &Value, arguments: &Value| {
        let call = json!({"index": event["index"], "id": id,
                          "function": {"name": name, "arguments": arguments}});
        StreamEvent::Choice(json!({"delta": {"tool_calls": [call]}}), None)
    };
    let (block, delta) = (&event["content_block"], &event["delta"]);
    Ok(match event["type"].as_str().unwrap_or_default() {
        "content_block_start" if block["type"] == "tool_use" => {
            call(&block["id"], &block["name"], &Value::Null)
        }
        "content_block_delta" if delta["type"] == "input_json_delta" => {
            call(&Value::Null, &Value::Null, &delta["partial_json"])
        }
        "content_block_delta" if delta["type"] == "text_delta" => {
            StreamEvent::Choice(json!({"delta": {"content": delta["text"]}}), None)
        }
        "message_delta" => {
            let cut = delta["stop_reason"] == "max_tokens";
            let reason = if cut { "length" } else { "stop" };
            StreamEvent::Choice(json!({"finish_reason": reason}), usage(&event["usage"]))
        }
        "message_stop" => StreamEvent::Done,
        _ => StreamEvent::Other,
    })
}

/// `input_tokens` leaves out what the cache read or wrote.
fn usage(usage: &Value) -> Option<Usage> {
    let count = |k: &str| usage.get(k).and_then(Value::as_u64);
    let cached = count("cache_read_input_tokens");
    Some(Usage {
        prompt: count("input_tokens")?
            + cached.unwrap_or(0)
            + count("cache_creation_input_tokens").unwrap_or(0),
        completion: count("output_tokens").unwrap_or(0),
        cached,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::legacy::config::{LlmRoute, Secret};
    use crate::legacy::providers::{Completion, Endpoint, ToolCall, chat_with_tools};
    use stationd_helpers::legacy::http::http_client;
    use wiremock::matchers::{body_partial_json, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn call(id: &str, arguments: &str) -> ToolCall {
        serde_json::from_value(json!({
            "id": id, "function": {"name": "weather", "arguments": arguments}
        }))
        .unwrap()
    }

    async fn ask(
        server: &MockServer,
        messages: &[ChatMessage],
    ) -> Result<Completion, ProviderError> {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let route: LlmRoute = serde_json::from_value(json!({
            "provider": "p", "model": "m", "api": "messages",
            "extra": {"thinking": {"type": "disabled"}},
        }))
        .unwrap();
        let ep = Endpoint {
            base_url: &server.uri(),
            key: &Secret::new("k"),
        };
        let tool = json!({"type": "function", "function": {"name": "weather", "parameters": {}}});
        let http = http_client().unwrap();
        chat_with_tools(&http, ep, &route, "s", messages, &[tool], |_| {}).await
    }

    fn stream(events: &[Value]) -> ResponseTemplate {
        let body: String = events
            .iter()
            .map(|e| format!("event: {}\ndata: {e}\n\n", e["type"].as_str().unwrap()))
            .collect();
        ResponseTemplate::new(200).set_body_raw(body, "text/event-stream")
    }

    fn delta(index: u64, delta: Value) -> Value {
        json!({"type": "content_block_delta", "index": index, "delta": delta})
    }

    #[test]
    fn repeated_call_ids_are_renumbered_and_results_share_a_turn() {
        let messages = [
            ChatMessage::new(Role::System, "s"),
            ChatMessage::new(Role::User, "раз"),
            ChatMessage::calling("", vec![call("call_0", "{}")]),
            ChatMessage::tool_result("call_0", "a"),
            ChatMessage::new(Role::Assistant, "Готово."),
            ChatMessage::new(Role::User, "два"),
            ChatMessage::calling(
                "Смотрю.",
                vec![call("call_0", "{\"city\":\"Омск\"}"), call("x", "")],
            ),
            ChatMessage::tool_result("call_0", "b"),
            ChatMessage::tool_result("x", "c"),
        ];
        let used = |id: &str, input: Value| json!({"type": "tool_use", "id": id, "name": "weather", "input": input});
        let result = |id: &str, text: &str| json!({"type": "tool_result", "tool_use_id": id, "content": text});
        let text = |text: &str| json!({"type": "text", "text": text});
        let (system, turns) = conversation(&messages);
        assert_eq!(system, "s");
        assert_eq!(
            turns,
            json!([
                {"role": "user", "content": [text("раз")]},
                {"role": "assistant", "content": [used("call_0", json!({}))]},
                {"role": "user", "content": [result("call_0", "a")]},
                {"role": "assistant", "content": [text("Готово.")]},
                {"role": "user", "content": [text("два")]},
                {"role": "assistant", "content": [
                    text("Смотрю."),
                    used("call_1", json!({"city": "Омск"})),
                    used("call_2", json!({})),
                ]},
                {"role": "user", "content": [result("call_1", "b"), result("call_2", "c")]},
            ])
        );
    }

    #[tokio::test]
    async fn text_and_calls_are_read_from_the_stream() {
        let server = MockServer::start().await;
        let start = |index: u64, id: &str| {
            json!({"type": "content_block_start", "index": index, "content_block":
                {"type": "tool_use", "id": id, "name": "weather", "input": {}}})
        };
        let json_delta = |part: &str| json!({"type": "input_json_delta", "partial_json": part});
        Mock::given(path("/messages"))
            .and(body_partial_json(json!({
                "model": "m",
                "stream": true,
                "max_tokens": 1024,
                "system": "s",
                "thinking": {"type": "disabled"},
                "tools": [{"name": "weather", "description": "", "input_schema": {}}],
                "messages": [{"role": "user", "content": [{"type": "text", "text": "u"}]}],
            })))
            .respond_with(stream(&[
                json!({"type": "message_start", "message": {"usage": {"input_tokens": 1}}}),
                delta(0, json!({"type": "text_delta", "text": "Смотрю."})),
                start(1, "a"),
                delta(1, json_delta("{\"city\"")),
                delta(1, json_delta(": \"Омск\"}")),
                start(2, "b"),
                delta(2, json_delta("")),
                json!({"type": "message_delta", "delta": {"stop_reason": "tool_use"},
                       "usage": {"input_tokens": 100, "cache_read_input_tokens": 50,
                                 "cache_creation_input_tokens": 7, "output_tokens": 9}}),
                json!({"type": "message_stop"}),
            ]))
            .mount(&server)
            .await;
        let messages = [
            ChatMessage::new(Role::System, "s"),
            ChatMessage::new(Role::User, "u"),
        ];
        assert_eq!(
            ask(&server, &messages).await.unwrap(),
            Completion {
                text: "Смотрю.".into(),
                tool_calls: vec![call("a", "{\"city\": \"Омск\"}"), call("b", "")],
                cut: false,
                usage: Some(Usage {
                    prompt: 157,
                    completion: 9,
                    cached: Some(50)
                }),
            }
        );
    }

    #[tokio::test]
    async fn a_token_cut_and_a_failure_are_reported() {
        let server = MockServer::start().await;
        Mock::given(path("/messages"))
            .respond_with(stream(&[
                delta(0, json!({"type": "text_delta", "text": "Давным"})),
                json!({"type": "message_delta", "delta": {"stop_reason": "max_tokens"}}),
                json!({"type": "message_stop"}),
            ]))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(path("/messages"))
            .respond_with(stream(&[json!({"type": "error", "error":
                {"type": "overloaded_error", "message": "Overloaded"}})]))
            .mount(&server)
            .await;
        assert!(ask(&server, &[]).await.unwrap().cut);
        assert_eq!(
            ask(&server, &[]).await,
            Err(ProviderError::Status {
                status: 500,
                body: "Overloaded".into()
            })
        );
    }
}
