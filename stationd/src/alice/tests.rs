use futures_util::{SinkExt, StreamExt};
use serde_json::json;
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;

use super::*;
use crate::proto::{
    AliceResponse, AliceResponseHeader, AsrRecognition, AsrResult, Card, DeferredAliceResponse,
    DeferredAnswer, Directive, OutputSpeech, Response, ServerEvent, SynchronizeStateResponse,
    TtsSpeak, VoiceResponse,
};
use crate::wire::encode_server;

/// aliced's hello as the tests know it: no real token.
pub(crate) fn test_hello() -> Vec<u8> {
    let mut app = Vec::new();
    put_bytes(&mut app, 1, b"aliced");
    put_bytes(&mut app, 8, b"20200101T000000");
    put_bytes(&mut app, 10, b"1577836800");
    let mut sync = Vec::new();
    put_bytes(&mut sync, 1, b"y0_test");
    put_bytes(&mut sync, 3, &app);
    put_bytes(&mut sync, 4, b"multiroom");
    put_bytes(&mut sync, 6, b"");
    let mut header = Vec::new();
    put_bytes(&mut header, 1, b"hello-1");
    let mut event = Vec::new();
    put_bytes(&mut event, 1, &header);
    put_bytes(&mut event, 5, &sync);
    let mut out = PREFIX.to_vec();
    put_bytes(&mut out, 1, &event);
    out
}

pub(crate) fn provider(url: &str) -> AliceProvider {
    AliceProvider {
        enabled: true,
        url: url.into(),
        addresses: vec!["127.0.0.1".into()],
        mark: 0,
        ..AliceProvider::new()
    }
}

pub(crate) fn server_event(ref_id: &str, stream_id: Option<i64>, event: S) -> Vec<u8> {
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

/// A Uniproxy on localhost: checks aliced's credentials, then hands each
/// client event to `answer`, which returns the frames to send back.
pub(crate) async fn uniproxy<F>(answer: F) -> String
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

pub(crate) fn soon() -> Instant {
    Instant::now() + Duration::from_secs(5)
}

#[tokio::test]
async fn recognition_takes_the_final_normalized_text() {
    let url = uniproxy(|id, _, event| match event {
        C::AsrRecognize(a) => {
            assert_eq!(
                (a.lang.as_str(), a.topic.as_str()),
                ("ru-RU", "quasar-general")
            );
            let partial = AsrResult {
                recognition: vec![AsrRecognition {
                    normalized: Some("12 часов".into()),
                    ..Default::default()
                }],
                end_of_utt: Some(false),
                ..Default::default()
            };
            let last = AsrResult {
                recognition: vec![AsrRecognition {
                    normalized: Some("12:59".into()),
                    ..Default::default()
                }],
                end_of_utt: Some(true),
                ..Default::default()
            };
            vec![
                server_event(id, None, S::AsrResult(partial)),
                server_event("other", None, S::AsrResult(last.clone())),
                server_event(id, None, S::AsrResult(last)),
            ]
        }
        _ => Vec::new(),
    })
    .await;
    set_hello(
        vec![("x-uprx-oauth-token".into(), "y0_test".into())],
        test_hello(),
    );
    let text = recognize(&provider(&url), None, b"OggS-audio", soon())
        .await
        .unwrap();
    assert_eq!(text, "12:59");
}

#[tokio::test]
async fn synthesis_collects_its_own_stream_until_closed() {
    let url = uniproxy(|id, _, event| match event {
        C::TtsGenerate(t) => {
            assert_eq!(
                (t.voice.as_str(), t.text.as_str()),
                ("shitova.us", "Привет")
            );
            let close = encode_server(&ServerMessage {
                message: Some(server_message::Message::StreamControl(StreamControl {
                    stream_id: 2,
                    ..Default::default()
                })),
            });
            vec![
                server_event(
                    id,
                    Some(2),
                    S::TtsSpeak(TtsSpeak {
                        format: "audio/opus".into(),
                        ..Default::default()
                    }),
                ),
                wire::audio_frame(7, b"noise"),
                wire::audio_frame(2, b"Ogg"),
                wire::audio_frame(2, b"S"),
                close,
            ]
        }
        _ => Vec::new(),
    })
    .await;
    set_hello(
        vec![("x-uprx-oauth-token".into(), "y0_test".into())],
        test_hello(),
    );
    let ogg = synthesize(&provider(&url), "Привет", "shitova.us", 1.0, soon())
        .await
        .unwrap();
    assert_eq!(ogg, b"OggS");
}

pub(crate) fn response(text: Option<&str>, directives: Vec<Directive>) -> S {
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

pub(crate) fn directive(name: &str, payload: Value) -> Directive {
    let Value::Object(fields) = payload else {
        panic!("payload must be an object")
    };
    Directive {
        name: name.into(),
        payload: Some(crate::device::json_struct(fields)),
        ..Default::default()
    }
}

#[tokio::test]
async fn a_text_request_carries_the_phrase_and_returns_text_and_directives() {
    let url = uniproxy(|id, _, event| match event {
        C::TextInput(r) => {
            let body = r.request.as_ref().unwrap();
            assert!(body.event.is_some());
            let timer = directive("set_timer", json!({"duration": 300.0}));
            vec![server_event(
                id,
                None,
                response(Some("Время пошло!"), vec![timer]),
            )]
        }
        _ => Vec::new(),
    })
    .await;
    set_hello(
        vec![("x-uprx-oauth-token".into(), "y0_test".into())],
        test_hello(),
    );
    let answer = ask(&provider(&url), "поставь таймер на 5 минут", soon())
        .await
        .unwrap();
    assert_eq!(answer.text, "Время пошло!");
    assert_eq!(
        answer.directives,
        [directive("set_timer", json!({"duration": 300.0}))]
    );
}

#[tokio::test]
async fn a_placeholder_answer_waits_for_the_deferred_text_of_its_request() {
    let url = uniproxy(|id, request_id, event| match event {
        C::TextInput(_) => {
            let deferred = |request_id: &str, text: &str| {
                S::DeferredAliceResponse(DeferredAliceResponse {
                    answer: Some(DeferredAnswer { text: text.into() }),
                    request_id: request_id.into(),
                })
            };
            vec![
                server_event(id, None, response(None, Vec::new())),
                server_event("x", None, deferred("an old request", "Вчерашняя погода.")),
                server_event(
                    "x",
                    None,
                    deferred(request_id, " Завтра двадцать градусов. "),
                ),
            ]
        }
        _ => Vec::new(),
    })
    .await;
    set_hello(
        vec![("x-uprx-oauth-token".into(), "y0_test".into())],
        test_hello(),
    );
    let answer = ask(&provider(&url), "какая погода завтра", soon())
        .await
        .unwrap();
    assert_eq!(answer.text, "Завтра двадцать градусов.");
}

#[test]
fn the_text_input_holds_the_phrase_lang_and_aliceds_application() {
    let p = AliceProvider::new();
    let frame = text_input(&test_hello(), "m1", "r1", "привет", &p).unwrap();
    let Some((id, request_id, C::TextInput(r))) = client_event(&frame) else {
        panic!("not a text input")
    };
    assert_eq!((id.as_str(), request_id.as_str()), ("m1", "r1"));
    assert!(r.request.is_some());
    let raw = String::from_utf8_lossy(&frame);
    for part in [
        "привет",
        "ru-RU",
        "quasar-general",
        "aliced",
        "multiroom",
        "y0_test",
    ] {
        assert!(raw.contains(part), "{part}");
    }
    assert!(
        !raw.contains("20200101T000000") && !raw.contains("1577836800"),
        "the time is now's"
    );
    assert!(text_input(b"AAPI", "m", "r", "x", &p).is_none());
}

#[test]
fn speech_is_said_mapped_actions_run_and_the_rest_is_handed_over() {
    let p = AliceProvider::new();
    let speech = |text: &str| Answer {
        text: text.into(),
        directives: vec![directive(
            "tts_play_placeholder",
            json!({"channel": "Dialog"}),
        )],
    };
    assert_eq!(
        judge(&p, &speech("Сейчас 13:45.")),
        Verdict::Say { steps: Vec::new() }
    );
    let timer = Answer {
        text: "Время пошло!".into(),
        directives: vec![directive("set_timer", json!({"duration": 300.0}))],
    };
    assert_eq!(
        judge(&p, &timer),
        Verdict::Say {
            steps: vec![Step::Tool("set_timer".into(), json!({"seconds": 300}))]
        }
    );
    let alarm = Answer {
        text: "Завела!".into(),
        directives: vec![directive(
            "alarms_update",
            json!({"state": "BEGIN:VCALENDAR"}),
        )],
    };
    assert!(matches!(judge(&p, &alarm), Verdict::HandOver(why) if why.contains("alarms_update")));
    assert!(matches!(
        judge(&p, &speech("Я пока не умею так.")),
        Verdict::HandOver(_)
    ));
    assert!(matches!(judge(&p, &speech("")), Verdict::HandOver(_)));
}

#[test]
fn the_firewall_opens_only_marked_tcp_to_the_pinned_addresses() {
    let off = firewall(None, false);
    assert_eq!(off.len(), 3);
    assert!(
        off.iter()
            .all(|c| c[0] == "-D" || c[0] == "-F" || c[0] == "-X")
    );
    let mut p = AliceProvider::new();
    p.enabled = true;
    let on = firewall(Some(&p), false);
    let lines: Vec<String> = on.iter().map(|c| c.join(" ")).collect();
    assert_eq!(
        lines[3..],
        [
            "-N stationd_alice",
            "-A stationd_alice -m mark --mark 0x1771 -p tcp -d 213.180.193.76 --dport 443 -j ACCEPT",
            "-A stationd_alice -m mark --mark 0x1771 -p tcp -d 213.180.204.80 --dport 443 -j ACCEPT",
            "-I OUTPUT 1 -j stationd_alice",
        ]
    );
    assert_eq!(
        firewall(Some(&p), true).len(),
        3,
        "no IPv6 address, no IPv6 rule"
    );
}

#[test]
fn only_the_synchronize_state_frame_is_kept() {
    observe(b"\x00\x00\x00\x01OggS");
    observe(&test_hello());
    assert_eq!(hello().unwrap().frame.unwrap(), test_hello());
}
