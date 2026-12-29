//! A Uniproxy on localhost and a runtime with fake hardware at it.

use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use tokio::net::TcpListener;
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::Message;

use crate::legacy::alice::new_id;
pub use crate::legacy::runtime::testing::{Station, pipeline};
pub use crate::legacy::test_directives::sound_set_level_directive;
use crate::legacy::wire::{self, ClientFrame, encode_server};
use crate::proto::client_event::Event as C;
use crate::proto::server_event::Event as S;
use crate::proto::{
    AliceResponse, AliceResponseHeader, Card, ClientMessage, Directive, EventHeader, OutputSpeech,
    Response, ServerEvent, ServerMessage, SynchronizeStateResponse, VoiceResponse, client_message,
    server_message,
};

pub fn server_event(ref_id: &str, stream_id: Option<i64>, event: S) -> Vec<u8> {
    encode_server(&ServerMessage {
        message: Some(server_message::Message::Event(ServerEvent {
            header: Some(EventHeader {
                message_id: new_id(),
                ref_message_id: ref_id.into(),
                stream_id,
                ..Default::default()
            }),
            event: Some(event),
        })),
    })
}

/// The client's event: its message id, the request id of a TextInput, and the event.
fn client_event(data: &[u8]) -> Option<(String, String, C)> {
    match wire::decode_client(data).ok()? {
        ClientFrame::Proto(ClientMessage {
            message: Some(client_message::Message::Event(ev)),
        }) => {
            let event = ev.event?;
            let request_id = match &event {
                C::TextInput(r) => r.header.clone()?.request_id?,
                _ => String::new(),
            };
            Some((ev.header?.message_id, request_id, event))
        }
        _ => None,
    }
}

/// A Uniproxy on localhost: checks the credentials, then hands each
/// client event to `answer`, which returns the frames to send back.
pub async fn uniproxy<F>(answer: F) -> String
where
    F: Fn(&str, &str, &C) -> Vec<Vec<u8>> + Send + Sync + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!(
        "ws://localhost:{}/uni.ws",
        listener.local_addr().unwrap().port()
    );
    let answer = std::sync::Arc::new(answer);
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let answer = answer.clone();
            tokio::spawn(async move {
                let check = |req: &tokio_tungstenite::tungstenite::handshake::server::Request,
                             resp| {
                    assert_eq!(req.headers()["x-uprx-oauth-token"], "y0_test");
                    assert_eq!(req.uri().path(), "/uni.ws");
                    Ok(resp)
                };
                let mut ws = tokio_tungstenite::accept_hdr_async(stream, check)
                    .await
                    .unwrap();
                while let Some(Ok(Message::Binary(data))) = ws.next().await {
                    let replies = match client_event(&data) {
                        Some((id, _, C::SynchronizeStateRequest(_))) => vec![server_event(
                            &id,
                            None,
                            S::SynchronizeStateResponse(SynchronizeStateResponse {
                                session_id: "s".into(),
                            }),
                        )],
                        Some((id, request_id, event)) => answer(&id, &request_id, &event),
                        None => Vec::new(),
                    };
                    for r in replies {
                        ws.send(Message::binary(r)).await.unwrap();
                    }
                }
            });
        }
    });
    url
}

pub fn soon() -> Instant {
    Instant::now() + Duration::from_secs(5)
}

pub fn response(text: Option<&str>, directives: Vec<Directive>) -> S {
    S::AliceResponse(Box::new(AliceResponse {
        header: Some(AliceResponseHeader::default()),
        voice_response: Some(VoiceResponse {
            output_speech: Some(OutputSpeech { text: None }),
            ..Default::default()
        }),
        response: Some(Response {
            cards: text
                .map(|t| Card {
                    card_type: "simple_text".into(),
                    text: Some(t.into()),
                    card_id: None,
                })
                .into_iter()
                .collect(),
            directives,
        }),
    }))
}

pub fn directive(name: &str, payload: Value) -> Directive {
    let Value::Object(fields) = payload else {
        panic!("payload must be an object")
    };
    Directive {
        name: name.into(),
        payload: Some(crate::proto::json_struct(fields)),
        ..Default::default()
    }
}
