//! Standalone persistent Alice UniProxy client (`wss://uniproxy.alice.yandex.net/uni.ws`).
//!
//! Unlike `crate::legacy::alice` (which borrows headers and `SynchronizeState` from a
//! running `aliced` process), this client constructs all `X-UPRX-*` headers and
//! `SynchronizeStateRequest` directly from [`DeviceIdentity`] + [`Credentials`],
//! maintains a persistent WebSocket session, streams `VoiceInput`
//! in real time, receives `SpotterValidation`, `AsrResult`, `AliceResponse`,
//! streaming `TtsSpeak` audio chunks, and asynchronous cloud `Push` directives.

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use futures_util::{SinkExt, StreamExt};
use prost::Message as _;
use tokio::sync::{broadcast, mpsc};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::{HeaderName, HeaderValue};
use tokio_tungstenite::tungstenite::{Error as WsError, Message};

use crate::legacy::auth::{Credentials, TokenRefused};
use crate::legacy::identity::DeviceIdentity;
use crate::legacy::uniproxy_proto::{
    DeviceStateFull, encode_ack, encode_cancel, encode_continue, encode_stream_close,
    encode_sync_state, encode_text_or_action, encode_voice_input, server_action_event,
    text_input_event,
};
use crate::legacy::wire::{self, PREFIX};
use crate::proto::server_event::Event as S;
use crate::proto::{
    AliceResponse, AsrResult, CloseReason, DeferredAliceResponse, Directive, EventHeader,
    ServerMessage, SpotterValidation, TtsSpeak, server_message,
};
use stationd_helpers::journal::log;

const USER_AGENT: &str = "WebSocket++/0.8.2";
const SPEECHKIT_VERSION: &str = "4.16.1";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const HELLO_TIMEOUT: Duration = Duration::from_secs(10);
const SEND_TIMEOUT: Duration = Duration::from_secs(10);
/// A link that brings nothing, not even the pong, between two pings is dead.
const PING_EVERY: Duration = Duration::from_secs(30);

/// Incoming events emitted by the persistent UniProxy connection.
#[derive(Debug, Clone)]
pub enum UniProxyEvent {
    Connected {
        session_id: String,
    },
    Disconnected {
        reason: String,
    },
    SpotterValidation {
        ref_message_id: String,
        validation: SpotterValidation,
    },
    AsrResult {
        ref_message_id: String,
        result: AsrResult,
    },
    AliceResponse {
        ref_message_id: String,
        response: Box<AliceResponse>,
    },
    DeferredResponse {
        response: DeferredAliceResponse,
    },
    TtsStart {
        ref_message_id: String,
        stream_id: i64,
        speak: TtsSpeak,
    },
    TtsAudio {
        stream_id: u32,
        data: Vec<u8>,
    },
    StreamClosed {
        stream_id: i64,
    },
    Push {
        push_ids: Vec<String>,
        directives: Vec<Directive>,
    },
}

/// Configuration for a persistent UniProxy session.
#[derive(Debug, Clone)]
pub struct UniProxySettings {
    pub url: String,
    pub api_key: String,
    pub lang: String,
    pub timezone: String,
    pub topic: String,
}

impl Default for UniProxySettings {
    fn default() -> Self {
        Self {
            url: "wss://uniproxy.alice.yandex.net/uni.ws".into(),
            api_key: "51ae06cc-5c8f-48dc-93ae-7214517679e6".into(),
            lang: "ru-RU".into(),
            timezone: "Europe/Moscow".into(),
            topic: "quasar-general".into(),
        }
    }
}

/// Builds the exact `X-UPRX-*` + `Accept: application/protobuf` WebSocket
/// handshake headers spoken by `aliced` (verified at `maind` `0xb82954` + live trace).
pub fn build_handshake_headers(
    identity: &DeviceIdentity,
    creds: &Credentials,
    api_key: &str,
    ssid: &str,
) -> Vec<(&'static str, String)> {
    vec![
        ("User-Agent", USER_AGENT.into()),
        ("Accept", "application/protobuf".into()),
        ("X-UPRX-APP-ID", identity.app_id.clone()),
        ("X-UPRX-APP-TYPE", String::new()),
        ("X-UPRX-APP-VERSION", identity.app_version.clone()),
        ("X-UPRX-AUTH-TOKEN", api_key.to_owned()),
        ("X-UPRX-OAUTH-TOKEN", creds.auth_token.clone()),
        ("X-UPRX-DEVICE-ID", identity.device_id.clone()),
        ("X-UPRX-DEVICE-MANUFACTURER", identity.manufacturer.clone()),
        ("X-UPRX-DEVICE-MODEL", identity.device_type.clone()),
        ("X-UPRX-FIRMWARE", identity.software_version.clone()),
        ("X-UPRX-OS-VERSION", identity.os_version.clone()),
        ("X-UPRX-PLATFORM", identity.os.clone()),
        ("X-UPRX-RETRY-COUNT", "0".into()),
        ("X-UPRX-SPEECHKIT-VERSION", SPEECHKIT_VERSION.into()),
        ("X-UPRX-CONNECTION-PRIORITY", "UserAction".into()),
        ("X-UPRX-SSID", ssid.to_owned()),
        ("X-UPRX-UUID", identity.uuid.clone()),
        ("X-UPRX-UID", creds.uid.to_string()),
    ]
}

/// Handle to a running persistent UniProxy connection.
#[derive(Clone)]
pub struct UniProxyHandle {
    outbound: mpsc::UnboundedSender<Vec<u8>>,
    events: broadcast::Sender<UniProxyEvent>,
    identity: Arc<DeviceIdentity>,
    settings: Arc<UniProxySettings>,
    next_stream_id: Arc<AtomicI64>,
}

/// Active streaming voice request (`VoiceInput`).
pub struct VoiceStream {
    outbound: mpsc::UnboundedSender<Vec<u8>>,
    pub message_id: String,
    pub request_id: String,
    pub stream_id: u32,
}

impl VoiceStream {
    pub fn send_audio(&self, opus_chunk: &[u8]) -> Result<()> {
        self.outbound
            .send(wire::audio_frame(self.stream_id, opus_chunk))
            .map_err(|_| anyhow::anyhow!("uniproxy session closed"))
    }

    pub fn close(&self, reason: CloseReason) -> Result<()> {
        self.outbound
            .send(encode_stream_close(
                i64::from(self.stream_id),
                &new_id(),
                reason,
            ))
            .map_err(|_| anyhow::anyhow!("uniproxy session closed"))
    }

    pub fn cancel(&self) -> Result<()> {
        self.outbound
            .send(encode_cancel(&new_id(), &self.message_id))
            .map_err(|_| anyhow::anyhow!("uniproxy session closed"))
    }
}

impl UniProxyHandle {
    /// Connects to UniProxy, sends `SynchronizeStateRequest`, waits for
    /// `SynchronizeStateResponse`, and spawns the background reader/writer loop.
    /// The receiver sees every event of the session, even an early disconnect.
    pub async fn connect(
        settings: UniProxySettings,
        identity: DeviceIdentity,
        creds: Credentials,
    ) -> Result<(Self, String, broadcast::Receiver<UniProxyEvent>)> {
        let ssid = new_id();
        let mut request = settings
            .url
            .as_str()
            .into_client_request()
            .context("build UniProxy WS request")?;
        for (name, val) in build_handshake_headers(&identity, &creds, &settings.api_key, &ssid) {
            if let (Ok(hname), Ok(hval)) = (HeaderName::try_from(name), HeaderValue::from_str(&val))
            {
                request.headers_mut().insert(hname, hval);
            }
        }
        let (mut ws, _) =
            tokio::time::timeout(CONNECT_TIMEOUT, tokio_tungstenite::connect_async(request))
                .await
                .with_context(|| format!("connect {} timeout", settings.url))?
                .map_err(|err| match err {
                    WsError::Http(resp) if matches!(resp.status().as_u16(), 401 | 403) => {
                        TokenRefused(format!("HTTP {}", resp.status())).into()
                    }
                    err => anyhow::Error::from(err),
                })
                .with_context(|| format!("connect {}", settings.url))?;

        let sync_id = new_id();
        let sync_frame = encode_sync_state(
            &sync_id,
            &creds.auth_token,
            creds.uid,
            &settings.api_key,
            &identity,
            &settings.lang,
            &settings.timezone,
        );
        let session_id = tokio::time::timeout(HELLO_TIMEOUT, async {
            ws.send(Message::binary(sync_frame))
                .await
                .context("send SynchronizeStateRequest")?;
            while let Some(msg) = ws.next().await {
                let msg = msg.context("read SynchronizeStateResponse")?;
                match msg {
                    Message::Binary(data) => {
                        if let Some(UniProxyEvent::Connected { session_id }) =
                            decode_incoming(&data)
                        {
                            return Ok::<_, anyhow::Error>(session_id);
                        }
                        let preview_len = data.len().min(64);
                        log(format_args!(
                            "uniproxy hello binary ({}B): {:02x?}",
                            data.len(),
                            &data[..preview_len]
                        ));
                    }
                    Message::Text(text) => {
                        let reason = format!("text during hello: {text}");
                        return Err(TokenRefused(reason).into());
                    }
                    Message::Close(frame) => {
                        let reason = format!("closed during hello: {frame:?}");
                        return Err(TokenRefused(reason).into());
                    }
                    Message::Ping(p) => {
                        let _ = ws.send(Message::Pong(p)).await;
                    }
                    _ => {}
                }
            }
            bail!("UniProxy closed before SynchronizeStateResponse")
        })
        .await
        .context("SynchronizeStateResponse timeout")??;

        let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Vec<u8>>();
        let (ev_tx, ev_rx) = broadcast::channel::<UniProxyEvent>(256);

        let loop_ev = ev_tx.clone();
        let loop_out = out_tx.clone();
        let sess = session_id.clone();
        tokio::spawn(async move {
            let _ = loop_ev.send(UniProxyEvent::Connected { session_id: sess });
            let mut ping = tokio::time::interval(PING_EVERY);
            ping.tick().await;
            let mut heard = true;
            let reason = loop {
                tokio::select! {
                    frame = out_rx.recv() => {
                        let Some(frame) = frame else {
                            let _ = ws.close(None).await;
                            break "handle dropped".to_owned();
                        };
                        if let Err(err) = send(&mut ws, Message::binary(frame)).await {
                            break format!("send: {err:#}");
                        }
                    }
                    msg = ws.next() => {
                        heard = true;
                        match msg {
                            Some(Ok(Message::Binary(data))) => {
                                if let Some((ev, ack_id)) = decode_with_ack(&data) {
                                    if let Some(ref_id) = ack_id {
                                        let _ = loop_out.send(encode_ack(&new_id(), &ref_id));
                                    }
                                    let _ = loop_ev.send(ev);
                                }
                            }
                            Some(Ok(Message::Ping(payload))) => {
                                if let Err(err) = send(&mut ws, Message::Pong(payload)).await {
                                    break format!("pong: {err:#}");
                                }
                            }
                            Some(Ok(Message::Close(_))) => break "server closed".to_owned(),
                            Some(Ok(_)) => {}
                            Some(Err(err)) => break format!("read: {err}"),
                            None => break "eof".to_owned(),
                        }
                    }
                    _ = ping.tick() => {
                        if !std::mem::take(&mut heard) {
                            break "no pong".to_owned();
                        }
                        if let Err(err) = send(&mut ws, Message::Ping(Vec::new().into())).await {
                            break format!("ping: {err:#}");
                        }
                    }
                }
            };
            log(format_args!("uniproxy: disconnected ({reason})"));
            let _ = loop_ev.send(UniProxyEvent::Disconnected { reason });
        });

        let handle = Self {
            outbound: out_tx,
            events: ev_tx,
            identity: Arc::new(identity),
            settings: Arc::new(settings),
            next_stream_id: Arc::new(AtomicI64::new(1)),
        };
        Ok((handle, session_id, ev_rx))
    }

    pub fn subscribe(&self) -> broadcast::Receiver<UniProxyEvent> {
        self.events.subscribe()
    }

    /// Sends a frame as it is.
    pub fn send(&self, frame: Vec<u8>) -> Result<()> {
        self.outbound
            .send(frame)
            .map_err(|_| anyhow::anyhow!("uniproxy session closed"))
    }

    /// The ID for a new stream of audio to the cloud.
    pub fn new_stream(&self) -> u32 {
        self.next_stream_id.fetch_add(2, Ordering::Relaxed) as u32
    }

    /// Takes back the request sent as `message_id`.
    pub fn cancel(&self, message_id: &str) -> Result<()> {
        self.send(encode_cancel(&new_id(), message_id))
    }

    /// Starts a streaming `VoiceInput` turn.
    pub fn start_voice_input(
        &self,
        oauth_token: &str,
        device_state: DeviceStateFull,
    ) -> Result<VoiceStream> {
        let stream_id = self.next_stream_id.fetch_add(2, Ordering::Relaxed);
        let message_id = new_id();
        let request_id = new_id();
        let frame = encode_voice_input(
            &message_id,
            &request_id,
            stream_id,
            oauth_token,
            &self.identity,
            device_state,
            &self.settings.lang,
            &self.settings.timezone,
            &self.settings.topic,
        );
        self.outbound
            .send(frame)
            .map_err(|_| anyhow::anyhow!("uniproxy session closed"))?;
        Ok(VoiceStream {
            outbound: self.outbound.clone(),
            message_id,
            request_id,
            stream_id: stream_id as u32,
        })
    }

    /// Sends a typed `TextInput` request followed by `ContinueRequest`.
    pub fn send_text_input(
        &self,
        oauth_token: &str,
        text: &str,
        device_state: DeviceStateFull,
    ) -> Result<(String, String)> {
        let message_id = new_id();
        let request_id = new_id();
        let frame = encode_text_or_action(
            &message_id,
            &request_id,
            oauth_token,
            &self.identity,
            device_state,
            &self.settings.lang,
            &self.settings.timezone,
            &self.settings.topic,
            text_input_event(text),
        );
        self.outbound
            .send(frame)
            .map_err(|_| anyhow::anyhow!("uniproxy session closed"))?;
        self.outbound
            .send(encode_continue(&new_id(), &message_id))
            .map_err(|_| anyhow::anyhow!("uniproxy session closed"))?;
        Ok((message_id, request_id))
    }

    /// Sends a `ServerAction` callback (e.g. directive `on_started`/`on_finished`).
    pub fn send_server_action(
        &self,
        oauth_token: &str,
        name: &str,
        payload: Option<prost_types::Struct>,
        device_state: DeviceStateFull,
    ) -> Result<String> {
        let message_id = new_id();
        let request_id = new_id();
        let frame = encode_text_or_action(
            &message_id,
            &request_id,
            oauth_token,
            &self.identity,
            device_state,
            &self.settings.lang,
            &self.settings.timezone,
            &self.settings.topic,
            server_action_event(name, payload),
        );
        self.outbound
            .send(frame)
            .map_err(|_| anyhow::anyhow!("uniproxy session closed"))?;
        Ok(message_id)
    }
}

async fn send<S>(ws: &mut S, message: Message) -> Result<()>
where
    S: SinkExt<Message, Error = WsError> + Unpin,
{
    tokio::time::timeout(SEND_TIMEOUT, ws.send(message))
        .await
        .context("timeout")??;
    Ok(())
}

fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

fn decode_incoming(data: &[u8]) -> Option<UniProxyEvent> {
    decode_with_ack(data).map(|(ev, _)| ev)
}

/// Decodes a binary server frame into a [`UniProxyEvent`] plus an optional
/// `message_id` to `Ack` (used for cloud `Push` events).
fn decode_with_ack(data: &[u8]) -> Option<(UniProxyEvent, Option<String>)> {
    let Some(body) = data.strip_prefix(PREFIX.as_slice()) else {
        let (head, audio) = data.split_first_chunk::<4>()?;
        return Some((
            UniProxyEvent::TtsAudio {
                stream_id: u32::from_be_bytes(*head),
                data: audio.to_vec(),
            },
            None,
        ));
    };
    let msg = ServerMessage::decode(body).ok()?.message?;
    match msg {
        server_message::Message::StreamControl(c) => Some((
            UniProxyEvent::StreamClosed {
                stream_id: c.stream_id,
            },
            None,
        )),
        server_message::Message::Event(ev) => {
            let header = ev.header.unwrap_or(EventHeader::default());
            let event = ev.event?;
            match event {
                S::SynchronizeStateResponse(r) => Some((
                    UniProxyEvent::Connected {
                        session_id: r.session_id,
                    },
                    None,
                )),
                S::SpotterValidation(v) => Some((
                    UniProxyEvent::SpotterValidation {
                        ref_message_id: header.ref_message_id,
                        validation: v,
                    },
                    None,
                )),
                S::AsrResult(r) => Some((
                    UniProxyEvent::AsrResult {
                        ref_message_id: header.ref_message_id,
                        result: r,
                    },
                    None,
                )),
                S::AliceResponse(r) => Some((
                    UniProxyEvent::AliceResponse {
                        ref_message_id: header.ref_message_id,
                        response: r,
                    },
                    None,
                )),
                S::DeferredAliceResponse(r) => {
                    Some((UniProxyEvent::DeferredResponse { response: r }, None))
                }
                S::TtsSpeak(t) => Some((
                    UniProxyEvent::TtsStart {
                        ref_message_id: header.ref_message_id,
                        stream_id: header.stream_id.unwrap_or_default(),
                        speak: t,
                    },
                    None,
                )),
                S::Push(p) => {
                    let ack = (!header.message_id.is_empty()).then_some(header.message_id);
                    Some((
                        UniProxyEvent::Push {
                            push_ids: p.push_ids,
                            directives: p.directives,
                        },
                        ack,
                    ))
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::legacy::wire::{ClientFrame, decode_client, encode_server};
    use crate::proto::client_event::Event as C;
    use crate::proto::{
        AliceResponseHeader, AsrRecognition, AsrResponseCode, AsrWord, OutputSpeech, Push,
        ServerEvent, SpotterResult, SynchronizeStateResponse, VoiceResponse, client_message,
    };
    use tokio::net::TcpListener;

    fn test_identity() -> DeviceIdentity {
        DeviceIdentity {
            device_id: "L00TEST0000001".into(),
            device_type: "yandexmicro".into(),
            manufacturer: "Yandex".into(),
            software_version: "0.369.1.46.4778262442.20261013.297".into(),
            os: "Linux".into(),
            os_version: "1.0".into(),
            app_id: "aliced".into(),
            app_version: "1.0".into(),
            uuid: "0123456789abcdef0123456789abcdef".into(),
            ..DeviceIdentity::default()
        }
    }

    fn server_event(header: EventHeader, event: S) -> Vec<u8> {
        encode_server(&ServerMessage {
            message: Some(server_message::Message::Event(ServerEvent {
                header: Some(header),
                event: Some(event),
            })),
        })
    }

    #[tokio::test]
    async fn persistent_session_handles_voice_turn_tts_and_push_ack() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut seen_headers = false;
            let mut ws = tokio_tungstenite::accept_hdr_async(
                tcp,
                |req: &tokio_tungstenite::tungstenite::handshake::server::Request, resp| {
                    assert_eq!(req.headers()["x-uprx-device-id"], "L00TEST0000001");
                    assert_eq!(req.headers()["x-uprx-device-model"], "yandexmicro");
                    assert_eq!(req.headers()["x-uprx-oauth-token"], "tok-123");
                    seen_headers = true;
                    Ok(resp)
                },
            )
            .await
            .unwrap();
            assert!(seen_headers);

            // 1. Expect SynchronizeStateRequest
            let Message::Binary(sync_bytes) = ws.next().await.unwrap().unwrap() else {
                panic!()
            };
            let ClientFrame::Proto(sync) = decode_client(&sync_bytes).unwrap() else {
                panic!()
            };
            let sync_id = match sync.message {
                Some(client_message::Message::Event(ev)) => {
                    assert!(matches!(ev.event, Some(C::SynchronizeStateRequest(_))));
                    ev.header.unwrap().message_id
                }
                _ => panic!("expected sync"),
            };
            ws.send(Message::binary(server_event(
                EventHeader {
                    message_id: "s-sync".into(),
                    ref_message_id: sync_id,
                    ..Default::default()
                },
                S::SynchronizeStateResponse(SynchronizeStateResponse {
                    session_id: "sess-lite-1".into(),
                }),
            )))
            .await
            .unwrap();

            // 2. Expect VoiceInput + audio frame
            let Message::Binary(v_bytes) = ws.next().await.unwrap().unwrap() else {
                panic!()
            };
            let ClientFrame::Proto(v_msg) = decode_client(&v_bytes).unwrap() else {
                panic!()
            };
            let voice_msg_id = match v_msg.message {
                Some(client_message::Message::Event(ev)) => {
                    assert!(matches!(ev.event, Some(C::VoiceInput(_))));
                    ev.header.unwrap().message_id
                }
                _ => panic!("expected voice input"),
            };
            let Message::Binary(audio_bytes) = ws.next().await.unwrap().unwrap() else {
                panic!()
            };
            assert!(matches!(
                decode_client(&audio_bytes).unwrap(),
                ClientFrame::Audio { stream: 1, data } if data == b"OggS-test"
            ));
            // Send SpotterValidation::Ok + AsrResult + AliceResponse(should_listen) + TtsSpeak + Audio
            ws.send(Message::binary(server_event(
                EventHeader {
                    message_id: "s-sv".into(),
                    ref_message_id: voice_msg_id.clone(),
                    ..Default::default()
                },
                S::SpotterValidation(SpotterValidation {
                    result: SpotterResult::Ok as i32,
                    canceled_cause_of_multiactivation: Some(false),
                }),
            )))
            .await
            .unwrap();

            ws.send(Message::binary(server_event(
                EventHeader {
                    message_id: "s-asr".into(),
                    ref_message_id: voice_msg_id.clone(),
                    ..Default::default()
                },
                S::AsrResult(AsrResult {
                    response_code: Some(AsrResponseCode::Ok as i32),
                    messages_count: Some(1),
                    end_of_utt: Some(true),
                    recognition: vec![AsrRecognition {
                        confidence: Some(1.0),
                        normalized: Some("какая погода".into()),
                        words: vec![AsrWord {
                            value: Some("погода".into()),
                            confidence: Some(1.0),
                        }],
                    }],
                }),
            )))
            .await
            .unwrap();

            ws.send(Message::binary(server_event(
                EventHeader {
                    message_id: "s-resp".into(),
                    ref_message_id: voice_msg_id.clone(),
                    ..Default::default()
                },
                S::AliceResponse(Box::new(AliceResponse {
                    header: Some(AliceResponseHeader {
                        request_id: Some("r1".into()),
                        ..Default::default()
                    }),
                    voice_response: Some(VoiceResponse {
                        output_speech: Some(OutputSpeech {
                            text: Some("Сегодня солнечно".into()),
                        }),
                        should_listen: true,
                        has_voice_response: true,
                    }),
                    response: None,
                })),
            )))
            .await
            .unwrap();

            ws.send(Message::binary(server_event(
                EventHeader {
                    message_id: "s-tts".into(),
                    ref_message_id: voice_msg_id,
                    stream_id: Some(2),
                    ..Default::default()
                },
                S::TtsSpeak(TtsSpeak {
                    format: "audio/opus".into(),
                    ..Default::default()
                }),
            )))
            .await
            .unwrap();
            ws.send(Message::binary(wire::audio_frame(2, b"OPUS-TTS-DATA")))
                .await
                .unwrap();

            // 3. Send Push and verify client replies with Ack
            ws.send(Message::binary(server_event(
                EventHeader {
                    message_id: "s-push-99".into(),
                    ..Default::default()
                },
                S::Push(Push {
                    push_ids: vec!["pid-1".into()],
                    directives: vec![crate::legacy::test_directives::sound_set_level_directive(6)],
                }),
            )))
            .await
            .unwrap();

            let Message::Binary(ack_bytes) = ws.next().await.unwrap().unwrap() else {
                panic!()
            };
            let ClientFrame::Proto(ack) = decode_client(&ack_bytes).unwrap() else {
                panic!()
            };
            assert!(matches!(
                ack.message,
                Some(client_message::Message::Event(ev)) if matches!(ev.event, Some(C::Ack(_)))
            ));
        });

        let settings = UniProxySettings {
            url: format!("ws://{addr}/uni.ws"),
            ..UniProxySettings::default()
        };
        let (handle, session_id, mut events) = UniProxyHandle::connect(
            settings,
            test_identity(),
            Credentials {
                uid: 42,
                auth_token: "tok-123".into(),
            },
        )
        .await
        .unwrap();
        assert_eq!(session_id, "sess-lite-1");

        let stream = handle
            .start_voice_input(
                "tok-123",
                DeviceStateFull {
                    device_id: "L00TEST0000001".into(),
                    sound_level: 5,
                    ..DeviceStateFull::default()
                },
            )
            .unwrap();
        stream.send_audio(b"OggS-test").unwrap();

        let mut got_validation = false;
        let mut got_should_listen = false;
        let mut got_tts = Vec::new();
        let mut got_push = false;
        while !(got_validation && got_should_listen && !got_tts.is_empty() && got_push) {
            match events.recv().await.unwrap() {
                UniProxyEvent::SpotterValidation { validation, .. } => {
                    assert_eq!(validation.result, SpotterResult::Ok as i32);
                    got_validation = true;
                }
                UniProxyEvent::AliceResponse { response, .. } => {
                    got_should_listen = response.voice_response.unwrap().should_listen;
                }
                UniProxyEvent::TtsAudio { stream_id: 2, data } => {
                    got_tts.extend(data);
                }
                UniProxyEvent::Push {
                    push_ids,
                    directives,
                } => {
                    assert_eq!(push_ids, vec!["pid-1"]);
                    assert_eq!(directives[0].name, "sound_set_level");
                    got_push = true;
                }
                _ => {}
            }
        }
        assert_eq!(got_tts, b"OPUS-TTS-DATA");
        server.await.unwrap();
    }

    /// Answers the hello and then leaves the session to `after`.
    async fn session<F>(
        after: impl FnOnce(tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>) -> F,
    ) -> (UniProxyHandle, broadcast::Receiver<UniProxyEvent>)
    where
        F: Future<Output = ()> + Send + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let settings = UniProxySettings {
            url: format!("ws://{}/uni.ws", listener.local_addr().unwrap()),
            ..UniProxySettings::default()
        };
        let creds = Credentials {
            uid: 42,
            auth_token: "tok-123".into(),
        };
        let (connected, server) = tokio::join!(
            UniProxyHandle::connect(settings, test_identity(), creds),
            async {
                let (tcp, _) = listener.accept().await.unwrap();
                let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
                ws.next().await.unwrap().unwrap();
                ws.send(Message::binary(server_event(
                    EventHeader::default(),
                    S::SynchronizeStateResponse(SynchronizeStateResponse::default()),
                )))
                .await
                .unwrap();
                ws
            }
        );
        tokio::spawn(after(server));
        let (handle, _, events) = connected.unwrap();
        (handle, events)
    }

    async fn disconnect_reason(events: &mut broadcast::Receiver<UniProxyEvent>) -> String {
        loop {
            if let UniProxyEvent::Disconnected { reason } = events.recv().await.unwrap() {
                return reason;
            }
        }
    }

    #[tokio::test]
    async fn a_disconnect_right_after_the_hello_is_seen() {
        let (_handle, mut events) = session(|ws| async { drop(ws) }).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        disconnect_reason(&mut events).await;
    }

    #[tokio::test]
    async fn a_silent_link_is_dropped() {
        let (_handle, mut events) = session(|ws| async {
            let _open = ws;
            std::future::pending::<()>().await;
        })
        .await;
        tokio::time::pause();
        assert_eq!(disconnect_reason(&mut events).await, "no pong");
    }
}
