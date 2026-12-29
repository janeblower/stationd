//! OpenAI's Responses API, translated to and from chat-completion shapes.

use serde_json::{Value, json};

use super::{ChatMessage, Role, StreamEvent, reported_error, transcription_usage};
use stationd_core::legacy::ProviderError;

/// The conversation as `input` items.
pub(super) fn input(messages: &[ChatMessage]) -> Value {
    let mut items = Vec::new();
    for m in messages {
        if m.role == Role::Tool {
            items.push(json!({
                "type": "function_call_output",
                "call_id": m.tool_call_id,
                "output": m.content,
            }));
            continue;
        }
        if !m.content.is_empty() || m.tool_calls.is_empty() {
            items.push(json!({"role": m.role, "content": m.content}));
        }
        items.extend(m.tool_calls.iter().map(|c| {
            json!({
                "type": "function_call",
                "call_id": c.id,
                "name": c.function.name,
                "arguments": c.function.arguments,
            })
        }));
    }
    Value::Array(items)
}

/// Function definitions without the chat API's `function` wrapper.
pub(super) fn tools(tools: &[Value]) -> Value {
    tools
        .iter()
        .map(|tool| {
            let mut flat = tool["function"].clone();
            flat["type"] = json!("function");
            flat
        })
        .collect()
}

/// Parses one line of a Responses event stream.
pub(super) fn stream_event(line: &str) -> Result<StreamEvent, ProviderError> {
    let Some(data) = line.trim().strip_prefix("data:").map(str::trim) else {
        return Ok(StreamEvent::Other);
    };
    if data == "[DONE]" {
        return Ok(StreamEvent::Done);
    }
    let event: Value = serde_json::from_str(data)
        .map_err(|e| ProviderError::BadResponse(format!("stream event: {e}")))?;
    if let Some(err) = reported_error(&event) {
        return Err(err);
    }
    let kind = event["type"].as_str().unwrap_or_default();
    Ok(match kind {
        "response.output_text.delta" => {
            StreamEvent::Choice(json!({"delta": {"content": event["delta"]}}), None)
        }
        "response.output_item.done" if event["item"]["type"] == "function_call" => {
            let item = &event["item"];
            let call = json!({
                "id": item["call_id"],
                "function": {"name": item["name"], "arguments": item["arguments"]},
            });
            StreamEvent::Choice(json!({"delta": {"tool_calls": [call]}}), None)
        }
        "response.completed" | "response.incomplete" => StreamEvent::End {
            cut: event["response"]["incomplete_details"]["reason"] == "max_output_tokens",
            usage: transcription_usage(&event["response"]),
        },
        "response.failed" => {
            return Err(reported_error(&event["response"])
                .unwrap_or_else(|| ProviderError::BadResponse("response failed".into())));
        }
        "error" => {
            let message = event["message"].as_str().unwrap_or("stream error");
            return Err(ProviderError::BadResponse(message.to_owned()));
        }
        _ => StreamEvent::Other,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::legacy::config::{LlmRoute, Secret};
    use crate::legacy::providers::{Completion, Endpoint, ToolCall, Usage, chat_with_tools};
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
            "provider": "p", "model": "m", "max_tokens": 300, "api": "responses",
            "extra": {"reasoning": {"effort": "none"}},
        }))
        .unwrap();
        let ep = Endpoint {
            base_url: &server.uri(),
            key: &Secret::new("k"),
        };
        let tool = json!({"type": "function", "function": {"name": "weather", "parameters": {}}});
        chat_with_tools(
            &http_client().unwrap(),
            ep,
            &route,
            "s",
            messages,
            &[tool],
            |_| {},
        )
        .await
    }

    fn stream(events: &[Value]) -> ResponseTemplate {
        let body: String = events
            .iter()
            .map(|e| format!("event: {}\ndata: {e}\n\n", e["type"].as_str().unwrap()))
            .collect();
        ResponseTemplate::new(200).set_body_raw(body, "text/event-stream")
    }

    #[tokio::test]
    async fn a_tool_round_is_translated_both_ways() {
        let server = MockServer::start().await;
        let item = |id: &str, arguments: &str| {
            json!({"type": "response.output_item.done", "item": {"type": "function_call",
                "id": "fc", "call_id": id, "name": "weather", "arguments": arguments}})
        };
        Mock::given(path("/responses"))
            .and(body_partial_json(json!({
                "model": "m",
                "stream": true,
                "max_output_tokens": 1024,
                "reasoning": {"effort": "none"},
                "tools": [{"type": "function", "name": "weather", "parameters": {}}],
                "input": [
                    {"role": "system", "content": "s"},
                    {"type": "function_call", "call_id": "a", "name": "weather", "arguments": "{}"},
                    {"type": "function_call_output", "call_id": "a", "output": "снег"},
                ],
            })))
            .respond_with(stream(&[
                json!({"type": "response.created", "response": {"error": null}}),
                json!({"type": "response.output_text.delta", "delta": "Смо"}),
                json!({"type": "response.output_text.delta", "delta": "трю."}),
                item("b", "{\"city\":\"Омск\"}"),
                item("c", "{\"city\":\"Томск\"}"),
                json!({"type": "response.completed", "response": {
                    "incomplete_details": null,
                    "usage": {"input_tokens": 190, "output_tokens": 24,
                              "input_tokens_details": {"cached_tokens": 64}}}}),
            ]))
            .mount(&server)
            .await;
        let messages = [
            ChatMessage::new(Role::System, "s"),
            ChatMessage::calling("", vec![call("a", "{}")]),
            ChatMessage::tool_result("a", "снег"),
        ];
        assert_eq!(
            ask(&server, &messages).await.unwrap(),
            Completion {
                text: "Смотрю.".into(),
                tool_calls: vec![
                    call("b", "{\"city\":\"Омск\"}"),
                    call("c", "{\"city\":\"Томск\"}"),
                ],
                cut: false,
                usage: Some(Usage {
                    prompt: 190,
                    completion: 24,
                    cached: Some(64)
                }),
            }
        );
    }

    #[tokio::test]
    async fn a_token_cut_and_a_failure_are_reported() {
        let server = MockServer::start().await;
        Mock::given(path("/responses"))
            .respond_with(stream(&[
                json!({"type": "response.output_text.delta", "delta": "Давным"}),
                json!({"type": "response.incomplete", "response": {
                    "incomplete_details": {"reason": "max_output_tokens"}}}),
            ]))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(path("/responses"))
            .respond_with(stream(&[json!({"type": "response.failed", "response": {
                "error": {"code": "server_error", "message": "сбой"}}})]))
            .mount(&server)
            .await;
        assert!(ask(&server, &[]).await.unwrap().cut);
        assert_eq!(
            ask(&server, &[]).await,
            Err(ProviderError::Status {
                status: 500,
                body: "сбой".into()
            })
        );
    }
}
