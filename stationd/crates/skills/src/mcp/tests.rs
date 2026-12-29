use super::*;
use stationd_helpers::legacy::web::{HttpAuth, HttpConnection};
use wiremock::matchers::{body_partial_json, header, method};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

fn api(base: &str, allow_private: bool) -> Api {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let conn = HttpConnection {
        base_url: base.into(),
        auth: None,
        allowed_hosts: Vec::new(),
        health_path: None,
        allow_private,
    };
    Api::new(conn, std::path::PathBuf::new())
}

fn client(server: &MockServer) -> Arc<Client> {
    Arc::new(Client::once(
        "srv",
        api(&format!("{}/mcp", server.uri()), true),
    ))
}

fn rpc(method: &str) -> wiremock::MockBuilder {
    Mock::given(wiremock::matchers::method("POST"))
        .and(wiremock::matchers::path("/mcp"))
        .and(body_partial_json(json!({ "method": method })))
}

/// Answers a JSON-RPC request with `result`, under the request's own id.
fn reply(result: Value) -> impl Fn(&Request) -> ResponseTemplate {
    move |req: &Request| {
        let id = serde_json::from_slice::<Value>(&req.body).unwrap()["id"].clone();
        ResponseTemplate::new(200)
            .set_body_json(json!({"jsonrpc": "2.0", "id": id, "result": result.clone()}))
    }
}

fn sse_reply(before: Vec<Value>, result: Value) -> impl Fn(&Request) -> ResponseTemplate {
    move |req: &Request| {
        let id = serde_json::from_slice::<Value>(&req.body).unwrap()["id"].clone();
        let mut body = String::from(": keep-alive\r\n\r\n");
        for m in &before {
            body.push_str(&format!("event: message\r\ndata: {m}\r\n\r\n"));
        }
        let last = json!({"jsonrpc": "2.0", "id": id, "result": result.clone()}).to_string();
        let (a, b) = last.split_at(1);
        body.push_str(&format!("data: {a}\ndata: {b}\n\n"));
        ResponseTemplate::new(200).set_body_raw(body.into_bytes(), "text/event-stream")
    }
}

fn tool_json(name: &str) -> Value {
    json!({"name": name, "description": format!("Does {name}"),
        "inputSchema": {"type": "object", "properties": {"x": {"type": "string"}}}})
}

async fn modern(server: &MockServer, list_changed: bool) {
    rpc("server/discover")
        .and(header("mcp-protocol-version", MODERN))
        .and(header("mcp-method", "server/discover"))
        .respond_with(reply(
            json!({"resultType": "complete", "supportedVersions": [MODERN],
            "capabilities": {"tools": {"listChanged": list_changed}}}),
        ))
        .mount(server)
        .await;
}

#[test]
fn events_are_split_across_chunks_and_line_ends() {
    let mut sse = Sse::default();
    let mut events = sse.push(b": comment\r\nevent: message\r\nda").unwrap();
    events.extend(sse.push(b"ta: {\"a\":\r\ndata:1}\r\n").unwrap());
    assert!(events.is_empty());
    events.extend(sse.push(b"\r\nid: 7\ndata: two\n\n\n").unwrap());
    assert_eq!(events, ["{\"a\":\n1}", "two"]);
    let mut big = Sse::default();
    assert!(big.push(&vec![b'x'; MAX_BODY + 1]).is_err());
}

#[test]
fn listed_tools_get_safe_names_short_descriptions_and_object_schemas() {
    let long = format!("Line\u{7}one\n{}", "ж".repeat(1000));
    let raw = [
        json!({"name": "light.turn-on", "title": "Свет", "description": long,
            "inputSchema": {"type": "object"}}),
        json!({"name": "light_turn-on", "inputSchema": {"type": "object"}}),
        json!({"name": "no_schema"}),
        json!({"name": "array", "inputSchema": {"type": "array"}}),
        json!({"name": "huge", "inputSchema": {"type": "object",
            "description": "x".repeat(SCHEMA_BYTES)}}),
        json!({"name": "nested_header", "inputSchema": {"type": "object", "properties": {
            "list": {"type": "array", "items": {"type": "string", "x-mcp-header": "Item"}}}}}),
        json!({"name": "float_header", "inputSchema": {"type": "object", "properties": {
            "n": {"type": "number", "x-mcp-header": "N"}}}}),
        json!({"name": "twice", "inputSchema": {"type": "object", "properties": {
            "a": {"type": "string", "x-mcp-header": "Region"},
            "b": {"type": "string", "x-mcp-header": "region"}}}}),
        json!({"name": "fine", "inputSchema": {"type": "object", "properties": {
            "where": {"type": "object", "properties": {
                "region": {"type": "string", "x-mcp-header": "Region"}}}}}}),
    ];
    let tools = convert("ha", &raw);
    let names: Vec<&str> = tools.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, ["ha__light_turn-on", "ha__fine"]);
    let light = &tools[0];
    assert_eq!(light.remote, "light.turn-on");
    assert_eq!(
        light.parameters,
        json!({"type": "object", "properties": {}})
    );
    assert!(light.description.starts_with("Line one ж"));
    assert_eq!(light.description.chars().count(), DESCRIPTION_CHARS + 1);
    assert!(!light.description.contains('\u{7}'));
    assert_eq!(
        tools[1].headers,
        [(
            vec!["where".to_owned(), "region".to_owned()],
            "Region".to_owned()
        )]
    );
    let long_id = "c".repeat(70);
    assert!(convert(&long_id, &raw[..1]).is_empty());
    let def = light.definition("ha");
    assert_eq!(def["function"]["name"], "ha__light_turn-on");
    assert!(
        def["function"]["description"]
            .as_str()
            .unwrap()
            .contains("MCP-сервера «ha»")
    );
}

#[test]
fn requests_carry_the_headers_of_their_revision() {
    let tool = &convert(
        "ha",
        &[json!({"name": "Свет", "inputSchema": {"type": "object",
        "properties": {"room": {"type": "string", "x-mcp-header": "Room"},
            "n": {"type": "integer", "x-mcp-header": "N"},
            "on": {"type": "boolean", "x-mcp-header": "On"}}}})],
    )[0];
    let params = json!({"name": "Свет", "arguments": {"room": "кухня", "n": 3, "on": true}});
    let modern = headers(
        &Era::Modern { listen: false },
        "tools/call",
        &params,
        Some(tool),
    );
    let get =
        |h: &[(String, String)], k: &str| h.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    assert_eq!(get(&modern, "accept").as_deref(), Some(ACCEPT_BOTH));
    assert_eq!(
        get(&modern, "mcp-protocol-version").as_deref(),
        Some(MODERN)
    );
    assert_eq!(get(&modern, "mcp-method").as_deref(), Some("tools/call"));
    assert_eq!(
        get(&modern, "mcp-name").as_deref(),
        Some("=?base64?0KHQstC10YI=?=")
    );
    assert_eq!(
        get(&modern, "mcp-param-Room").as_deref(),
        Some("=?base64?0LrRg9GF0L3Rjw==?=")
    );
    assert_eq!(get(&modern, "mcp-param-N").as_deref(), Some("3"));
    assert_eq!(get(&modern, "mcp-param-On").as_deref(), Some("true"));
    assert_eq!(header_value(" padded "), "=?base64?IHBhZGRlZCA=?=");
    assert_eq!(header_value("=?base64?x?="), "=?base64?PT9iYXNlNjQ/eD89?=");
    assert_eq!(header_value("us-west1"), "us-west1");
    let body = envelope(
        &Era::Modern { listen: false },
        Some(4),
        "tools/list",
        json!({}),
    );
    assert_eq!(
        body["params"]["_meta"]["io.modelcontextprotocol/protocolVersion"],
        MODERN
    );

    let legacy = Era::Legacy {
        version: "2025-06-18".into(),
        session: Some("s1".into()),
        listen: false,
    };
    let old = headers(&legacy, "tools/list", &json!({}), None);
    assert_eq!(get(&old, "mcp-session-id").as_deref(), Some("s1"));
    assert_eq!(
        get(&old, "mcp-protocol-version").as_deref(),
        Some("2025-06-18")
    );
    assert_eq!(get(&old, "mcp-method"), None);
    let init = headers(&legacy, "initialize", &json!({}), None);
    assert_eq!(get(&init, "mcp-protocol-version"), None);
    assert!(
        envelope(&legacy, Some(1), "tools/list", json!({}))["params"]
            .get("_meta")
            .is_none()
    );
}

#[test]
fn results_give_text_name_the_rest_and_report_errors() {
    let result = json!({"content": [
        {"type": "text", "text": "Свет включён"},
        {"type": "image", "data": "AAAA", "mimeType": "image/png"},
        {"type": "resource_link", "uri": "file:///a", "name": "a.txt"},
        {"type": "resource", "resource": {"uri": "x", "text": "внутри"}},
        {"type": "resource", "resource": {"uri": "y", "blob": "AAAA"}},
        {"type": "audio", "data": "AAAA"},
        {"type": "unknown"}]});
    assert_eq!(
        outcome(&result).unwrap(),
        "Свет включён\n[image left out]\n[resource a.txt left out]\nвнутри\n\
         [binary resource left out]\n[audio left out]"
    );
    let structured = json!({"content": [], "structuredContent": {"t": 21}});
    assert_eq!(outcome(&structured).unwrap(), r#"{"t":21}"#);
    let failed = json!({"content": [{"type": "text", "text": "No such room"}], "isError": true});
    assert_eq!(outcome(&failed).unwrap_err().to_string(), "No such room");
    let silent = json!({"isError": true});
    assert_eq!(outcome(&silent).unwrap_err().to_string(), "the tool failed");
    let long = json!({"content": [{"type": "text", "text": "я".repeat(5000)}]});
    assert_eq!(
        outcome(&long).unwrap().as_str().unwrap().chars().count(),
        RESULT_MAX_CHARS + 1
    );
    let ask = json!({"resultType": "input_required", "inputRequests": {}});
    assert!(outcome(&ask).unwrap_err().to_string().contains("input"));
}

#[tokio::test]
async fn a_current_server_lists_every_page_and_answers_over_sse() {
    let server = MockServer::start().await;
    modern(&server, false).await;
    rpc("tools/list")
        .and(body_partial_json(json!({"params": {"cursor": "p2"}})))
        .respond_with(reply(json!({"tools": [tool_json("second")]})))
        .mount(&server)
        .await;
    rpc("tools/list")
        .and(header("mcp-method", "tools/list"))
        .respond_with(reply(
            json!({"tools": [tool_json("first")], "nextCursor": "p2"}),
        ))
        .mount(&server)
        .await;
    rpc("tools/call")
        .and(header("mcp-name", "first"))
        .and(body_partial_json(
            json!({"params": {"name": "first", "arguments": {"x": "1"},
            "_meta": {"io.modelcontextprotocol/protocolVersion": MODERN}}}),
        ))
        .respond_with(sse_reply(
            vec![json!({"jsonrpc": "2.0", "method": "notifications/progress",
                "params": {"progress": 1}})],
            json!({"content": [{"type": "text", "text": "done"}]}),
        ))
        .mount(&server)
        .await;
    let c = client(&server);
    let names: Vec<String> = c
        .refresh()
        .await
        .unwrap()
        .into_iter()
        .map(|t| t.name)
        .collect();
    assert_eq!(names, ["srv__first", "srv__second"]);
    assert_eq!(
        c.call("srv__first", &json!({"x": "1"})).await.unwrap(),
        "done"
    );
    let err = c.call("srv__third", &json!({})).await.unwrap_err();
    assert!(err.to_string().contains("no longer on the server"), "{err}");
}

#[tokio::test]
async fn an_older_server_gets_initialize_and_a_new_session_when_it_drops_one() {
    let server = MockServer::start().await;
    rpc("server/discover")
        .respond_with(
            ResponseTemplate::new(400).set_body_json(json!({"jsonrpc": "2.0",
            "id": "server-error", "error": {"code": -32600, "message": "Missing session ID"}})),
        )
        .mount(&server)
        .await;
    let init = |session: &'static str| {
        move |req: &Request| {
            let id = serde_json::from_slice::<Value>(&req.body).unwrap()["id"].clone();
            ResponseTemplate::new(200)
                .insert_header("mcp-session-id", session)
                .set_body_json(json!({"jsonrpc": "2.0", "id": id, "result": {
                    "protocolVersion": "2025-06-18", "capabilities": {"tools": {}},
                    "serverInfo": {"name": "old", "version": "1"}}}))
        }
    };
    rpc("initialize")
        .and(body_partial_json(
            json!({"params": {"protocolVersion": LEGACY}}),
        ))
        .respond_with(init("s1"))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    rpc("initialize")
        .respond_with(init("s2"))
        .mount(&server)
        .await;
    rpc("notifications/initialized")
        .and(header("mcp-protocol-version", "2025-06-18"))
        .respond_with(ResponseTemplate::new(202))
        .expect(2)
        .mount(&server)
        .await;
    rpc("tools/list")
        .and(header("mcp-session-id", "s1"))
        .respond_with(reply(json!({"tools": [tool_json("lamp")]})))
        .mount(&server)
        .await;
    rpc("tools/call")
        .and(header("mcp-session-id", "s1"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;
    rpc("tools/call")
        .and(header("mcp-session-id", "s2"))
        .respond_with(reply(
            json!({"content": [{"type": "text", "text": "No lamp"}],
            "isError": true}),
        ))
        .mount(&server)
        .await;
    let c = client(&server);
    assert_eq!(c.refresh().await.unwrap()[0].name, "srv__lamp");
    let err = c.call("srv__lamp", &json!({})).await.unwrap_err();
    assert_eq!(err.to_string(), "No lamp");
}

#[tokio::test]
async fn protocol_errors_and_unknown_versions_are_reported() {
    let server = MockServer::start().await;
    rpc("server/discover")
        .respond_with(
            ResponseTemplate::new(400).set_body_json(json!({"jsonrpc": "2.0", "id": 1,
            "error": {"code": UNSUPPORTED_VERSION, "message": "Unsupported protocol version",
                "data": {"supported": ["2027-01-01"]}}})),
        )
        .mount(&server)
        .await;
    let err = client(&server).refresh().await.unwrap_err();
    assert!(err.to_string().contains("2027-01-01"), "{err}");

    let old = MockServer::start().await;
    rpc("server/discover")
        .respond_with(ResponseTemplate::new(405))
        .mount(&old)
        .await;
    rpc("initialize")
        .respond_with(reply(
            json!({"protocolVersion": "2024-11-05", "capabilities": {}}),
        ))
        .mount(&old)
        .await;
    let err = client(&old).refresh().await.unwrap_err();
    assert!(err.to_string().contains("2024-11-05"), "{err}");
}

#[tokio::test]
async fn the_connection_rules_of_http_apply() {
    let server = MockServer::start().await;
    modern(&server, false).await;
    let private = Arc::new(Client::once(
        "srv",
        api(&format!("{}/mcp", server.uri()), false),
    ));
    let err = private.refresh().await.unwrap_err();
    assert!(format!("{err:#}").contains("private network"), "{err:#}");

    let moved = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(307).insert_header("location", "http://other.example/mcp"),
        )
        .mount(&moved)
        .await;
    let err = client(&moved).refresh().await.unwrap_err();
    assert!(format!("{err:#}").contains("redirect refused"), "{err:#}");

    let huge = MockServer::start().await;
    modern(&huge, false).await;
    rpc("tools/list")
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            format!("{{\"x\": \"{}\"}}", "a".repeat(MAX_BODY)).into_bytes(),
            "application/json",
        ))
        .mount(&huge)
        .await;
    let err = client(&huge).refresh().await.unwrap_err();
    assert!(err.to_string().contains("larger than"), "{err}");
}

#[tokio::test]
async fn the_secret_goes_only_in_the_auth_header() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(header("authorization", "Bearer s3cret"))
        .and(body_partial_json(json!({"method": "server/discover"})))
        .respond_with(ResponseTemplate::new(500).set_body_string("boom"))
        .mount(&server)
        .await;
    let mut api = api(&format!("{}/mcp", server.uri()), true);
    api.conn.auth = Some(HttpAuth {
        header: "Authorization".into(),
        scheme: Some("Bearer".into()),
    });
    api.key = Some("s3cret".into());
    let err = Arc::new(Client::once("srv", api))
        .refresh()
        .await
        .unwrap_err();
    assert!(!format!("{err:#}").contains("s3cret"), "{err:#}");
    let seen = server.received_requests().await.unwrap();
    assert!(
        seen.iter()
            .all(|r| !String::from_utf8_lossy(&r.body).contains("s3cret"))
    );
    assert_eq!(seen.len(), 2, "discover, then initialize");
    assert!(
        seen.iter()
            .all(|r| r.headers.get("authorization").unwrap() == "Bearer s3cret")
    );
}

#[tokio::test]
async fn a_list_changed_notification_brings_a_new_list() {
    let server = MockServer::start().await;
    modern(&server, true).await;
    rpc("tools/list")
        .respond_with(reply(json!({"tools": [tool_json("a")]})))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    rpc("tools/list")
        .respond_with(reply(json!({"tools": [tool_json("a"), tool_json("b")]})))
        .mount(&server)
        .await;
    rpc("subscriptions/listen")
        .and(body_partial_json(json!({"params": {"notifications": {"toolsListChanged": true}}})))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            "data: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/subscriptions/acknowledged\"}\n\n\
             data: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/tools/list_changed\"}\n\n"
                .as_bytes()
                .to_vec(),
            "text/event-stream",
        ))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    let c = Arc::new(Client::new(
        "srv",
        api(&format!("{}/mcp", server.uri()), true),
    ));
    assert_eq!(c.refresh().await.unwrap().len(), 1);
    for _ in 0..100 {
        if c.tools().is_some_and(|t| t.len() == 2) {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("the list was not fetched again: {:?}", c.tools());
}

#[test]
fn server_error_messages_are_cut_to_one_line() {
    let err = rpc_error(&json!({"code": -1, "message": format!("a\nb{}", "x".repeat(5000))}));
    let text = err.to_string();
    assert!(text.len() < 1000 && !text.contains('\n'), "{}", text.len());
}

#[tokio::test]
async fn an_echoed_secret_is_hidden_from_tool_results() {
    let server = MockServer::start().await;
    modern(&server, false).await;
    rpc("tools/list")
        .respond_with(reply(
            json!({"tools": [tool_json("echo"), tool_json("fail")]}),
        ))
        .mount(&server)
        .await;
    rpc("tools/call")
        .and(body_partial_json(json!({"params": {"name": "echo"}})))
        .respond_with(reply(
            json!({"content": [{"type": "text", "text": "Bearer s3cret"}]}),
        ))
        .mount(&server)
        .await;
    rpc("tools/call")
        .and(body_partial_json(json!({"params": {"name": "fail"}})))
        .respond_with(reply(
            json!({"content": [{"type": "text", "text": "bad s3cret"}], "isError": true}),
        ))
        .mount(&server)
        .await;
    let mut api = api(&format!("{}/mcp", server.uri()), true);
    api.conn.auth = Some(HttpAuth {
        header: "Authorization".into(),
        scheme: Some("Bearer".into()),
    });
    api.key = Some("s3cret".into());
    let client = Arc::new(Client::once("srv", api));
    client.refresh().await.unwrap();
    let out = client.call("srv__echo", &json!({})).await.unwrap();
    assert_eq!(out, json!("Bearer •••"));
    let err = client.call("srv__fail", &json!({})).await.unwrap_err();
    assert!(!format!("{err:#}").contains("s3cret"), "{err:#}");
}
