use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tokio_tungstenite::accept_hdr_async;
use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;

use super::*;

type Server = WebSocketStream<TcpStream>;

fn setup(tools: Vec<Value>) -> LiveSetup {
    LiveSetup {
        model: "m".into(),
        prompt: "Отвечай коротко.".into(),
        voice: Some("Aoede".into()),
        search: true,
        tools,
    }
}

/// A server that `serve`s one session, and the headers it was asked with.
async fn server<F>(serve: impl FnOnce(Server) -> F + Send + 'static) -> (LiveEndpoint, Headers)
where
    F: Future<Output = ()> + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/live", listener.local_addr().unwrap());
    let headers = tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        let mut seen = String::new();
        #[allow(clippy::result_large_err)]
        let note = |request: &Request, response: Response| {
            seen = format!("{} {:?}", request.uri(), request.headers());
            Ok(response)
        };
        let socket = accept_hdr_async(tcp, note).await.unwrap();
        serve(socket).await;
        seen
    });
    let endpoint = LiveEndpoint {
        url,
        key: Some(Secret::new("k3y")),
        bearer: false,
    };
    (endpoint, headers)
}

type Headers = JoinHandle<String>;

async fn told(server: &mut Server) -> Value {
    let message = server.next().await.unwrap().unwrap();
    serde_json::from_slice(&message.into_data()).unwrap()
}

async fn tell(server: &mut Server, frame: Value) {
    // As Google does.
    let frame = Message::binary(frame.to_string().into_bytes());
    server.send(frame).await.unwrap();
}

#[test]
fn the_address_is_the_sessions_own_the_providers_or_googles() {
    let google = format!("wss://{HOST}{PATH}");
    let openai = "https://generativelanguage.googleapis.com/v1beta/openai";
    for (own, provider, url) in [
        (None, None, google.clone()),
        (Some(" "), Some(openai), google),
        (
            Some("wss://proxy.example/live"),
            Some(openai),
            "wss://proxy.example/live".into(),
        ),
        (
            Some("proxy.example/live"),
            None,
            "wss://proxy.example/live".into(),
        ),
        (
            Some("https://proxy.example/"),
            None,
            format!("wss://proxy.example{PATH}"),
        ),
        (
            None,
            Some("http://192.168.1.5:80/g/v1beta/openai/"),
            format!("ws://192.168.1.5/g{PATH}"),
        ),
        (
            Some("https://proxy.example/api/live"),
            None,
            "wss://proxy.example/api/live".into(),
        ),
    ] {
        assert_eq!(address(own, provider).unwrap(), url);
    }
    for bad in ["ftp://proxy.example", "wss://", "https://a b"] {
        assert!(normalize_ws_url(bad).is_err(), "{bad}");
    }
}

#[test]
fn a_schema_keeps_only_what_gemini_takes() {
    let given = json!({
        "$schema": "x", "type": "object", "additionalProperties": false,
        "properties": {
            "n": {"type": ["null", "integer"], "minimum": 0, "description": "Число"},
            "mode": {"type": "string", "enum": ["a", "b"]},
            "list": {"type": "array"},
            "any": {"anyOf": [{"type": "string", "format": "x"}, {"type": "null"}]},
        },
        "required": ["n", "gone"],
    });
    let taken = json!({
        "type": "OBJECT",
        "properties": {
            "n": {"type": "INTEGER", "description": "Число"},
            "mode": {"type": "STRING", "enum": ["a", "b"]},
            "list": {"type": "ARRAY", "items": {}},
            "any": {"anyOf": [{"type": "STRING"}]},
        },
        "required": ["n"],
    });
    assert_eq!(schema(&given), taken);
}

#[tokio::test]
async fn a_session_goes_both_ways() {
    let (endpoint, headers) = server(|mut server| async move {
        let setup = told(&mut server).await;
        assert_eq!(setup["setup"]["model"], "models/m");
        let tools = &setup["setup"]["tools"];
        assert_eq!(tools[0], json!({"googleSearch": {}}));
        assert_eq!(tools[1]["functionDeclarations"][0]["name"], "light");
        tell(&mut server, json!({"setupComplete": {}})).await;

        let sound = told(&mut server).await;
        let sound = &sound["realtimeInput"]["audio"];
        assert_eq!(sound["mimeType"], "audio/pcm;rate=16000");
        assert_eq!(sound["data"], BASE64.encode([1, 0, 254, 255]));
        let data = BASE64.encode([3, 0]);
        let part = json!({"inlineData": {"mimeType": "audio/pcm;rate=16000", "data": data}});
        for frame in [
            json!({"voiceActivity": {"type": "ACTIVITY_START"}}),
            json!({"serverContent": {
                "inputTranscription": {"text": "Свет"},
                "modelTurn": {"parts": [{"text": "a thought"}, part]},
                "outputTranscription": {"text": "Включаю"},
                "turnComplete": true,
            }}),
            json!({"serverContent": {"interrupted": true}}),
            json!({"toolCall": {"functionCalls": [{"id": "7", "name": "light"}]}}),
            json!({"toolCallCancellation": {"ids": ["7"]}}),
            json!({"goAway": {"timeLeft": "50s"}}),
        ] {
            tell(&mut server, frame).await;
        }
        let answer = told(&mut server).await;
        let answer = &answer["toolResponse"]["functionResponses"][0];
        assert_eq!(
            *answer,
            json!({"id": "7", "name": "light", "response": {"result": "ok"}})
        );
        server.close(None).await.unwrap();
    })
    .await;
    let light = json!({"type": "function", "function": {"name": "light"}});
    let (mut sink, mut stream) = connect(&endpoint, &setup(vec![light])).await.unwrap();
    sink.sound(&[1, -2]).await.unwrap();
    for event in [
        LiveEvent::Speaks(true),
        LiveEvent::Heard("Свет".into()),
        LiveEvent::Audio(Pcm {
            rate: 16_000,
            samples: vec![3],
        }),
        LiveEvent::Said("Включаю".into()),
        LiveEvent::TurnComplete,
        LiveEvent::Interrupted,
        LiveEvent::Calls(vec![LiveCall {
            id: "7".into(),
            name: "light".into(),
            args: json!({}),
        }]),
        LiveEvent::Cancelled(vec!["7".into()]),
        LiveEvent::Leaving,
    ] {
        assert_eq!(stream.next().await.unwrap().unwrap(), event);
    }
    let done = json!({"result": "ok"});
    sink.answer("7", "light", done).await.unwrap();
    assert!(stream.next().await.is_none());
    let headers = headers.await.unwrap();
    assert!(headers.starts_with("/live ") && headers.contains(r#""x-goog-api-key": "k3y""#));
}

#[tokio::test]
async fn a_refusal_tells_why_without_the_key() {
    let (endpoint, _) = server(|mut server| async move {
        told(&mut server).await;
        let refusal = CloseFrame {
            code: CloseCode::Invalid,
            reason: "API key not valid: k3y".into(),
        };
        server.close(Some(refusal)).await.unwrap();
    })
    .await;
    let refused = connect(&endpoint, &setup(Vec::new())).await.err();
    let body = format!("API key not valid: {HIDDEN}");
    assert_eq!(refused, Some(ProviderError::Status { status: 401, body }));
}

#[tokio::test]
async fn an_answer_without_an_end_is_given_up() {
    let (endpoint, _) = server(|mut server| async move {
        told(&mut server).await;
        tell(&mut server, json!({"setupComplete": {}})).await;
        let data = BASE64.encode(vec![0; 2 << 20]);
        let part = json!({"inlineData": {"mimeType": "audio/pcm", "data": data}});
        let frame = json!({"serverContent": {"modelTurn": {"parts": [part]}}});
        loop {
            let frame = Message::text(frame.to_string());
            if server.send(frame).await.is_err() {
                return;
            }
        }
    })
    .await;
    let (_sink, mut stream) = connect(&endpoint, &setup(Vec::new())).await.unwrap();
    let mut pieces = 0;
    while let Ok(LiveEvent::Audio(_)) = stream.next().await.unwrap() {
        pieces += 1;
    }
    assert_eq!(pieces, MAX_AUDIO / (2 << 20));
}
