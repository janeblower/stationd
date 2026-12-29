use wiremock::matchers::{body_partial_json, header, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;
use crate::api::tests::{answering, api};

const PATIENCE: Duration = Duration::from_secs(2);

fn stream(events: &[Value]) -> ResponseTemplate {
    let lines = events.iter().map(|e| format!("event: x\ndata: {e}\n\n"));
    let body = format!(": PROCESSING\n\n{}", lines.collect::<String>());
    ResponseTemplate::new(200).set_body_raw(body, "text/event-stream")
}

fn call(id: &str, arguments: &str) -> ToolCall {
    let call = json!({"id": id, "function": {"name": "weather", "arguments": arguments}});
    serde_json::from_value(call).unwrap()
}

fn said() -> Vec<ChatMessage> {
    vec![
        ChatMessage::new(Role::System, "s"),
        ChatMessage::new(Role::User, "u"),
        ChatMessage::calling("", vec![call("a", "{}")]),
        ChatMessage::tool_result("a", "снег"),
    ]
}

fn route(extra: Value) -> ModelRoute {
    let route = json!({"provider": "p", "model": "m", "extra": extra});
    serde_json::from_value(route).unwrap()
}

/// Asks with a tool, and gives the pieces of the text too.
async fn asked(
    id: &str,
    server: &MockServer,
    extra: Value,
    patience: Duration,
) -> (Vec<String>, Result<Completion, ProviderError>) {
    let tool = json!({"type": "function", "function": {"name": "weather", "parameters": {}}});
    let mut pieces = Vec::new();
    let mut on_text = |piece: &str| pieces.push(piece.to_owned());
    let (api, route, said) = (api(id, server), route(extra), said());
    let turn = ask(&api, &route, &said, &[tool], patience, &mut on_text).await;
    (pieces, turn)
}

/// What `answer` makes of a chat over the usual API.
async fn told(answer: ResponseTemplate) -> (Vec<String>, Result<Completion, ProviderError>) {
    asked("openrouter", &answering(answer).await, json!({}), PATIENCE).await
}

async fn sent(server: &MockServer) -> Value {
    server.received_requests().await.unwrap()[0]
        .body_json()
        .unwrap()
}

fn delta(delta: Value) -> Value {
    json!({"choices": [{"delta": delta}]})
}

fn piece(text: &str) -> Value {
    delta(json!({ "content": text }))
}

fn done(text: &str, calls: Vec<ToolCall>, usage: (u64, u64, Option<u64>)) -> Completion {
    let (prompt, completion, cached) = usage;
    Completion {
        text: text.into(),
        tool_calls: calls,
        cut: false,
        usage: Some(Usage {
            prompt,
            completion,
            cached,
        }),
    }
}

#[tokio::test]
async fn the_chat_api_both_ways() {
    let server = MockServer::start().await;
    let request = json!({
        "model": "m", "stream": true, "stream_options": {"include_usage": true},
        "max_tokens": 50, "reasoning": {"enabled": false},
        "tools": [{"type": "function", "function": {"name": "weather"}}],
        "messages": [
            {"role": "system", "content": "s"}, {"role": "user", "content": "u"},
            {"role": "assistant", "content": "", "tool_calls": [{"id": "call00000",
                "type": "function", "function": {"name": "weather", "arguments": "{}"}}]},
            {"role": "tool", "content": "снег", "tool_call_id": "call00000"}],
    });
    let fragment = |f: Value| delta(json!({"content": null, "tool_calls": [f]}));
    Mock::given(path("/chat/completions"))
        .and(header("authorization", "Bearer k3y"))
        .and(body_partial_json(request))
        .respond_with(stream(&[
            delta(json!({"role": "assistant", "content": ""})),
            piece("Смо"),
            piece("трю."),
            fragment(json!({"index": 0, "id": "x", "type": "function",
                            "function": {"name": "wea", "arguments": ""}})),
            fragment(json!({"index": 0, "function": {"name": "ther", "arguments": "{\"ci"}})),
            fragment(json!({"index": 1, "id": "y", "function": {"name": "weather"}})),
            fragment(json!({"index": 0, "function": {"arguments": "ty\": 1}"}})),
            json!({"choices": [], "usage": {"prompt_tokens": 1200, "completion_tokens": 8}}),
        ]))
        .mount(&server)
        .await;
    let extra = json!({"reasoning": {"enabled": false}, "max_tokens": 50,
                       "model": "other", "stream": false, "messages": []});
    let (pieces, turn) = asked("openrouter", &server, extra, PATIENCE).await;
    assert_eq!(pieces, ["Смо", "трю."]);
    let calls = vec![call("x", "{\"city\": 1}"), call("y", "")];
    assert_eq!(turn.unwrap(), done("Смотрю.", calls, (1200, 8, None)));
}

#[tokio::test]
async fn the_responses_api_both_ways() {
    let server = MockServer::start().await;
    let request = json!({
        "model": "m", "stream": true, "max_output_tokens": MAX_TOKENS,
        "tools": [{"type": "function", "name": "weather", "parameters": {}}],
        "input": [
            {"role": "system", "content": "s"}, {"role": "user", "content": "u"},
            {"type": "function_call", "call_id": "call00000", "name": "weather", "arguments": "{}"},
            {"type": "function_call_output", "call_id": "call00000", "output": "снег"}],
    });
    let item = |id: &str, arguments: &str| {
        json!({"type": "response.output_item.done", "item": {"type": "function_call",
            "id": "fc", "call_id": id, "name": "weather", "arguments": arguments}})
    };
    Mock::given(path("/responses"))
        .and(body_partial_json(request))
        .respond_with(stream(&[
            json!({"type": "response.created", "response": {"error": null}}),
            json!({"type": "response.output_text.delta", "delta": "Смотрю."}),
            item("b", "{\"city\":1}"),
            item("c", "{\"city\":2}"),
            json!({"type": "response.completed", "response": {"incomplete_details": null,
                "usage": {"input_tokens": 190, "output_tokens": 24,
                          "input_tokens_details": {"cached_tokens": 64}}}}),
        ]))
        .mount(&server)
        .await;
    let (_, turn) = asked("openai", &server, json!({}), PATIENCE).await;
    let calls = vec![call("b", "{\"city\":1}"), call("c", "{\"city\":2}")];
    assert_eq!(turn.unwrap(), done("Смотрю.", calls, (190, 24, Some(64))));
}

#[tokio::test]
async fn the_messages_api_both_ways() {
    let server = MockServer::start().await;
    let text = |text: &str| json!({"type": "text", "text": text});
    let request = json!({
        "model": "m", "stream": true, "max_tokens": MAX_TOKENS, "system": "s",
        "tools": [{"name": "weather", "description": "", "input_schema": {}}],
        "messages": [
            {"role": "user", "content": [text("u")]},
            {"role": "assistant", "content": [
                {"type": "tool_use", "id": "call00000", "name": "weather", "input": {}}]},
            {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "call00000", "content": "снег"}]}],
    });
    let start = |index: u64, id: &str| {
        json!({"type": "content_block_start", "index": index,
               "content_block": {"type": "tool_use", "id": id, "name": "weather", "input": {}}})
    };
    let delta = |index: u64, delta: Value| json!({"type": "content_block_delta", "index": index, "delta": delta});
    let arguments = |part: &str| json!({"type": "input_json_delta", "partial_json": part});
    Mock::given(path("/messages"))
        .and(header("x-api-key", "k3y"))
        .and(header("anthropic-version", "2023-06-01"))
        .and(body_partial_json(request))
        .respond_with(stream(&[
            json!({"type": "message_start", "message": {"usage": {
                "input_tokens": 100, "cache_read_input_tokens": 50, "output_tokens": 1}}}),
            delta(0, json!({"type": "text_delta", "text": "Смотрю."})),
            start(1, "a"),
            delta(1, arguments("{\"city\"")),
            delta(1, arguments(": 1}")),
            start(2, "b"),
            json!({"type": "message_delta", "delta": {"stop_reason": "tool_use"},
                   "usage": {"output_tokens": 9}}),
            json!({"type": "message_stop"}),
        ]))
        .mount(&server)
        .await;
    let (_, turn) = asked("anthropic", &server, json!({}), PATIENCE).await;
    let calls = vec![call("a", "{\"city\": 1}"), call("b", "")];
    assert_eq!(turn.unwrap(), done("Смотрю.", calls, (150, 9, Some(50))));
}

#[test]
fn ids_of_calls_are_made_anew_and_results_follow_them() {
    let messages = [
        ChatMessage::calling("", vec![call("x", "{}")]),
        ChatMessage::tool_result("x", "a"),
        ChatMessage::calling("", vec![call("x", ""), call("y", "")]),
        ChatMessage::tool_result("y", "c"),
        ChatMessage::tool_result("x", "b"),
    ];
    let messages = renumbered(&messages);
    let ids: Vec<&str> = messages
        .iter()
        .filter_map(|m| m.tool_call_id.as_deref())
        .collect();
    assert_eq!(ids, ["call00000", "call00002", "call00001"]);
    let body = Value::Object(messages::body(&messages, &[]));
    let results = body["messages"][3]["content"].as_array().unwrap();
    assert_eq!(results.len(), 2, "the results of a round share a turn");
    assert!(body.get("system").is_none() && body.get("tools").is_none());
}

#[tokio::test]
async fn providers_get_only_what_they_take() {
    let answer = stream(&[piece("Да.")]);
    let server = answering(answer.clone()).await;
    let (_, turn) = asked("mistral", &server, json!({}), PATIENCE).await;
    assert_eq!(turn.unwrap().text, "Да.");
    assert!(sent(&server).await.get("stream_options").is_none());

    let server = answering(answer.clone()).await;
    asked("gemini", &server, json!({}), PATIENCE)
        .await
        .1
        .unwrap();
    let call = &sent(&server).await["messages"][2]["tool_calls"][0];
    assert_eq!(
        call["extra_content"]["google"]["thought_signature"],
        completions::NO_SIGNATURE
    );

    let server = answering(answer).await;
    asked("commandcode", &server, json!({}), PATIENCE)
        .await
        .1
        .unwrap();
    let requests = server.received_requests().await.unwrap();
    let first = requests[0].headers.get(SESSION_HEADER).unwrap();
    let later = [said(), said()].concat();
    assert_eq!(first, session(&later).as_str(), "one for a conversation");
}

#[tokio::test]
async fn an_answer_that_is_cut_loses_its_unfinished_call() {
    let fragment = |i: u64, arguments: &str| {
        delta(json!({"tool_calls": [{"index": i, "id": i.to_string(),
            "function": {"name": "weather", "arguments": arguments}}]}))
    };
    let (_, turn) = told(stream(&[
        fragment(0, "{\"x\": 1}"),
        fragment(1, "{\"x\": "),
        json!({"choices": [{"delta": {}, "finish_reason": "length"}]}),
    ]))
    .await;
    let turn = turn.unwrap();
    assert!(turn.cut);
    assert_eq!(turn.tool_calls, [call("0", "{\"x\": 1}")]);
}

#[test]
fn pieces_of_a_call_without_an_index_follow_its_id() {
    let mut calls = Vec::new();
    for (index, id, name, arguments) in [
        (None, "a", "x", "{"),
        (None, "", "x", "}"),
        (None, "b", "y", "{}"),
        (Some(999), "c", "z", ""),
        (Some(1), "d", "y", "{}"),
    ] {
        merge_call(&mut calls, index, id.into(), name, arguments);
    }
    let calls: Vec<_> = calls.iter().map(|c| (&*c.id, &*c.function.name)).collect();
    assert_eq!(calls, [("a", "x"), ("b", "y"), ("d", "y")]);
}

#[tokio::test]
async fn failures_inside_an_answer_are_failures() {
    let error = json!({"error": {"code": 502, "message": "upstream died"}});
    let (pieces, turn) = told(stream(&[piece("Нача"), error])).await;
    assert_eq!(pieces, ["Нача"]);
    assert!(matches!(
        turn,
        Err(ProviderError::Status { status: 502, .. })
    ));

    let plain = json!({"choices": [{"message": {"content": "Да."}}]});
    for answer in [
        stream(&[]),
        stream(&[piece("  ")]),
        ResponseTemplate::new(200).set_body_json(plain),
    ] {
        let (_, turn) = told(answer).await;
        assert!(
            matches!(turn, Err(ProviderError::BadResponse(_))),
            "{turn:?}"
        );
    }
    let failed = json!({"type": "response.failed", "response": {
        "error": {"code": "server_error", "message": "сбой"}}});
    let server = answering(stream(&[failed])).await;
    let (_, turn) = asked("openai", &server, json!({}), PATIENCE).await;
    let body = "сбой".to_owned();
    assert_eq!(turn, Err(ProviderError::Status { status: 500, body }));
    let limited = json!({"type": "error", "code": "rate_limit_exceeded", "message": "slower"});
    let server = answering(stream(&[limited])).await;
    let (_, turn) = asked("openai", &server, json!({}), PATIENCE).await;
    assert_eq!(turn, Err(ProviderError::RateLimited { retry_after: None }));
}

/// Thinking and keep-alive lines must not put the deadline off.
#[tokio::test]
async fn the_first_text_has_to_come_in_time() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut api = api("openrouter", &MockServer::start().await);
    api.base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let _ = stream.read(&mut [0; 4096]).await;
        let head = b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\r\n";
        stream.write_all(head).await.unwrap();
        while stream.write_all(b": PROCESSING\n\n").await.is_ok() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    });
    let patience = Duration::from_millis(200);
    let turn = ask(&api, &route(json!({})), &said(), &[], patience, &mut |_| {}).await;
    assert_eq!(turn, Err(ProviderError::Timeout));
}
