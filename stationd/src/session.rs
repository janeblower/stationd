//! Uniproxy server-side state machine for one aliced connection.
//!
//! The session is pure: it turns decoded client frames into protocol replies and
//! asks the caller to produce answers via [`Effect::Answer`]. The caller later
//! feeds results back through [`Session::recognized`] and either
//! [`Session::reply`] or the streaming trio [`Session::begin_reply`],
//! [`Session::reply_audio`] and [`Session::end_reply`].

use std::collections::BTreeMap;

use crate::device::{Player, SAY_ACTION, player_of, said_text};
use crate::proto::{
    AliceRequest, AliceResponse, AliceResponseHeader, AsrRecognition, AsrResponseCode, AsrResult,
    AsrWord, Card, ClientMessage, Close, Directive, EventHeader, InputStartAck, OutputSpeech, Push,
    Response, ServerEvent, ServerMessage, SpotterResult, SpotterValidation, StreamControl,
    SynchronizeStateResponse, TtsSpeak, Unit, VoiceResponse, client_event::Event as ClientEv,
    client_message, server_event::Event as ServerEv, server_message, stream_control,
};
use crate::wire::ClientFrame;

/// Upper bound for buffered user audio, about two minutes of Opus speech.
const MAX_UTTERANCE_BYTES: usize = 2 << 20;
const TTS_FORMAT: &str = "audio/opus";

/// Something to send to aliced.
#[derive(Debug, Clone, PartialEq)]
pub enum Outbound {
    Proto(ServerMessage),
    Audio { stream: u32, data: Vec<u8> },
}

/// Work the caller must do in response to a client frame.
#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    Send(Outbound),
    /// The user finished speaking; recognize and answer this request.
    Answer(VoiceRequest),
    /// A pushed [`crate::device::say_directive`] came back as a request;
    /// answer it by speaking `text`.
    Say {
        message_id: String,
        text: String,
    },
    /// aliced cancelled the request; abort any work for it.
    Cancel {
        message_id: String,
    },
}

/// A finished user utterance.
#[derive(Debug, Clone, PartialEq)]
pub struct VoiceRequest {
    pub message_id: String,
    pub stream: u32,
    pub request_id: Option<String>,
    pub sequence_number: Option<u32>,
    /// Concatenated Ogg/Opus pages as sent by aliced.
    pub audio: Vec<u8>,
    /// The speaker's player when the request was made.
    pub player: Option<Player>,
}

/// Spoken answer to a [`VoiceRequest`].
#[derive(Debug, Clone, PartialEq)]
pub struct Reply {
    pub text: String,
    /// Complete Ogg/Opus stream.
    pub audio: Vec<u8>,
}

/// Source of unique message, session and response ids.
pub trait IdSource {
    fn next_id(&mut self) -> String;
}

pub struct UuidIds;

impl IdSource for UuidIds {
    fn next_id(&mut self) -> String {
        uuid::Uuid::new_v4().to_string()
    }
}

pub struct Session<I: IdSource> {
    ids: I,
    next_stream: u32,
    listening: Option<VoiceRequest>,
    in_flight: BTreeMap<String, VoiceRequest>,
    /// Requests whose speech is being streamed, with their TTS stream.
    speaking: BTreeMap<String, u32>,
}

impl<I: IdSource> Session<I> {
    pub fn new(ids: I) -> Self {
        Self {
            ids,
            next_stream: 2,
            listening: None,
            in_flight: BTreeMap::new(),
            speaking: BTreeMap::new(),
        }
    }

    pub fn on_frame(&mut self, frame: ClientFrame, now_micros: u64) -> Vec<Effect> {
        match frame {
            ClientFrame::Audio { stream, data } => {
                self.on_audio(stream, &data);
                Vec::new()
            }
            ClientFrame::Proto(ClientMessage { message: None }) => Vec::new(),
            ClientFrame::Proto(ClientMessage {
                message: Some(client_message::Message::StreamControl(ctl)),
            }) => self.on_stream_control(&ctl),
            ClientFrame::Proto(ClientMessage {
                message: Some(client_message::Message::Event(ev)),
            }) => {
                let header = ev.header.unwrap_or_default();
                match ev.event {
                    Some(event) => self.on_event(header, event, now_micros),
                    None => Vec::new(),
                }
            }
        }
    }

    /// Sends the final recognition result and closes the user's audio stream.
    pub fn recognized(&mut self, message_id: &str, text: &str) -> Vec<Outbound> {
        let Some(req) = self.in_flight.get(message_id) else {
            return Vec::new();
        };
        let stream = req.stream;
        let words = text
            .split_whitespace()
            .map(|w| AsrWord {
                value: Some(w.to_lowercase()),
                confidence: Some(1.0),
            })
            .collect();
        let asr = AsrResult {
            recognition: vec![AsrRecognition {
                words,
                confidence: Some(1.0),
                normalized: Some(text.to_owned()),
            }],
            response_code: Some(AsrResponseCode::Ok as i32),
            messages_count: Some(1),
            end_of_utt: Some(true),
        };
        let out = vec![
            self.event(message_id, None, ServerEv::AsrResult(asr)),
            self.close(stream),
        ];
        if text.trim().is_empty() {
            self.in_flight.remove(message_id);
        }
        out
    }

    /// Sends the answer card and its speech; finishes the request.
    pub fn reply(&mut self, message_id: &str, reply: Reply) -> Vec<Outbound> {
        let mut out = self.begin_reply(message_id, &reply.text);
        out.extend(self.reply_audio(message_id, reply.audio));
        out.extend(self.end_reply(message_id));
        out
    }

    /// Sends the answer card and opens the speech stream; the audio follows
    /// through [`Self::reply_audio`].
    pub fn begin_reply(&mut self, message_id: &str, text: &str) -> Vec<Outbound> {
        let Some(req) = self.in_flight.remove(message_id) else {
            return Vec::new();
        };
        let response = self.alice_response(&req, text);
        let stream = self.take_stream();
        self.speaking.insert(req.message_id, stream);
        vec![
            self.event(message_id, None, ServerEv::ServerRequestReady(Unit {})),
            self.event(
                message_id,
                None,
                ServerEv::AliceResponse(Box::new(response)),
            ),
            self.event(
                message_id,
                Some(stream),
                ServerEv::TtsSpeak(TtsSpeak {
                    format: TTS_FORMAT.into(),
                    ..Default::default()
                }),
            ),
        ]
    }

    /// Sends the next piece of the reply's Ogg/Opus stream.
    pub fn reply_audio(&mut self, message_id: &str, data: Vec<u8>) -> Vec<Outbound> {
        match self.speaking.get(message_id) {
            Some(&stream) => vec![Outbound::Audio { stream, data }],
            None => Vec::new(),
        }
    }

    /// Closes the speech stream; finishes the request.
    pub fn end_reply(&mut self, message_id: &str) -> Vec<Outbound> {
        match self.speaking.remove(message_id) {
            Some(stream) => vec![self.close(stream)],
            None => Vec::new(),
        }
    }

    /// Sends `directives` to aliced outside any request.
    pub fn push(&mut self, directives: Vec<Directive>) -> Outbound {
        let push = Push {
            push_ids: vec![self.ids.next_id()],
            directives,
        };
        let id = self.ids.next_id();
        self.event(&id, None, ServerEv::Push(push))
    }

    fn alice_response(&mut self, req: &VoiceRequest, text: &str) -> AliceResponse {
        AliceResponse {
            header: Some(AliceResponseHeader {
                request_id: req.request_id.clone(),
                response_id: Some(self.ids.next_id()),
                sequence_number: req.sequence_number,
                dialog_id: Some(String::new()),
            }),
            voice_response: Some(VoiceResponse {
                output_speech: Some(OutputSpeech {
                    text: Some(text.to_owned()),
                }),
                should_listen: false,
                has_voice_response: true,
            }),
            response: Some(Response {
                cards: vec![Card {
                    card_type: "simple_text".into(),
                    text: Some(text.to_owned()),
                    card_id: Some(self.ids.next_id()),
                }],
                directives: vec![tts_placeholder()],
            }),
        }
    }

    fn on_event(&mut self, header: EventHeader, event: ClientEv, now_micros: u64) -> Vec<Effect> {
        let id = header.message_id;
        match event {
            ClientEv::SynchronizeStateRequest(_) => {
                let session_id = self.ids.next_id();
                let resp =
                    ServerEv::SynchronizeStateResponse(SynchronizeStateResponse { session_id });
                vec![Effect::Send(self.event(&id, None, resp))]
            }
            ClientEv::RequestStat(_) => {
                vec![Effect::Send(self.event(
                    &id,
                    None,
                    ServerEv::RequestStatAck(Unit {}),
                ))]
            }
            ClientEv::VoiceInput(req) => self.start_voice(id, header.stream_id, req, now_micros),
            ClientEv::ContinueRequest(r) => self.finish_listening(&r.request_message_id),
            ClientEv::CancelRequest(r) => self.cancel(&r.request_message_id),
            ClientEv::TextInput(req) => self.text_input(id, req),
            ClientEv::MatchedUser(_)
            | ClientEv::Ack(_)
            | ClientEv::AsrRecognize(_)
            | ClientEv::TtsGenerate(_) => Vec::new(),
        }
    }

    fn start_voice(
        &mut self,
        message_id: String,
        stream: Option<i64>,
        req: AliceRequest,
        now_micros: u64,
    ) -> Vec<Effect> {
        let mut effects: Vec<Effect> = self
            .listening
            .take()
            .into_iter()
            .map(|old| old.message_id)
            .chain(std::mem::take(&mut self.in_flight).into_keys())
            .chain(std::mem::take(&mut self.speaking).into_keys())
            .map(|message_id| Effect::Cancel { message_id })
            .collect();
        let player = req.request.as_deref().and_then(player_of);
        let header = req.header.unwrap_or_default();
        self.listening = Some(VoiceRequest {
            message_id: message_id.clone(),
            stream: stream
                .and_then(|s| u32::try_from(s).ok())
                .unwrap_or_default(),
            request_id: header.request_id,
            sequence_number: header.sequence_number,
            audio: Vec::new(),
            player,
        });
        let ack = ServerEv::InputStartAck(InputStartAck {
            request_start_time: now_micros,
        });
        effects.push(Effect::Send(self.event(&message_id, None, ack)));
        effects
    }

    fn text_input(&mut self, message_id: String, req: AliceRequest) -> Vec<Effect> {
        let event = req.request.and_then(|r| r.event).unwrap_or_default();
        let header = req.header.unwrap_or_default();
        let request = VoiceRequest {
            message_id: message_id.clone(),
            stream: 0,
            request_id: header.request_id,
            sequence_number: header.sequence_number,
            audio: Vec::new(),
            player: None,
        };
        let said = (event.name.as_deref() == Some(SAY_ACTION))
            .then(|| said_text(event.payload.as_ref()))
            .flatten();
        let Some(text) = said else {
            // A command the spotter heard, as «стоп» after an answer: aliced
            // plays its error unless the request gets an answer in 15 s.
            return self.silent_reply(&request);
        };
        let text = text.to_owned();
        self.in_flight.insert(message_id.clone(), request);
        vec![Effect::Say { message_id, text }]
    }

    /// Finishes `req` with no speech and nothing to do.
    fn silent_reply(&mut self, req: &VoiceRequest) -> Vec<Effect> {
        let mut response = self.alice_response(req, "");
        response.voice_response = Some(VoiceResponse::default());
        response.response = Some(Response::default());
        let id = &req.message_id;
        vec![
            Effect::Send(self.event(id, None, ServerEv::ServerRequestReady(Unit {}))),
            Effect::Send(self.event(id, None, ServerEv::AliceResponse(Box::new(response)))),
        ]
    }

    fn on_audio(&mut self, stream: u32, data: &[u8]) {
        if let Some(req) = self.listening.as_mut().filter(|r| r.stream == stream)
            && req.audio.len() + data.len() <= MAX_UTTERANCE_BYTES
        {
            req.audio.extend_from_slice(data);
        }
    }

    fn on_stream_control(&mut self, ctl: &StreamControl) -> Vec<Effect> {
        let Some(id) = self
            .listening
            .as_ref()
            .filter(|r| i64::from(r.stream) == ctl.stream_id)
            .map(|r| r.message_id.clone())
        else {
            return Vec::new();
        };
        match ctl.action {
            Some(stream_control::Action::Close(_)) => self.finish_listening(&id),
            // The wake word is already verified on the device; confirming it at
            // once lets aliced run local fast commands without waiting.
            Some(stream_control::Action::SpotterEnd(_)) => {
                // aliced sends the wake word as its own Ogg stream before the query.
                if let Some(req) = self.listening.as_mut() {
                    req.audio.clear();
                }
                let ok = ServerEv::SpotterValidation(SpotterValidation {
                    result: SpotterResult::Ok as i32,
                    canceled_cause_of_multiactivation: Some(false),
                });
                vec![Effect::Send(self.event(&id, None, ok))]
            }
            None => Vec::new(),
        }
    }

    fn finish_listening(&mut self, message_id: &str) -> Vec<Effect> {
        match self.listening.take() {
            Some(req) if req.message_id == message_id => {
                self.in_flight.insert(req.message_id.clone(), req.clone());
                vec![Effect::Answer(req)]
            }
            other => {
                self.listening = other;
                Vec::new()
            }
        }
    }

    fn cancel(&mut self, message_id: &str) -> Vec<Effect> {
        let was_listening = self
            .listening
            .take_if(|r| r.message_id == message_id)
            .is_some();
        let was_in_flight = self.in_flight.remove(message_id).is_some();
        let was_speaking = self.speaking.remove(message_id).is_some();
        if was_listening || was_in_flight || was_speaking {
            vec![Effect::Cancel {
                message_id: message_id.to_owned(),
            }]
        } else {
            Vec::new()
        }
    }

    fn take_stream(&mut self) -> u32 {
        let stream = self.next_stream;
        self.next_stream += 2;
        stream
    }

    fn event(&mut self, ref_id: &str, stream: Option<u32>, event: ServerEv) -> Outbound {
        Outbound::Proto(ServerMessage {
            message: Some(server_message::Message::Event(ServerEvent {
                header: Some(EventHeader {
                    message_id: self.ids.next_id(),
                    ref_message_id: ref_id.to_owned(),
                    stream_id: stream.map(i64::from),
                    ..EventHeader::default()
                }),
                event: Some(event),
            })),
        })
    }

    fn close(&mut self, stream: u32) -> Outbound {
        Outbound::Proto(ServerMessage {
            message: Some(server_message::Message::StreamControl(StreamControl {
                stream_id: i64::from(stream),
                message_id: self.ids.next_id(),
                action: Some(stream_control::Action::Close(Close::default())),
            })),
        })
    }
}

fn tts_placeholder() -> Directive {
    let channel = prost_types::Value {
        kind: Some(prost_types::value::Kind::StringValue("Dialog".into())),
    };
    Directive {
        directive_type: "client_action".into(),
        name: "tts_play_placeholder".into(),
        analytics_type: "tts_play_placeholder".into(),
        is_led_silent: true,
        payload: Some(prost_types::Struct {
            fields: [("channel".to_owned(), channel)].into(),
        }),
        payload_raw: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::say_directive;
    use crate::proto::{
        AliceEvent, AliceRequestBody, AliceRequestHeader, ClientEvent, CloseReason, RequestRef,
        RequestStat,
    };

    struct SeqIds(u32);

    impl IdSource for SeqIds {
        fn next_id(&mut self) -> String {
            self.0 += 1;
            format!("s{}", self.0)
        }
    }

    fn session() -> Session<SeqIds> {
        Session::new(SeqIds(0))
    }

    fn event(id: &str, stream: Option<i64>, ev: ClientEv) -> ClientFrame {
        ClientFrame::Proto(ClientMessage {
            message: Some(client_message::Message::Event(ClientEvent {
                header: Some(EventHeader {
                    message_id: id.into(),
                    stream_id: stream,
                    ..EventHeader::default()
                }),
                event: Some(ev),
            })),
        })
    }

    fn voice_input(id: &str, stream: i64) -> ClientFrame {
        event(
            id,
            Some(stream),
            ClientEv::VoiceInput(AliceRequest {
                header: Some(AliceRequestHeader {
                    request_id: Some(format!("req-{id}")),
                    prev_req_id: None,
                    sequence_number: Some(7),
                }),
                request: None,
            }),
        )
    }

    fn client_close(stream: i64) -> ClientFrame {
        ClientFrame::Proto(ClientMessage {
            message: Some(client_message::Message::StreamControl(StreamControl {
                stream_id: stream,
                message_id: "c-close".into(),
                action: Some(stream_control::Action::Close(Close {
                    reason: CloseReason::Cancel as i32,
                })),
            })),
        })
    }

    fn spotter_end(stream: i64) -> ClientFrame {
        ClientFrame::Proto(ClientMessage {
            message: Some(client_message::Message::StreamControl(StreamControl {
                stream_id: stream,
                message_id: "se".into(),
                action: Some(stream_control::Action::SpotterEnd(Unit {})),
            })),
        })
    }

    fn audio(stream: u32, data: &[u8]) -> ClientFrame {
        ClientFrame::Audio {
            stream,
            data: data.to_vec(),
        }
    }

    fn server_event(out: &Outbound) -> (&EventHeader, &ServerEv) {
        match out {
            Outbound::Proto(ServerMessage {
                message:
                    Some(server_message::Message::Event(ServerEvent {
                        header: Some(h),
                        event: Some(e),
                    })),
            }) => (h, e),
            other => panic!("expected server event, got {other:?}"),
        }
    }

    fn sent(effects: &[Effect]) -> Vec<&Outbound> {
        effects
            .iter()
            .filter_map(|e| match e {
                Effect::Send(o) => Some(o),
                _ => None,
            })
            .collect()
    }

    fn closed_stream(out: &Outbound) -> i64 {
        match out {
            Outbound::Proto(ServerMessage {
                message: Some(server_message::Message::StreamControl(c)),
            }) if matches!(c.action, Some(stream_control::Action::Close(_))) => c.stream_id,
            other => panic!("expected close, got {other:?}"),
        }
    }

    fn answer_of(effects: Vec<Effect>) -> VoiceRequest {
        match effects.as_slice() {
            [Effect::Answer(req)] => req.clone(),
            other => panic!("expected single Answer, got {other:?}"),
        }
    }

    fn text_input(id: &str, name: &str, text: &str) -> ClientFrame {
        let payload = prost_types::Struct {
            fields: [(
                "text".to_owned(),
                prost_types::Value {
                    kind: Some(prost_types::value::Kind::StringValue(text.into())),
                },
            )]
            .into(),
        };
        event(
            id,
            None,
            ClientEv::TextInput(AliceRequest {
                header: Some(AliceRequestHeader {
                    request_id: Some(format!("req-{id}")),
                    prev_req_id: None,
                    sequence_number: None,
                }),
                request: Some(Box::new(AliceRequestBody {
                    event: Some(AliceEvent {
                        name: Some(name.into()),
                        payload: Some(payload),
                    }),
                    ..AliceRequestBody::default()
                })),
            }),
        )
    }

    #[test]
    fn say_action_comes_back_as_a_request_to_speak() {
        let mut s = session();
        let fx = s.on_frame(text_input("t1", SAY_ACTION, "Купить хлеб"), 0);
        assert_eq!(
            fx,
            [Effect::Say {
                message_id: "t1".into(),
                text: "Купить хлеб".into()
            }]
        );
        let out = s.reply(
            "t1",
            Reply {
                text: "Купить хлеб".into(),
                audio: b"OggS".to_vec(),
            },
        );
        assert_eq!(out.len(), 5);
        let ServerEv::AliceResponse(resp) = server_event(&out[1]).1 else {
            panic!()
        };
        let header = resp.header.as_ref().unwrap();
        assert_eq!(header.request_id.as_deref(), Some("req-t1"));
    }

    #[test]
    fn other_text_input_gets_a_silent_answer() {
        let mut s = session();
        let fx = s.on_frame(text_input("t1", "other", "стоп"), 0);
        let out: Vec<Outbound> = fx
            .into_iter()
            .map(|e| match e {
                Effect::Send(o) => o,
                other => panic!("expected only sends, got {other:?}"),
            })
            .collect();
        assert_eq!(out.len(), 2);
        assert!(matches!(
            server_event(&out[0]).1,
            ServerEv::ServerRequestReady(_)
        ));
        let ServerEv::AliceResponse(resp) = server_event(&out[1]).1 else {
            panic!()
        };
        let resp = resp.clone();
        assert_eq!(resp.header.unwrap().request_id.as_deref(), Some("req-t1"));
        let voice = resp.voice_response.unwrap();
        assert!(!voice.has_voice_response && voice.output_speech.is_none());
        let response = resp.response.unwrap();
        assert!(response.cards.is_empty() && response.directives.is_empty());
        assert!(s.reply_audio("t1", vec![1]).is_empty());
    }

    #[test]
    fn push_carries_directives() {
        let mut s = session();
        let d = say_directive("Пора");
        let out = s.push(vec![d.clone()]);
        let ServerEv::Push(push) = server_event(&out).1 else {
            panic!()
        };
        assert_eq!(push.directives, [d]);
        assert_eq!(push.directives[0].directive_type, "server_action");
        assert_eq!(push.directives[0].name, SAY_ACTION);
    }

    #[test]
    fn synchronize_state_gets_a_session() {
        let mut s = session();
        let fx = s.on_frame(
            event("c1", None, ClientEv::SynchronizeStateRequest(Unit {})),
            0,
        );
        let (h, ev) = server_event(sent(&fx)[0]);
        assert_eq!(h.ref_message_id, "c1");
        assert!(matches!(ev, ServerEv::SynchronizeStateResponse(r) if !r.session_id.is_empty()));
    }

    #[test]
    fn request_stat_is_acknowledged() {
        let mut s = session();
        let stat = ClientEv::RequestStat(RequestStat {
            request_message_id: "old".into(),
            error: None,
        });
        let fx = s.on_frame(event("c2", None, stat), 0);
        let (h, ev) = server_event(sent(&fx)[0]);
        assert_eq!(h.ref_message_id, "c2");
        assert!(matches!(ev, ServerEv::RequestStatAck(_)));
    }

    #[test]
    fn voice_input_is_acknowledged_with_start_time() {
        let mut s = session();
        let fx = s.on_frame(voice_input("v1", 1), 1_234);
        let (h, ev) = server_event(sent(&fx)[0]);
        assert_eq!(h.ref_message_id, "v1");
        assert!(matches!(ev, ServerEv::InputStartAck(a) if a.request_start_time == 1_234));
    }

    #[test]
    fn continue_request_hands_over_collected_audio() {
        let mut s = session();
        s.on_frame(voice_input("v1", 1), 0);
        s.on_frame(audio(1, b"Ogg1"), 0);
        s.on_frame(audio(3, b"other"), 0);
        s.on_frame(audio(1, b"Ogg2"), 0);
        let cont = ClientEv::ContinueRequest(RequestRef {
            request_message_id: "v1".into(),
        });
        let req = answer_of(s.on_frame(event("c3", None, cont), 0));
        assert_eq!(req.message_id, "v1");
        assert_eq!(req.stream, 1);
        assert_eq!(req.request_id.as_deref(), Some("req-v1"));
        assert_eq!(req.sequence_number, Some(7));
        assert_eq!(req.audio, b"Ogg1Ogg2");
    }

    #[test]
    fn the_answer_carries_the_player_the_request_reported() {
        use crate::proto::{AudioPlayer, CurrentlyPlaying, DeviceState};
        let mut s = session();
        let state = DeviceState {
            audio_player: Some(AudioPlayer {
                player_state: Some(2),
                offset_ms: Some(5),
                currently_playing: Some(CurrentlyPlaying {
                    stream_id: Some("m1".into()),
                }),
            }),
        };
        let req = AliceRequest {
            header: None,
            request: Some(Box::new(AliceRequestBody {
                device_state: Some(state),
                ..AliceRequestBody::default()
            })),
        };
        s.on_frame(event("v1", Some(1), ClientEv::VoiceInput(req)), 0);
        let req = answer_of(s.on_frame(client_close(1), 0));
        let player = req.player.unwrap();
        assert_eq!((player.state, player.stream_id.as_str()), ("playing", "m1"));
        s.on_frame(voice_input("v2", 3), 0);
        assert_eq!(answer_of(s.on_frame(client_close(3), 0)).player, None);
    }

    #[test]
    fn client_closing_the_stream_ends_the_utterance() {
        let mut s = session();
        s.on_frame(voice_input("v1", 5), 0);
        let req = answer_of(s.on_frame(client_close(5), 0));
        assert_eq!(req.message_id, "v1");
        assert!(s.on_frame(client_close(5), 0).is_empty());
    }

    #[test]
    fn spotter_end_is_confirmed_at_once() {
        let mut s = session();
        s.on_frame(voice_input("v1", 3), 0);
        let effects = s.on_frame(spotter_end(3), 0);
        let out = sent(&effects);
        assert_eq!(out.len(), 1);
        let (h, ev) = server_event(out[0]);
        assert_eq!(h.ref_message_id, "v1");
        let ServerEv::SpotterValidation(v) = ev else {
            panic!("{ev:?}")
        };
        assert_eq!(v.result, SpotterResult::Ok as i32);
        assert!(s.on_frame(spotter_end(7), 0).is_empty());
    }

    #[test]
    fn wake_word_audio_is_left_out_of_the_request() {
        let mut s = session();
        s.on_frame(voice_input("v1", 1), 0);
        s.on_frame(audio(1, b"Alisa"), 0);
        s.on_frame(spotter_end(1), 0);
        s.on_frame(audio(1, b"Query"), 0);
        let req = answer_of(s.on_frame(client_close(1), 0));
        assert_eq!(req.audio, b"Query");
    }

    #[test]
    fn recognized_sends_final_asr_and_closes_input_stream() {
        let mut s = session();
        s.on_frame(voice_input("v1", 1), 0);
        s.on_frame(client_close(1), 0);
        let out = s.recognized("v1", "Сколько времени");
        let (h, ev) = server_event(&out[0]);
        assert_eq!(h.ref_message_id, "v1");
        let ServerEv::AsrResult(asr) = ev else {
            panic!("{ev:?}")
        };
        assert_eq!(asr.end_of_utt, Some(true));
        assert_eq!(
            asr.recognition[0].normalized.as_deref(),
            Some("Сколько времени")
        );
        let words: Vec<_> = asr.recognition[0]
            .words
            .iter()
            .map(|w| w.value.as_deref().unwrap())
            .collect();
        assert_eq!(words, ["сколько", "времени"]);
        assert_eq!(closed_stream(&out[1]), 1);
    }

    #[test]
    fn reply_sends_card_then_speech_on_a_new_even_stream() {
        let mut s = session();
        s.on_frame(voice_input("v1", 1), 0);
        s.on_frame(client_close(1), 0);
        s.recognized("v1", "привет");
        let reply = Reply {
            text: "Здравствуйте".into(),
            audio: b"OggS-tts".to_vec(),
        };
        let out = s.reply("v1", reply);
        assert_eq!(out.len(), 5);
        assert!(matches!(
            server_event(&out[0]).1,
            ServerEv::ServerRequestReady(_)
        ));
        let ServerEv::AliceResponse(resp) = server_event(&out[1]).1 else {
            panic!()
        };
        let header = resp.header.as_ref().unwrap();
        assert_eq!(header.request_id.as_deref(), Some("req-v1"));
        assert_eq!(header.sequence_number, Some(7));
        let voice = resp.voice_response.as_ref().unwrap();
        let speech = voice.output_speech.as_ref().unwrap();
        assert_eq!(speech.text.as_deref(), Some("Здравствуйте"));
        assert!(voice.has_voice_response);
        let body = resp.response.as_ref().unwrap();
        assert_eq!(body.cards[0].text.as_deref(), Some("Здравствуйте"));
        assert_eq!(body.directives[0].name, "tts_play_placeholder");
        let (tts_header, tts) = server_event(&out[2]);
        assert!(matches!(tts, ServerEv::TtsSpeak(t) if t.format == "audio/opus"));
        assert_eq!(tts_header.stream_id, Some(2));
        assert_eq!(
            out[3],
            Outbound::Audio {
                stream: 2,
                data: b"OggS-tts".to_vec()
            }
        );
        assert_eq!(closed_stream(&out[4]), 2);
        assert!(
            s.reply(
                "v1",
                Reply {
                    text: String::new(),
                    audio: Vec::new()
                }
            )
            .is_empty()
        );
    }

    fn answered(s: &mut Session<SeqIds>, id: &str) {
        s.on_frame(voice_input(id, 1), 0);
        s.on_frame(client_close(1), 0);
        s.recognized(id, "вопрос");
    }

    fn cancel_frame(id: &str) -> ClientFrame {
        let cancel = ClientEv::CancelRequest(RequestRef {
            request_message_id: id.into(),
        });
        event("c-cancel", None, cancel)
    }

    #[test]
    fn streamed_reply_sends_pieces_on_one_stream_then_closes() {
        let mut s = session();
        answered(&mut s, "v1");
        let begin = s.begin_reply("v1", "Ответ.");
        assert_eq!(begin.len(), 3);
        assert!(matches!(
            server_event(&begin[0]).1,
            ServerEv::ServerRequestReady(_)
        ));
        assert!(matches!(
            server_event(&begin[1]).1,
            ServerEv::AliceResponse(_)
        ));
        let (tts_header, tts) = server_event(&begin[2]);
        assert!(matches!(tts, ServerEv::TtsSpeak(_)));
        assert_eq!(tts_header.stream_id, Some(2));
        for piece in [b"one".as_slice(), b"two"] {
            assert_eq!(
                s.reply_audio("v1", piece.to_vec()),
                [Outbound::Audio {
                    stream: 2,
                    data: piece.to_vec()
                }]
            );
        }
        let end = s.end_reply("v1");
        assert_eq!(end.len(), 1);
        assert_eq!(closed_stream(&end[0]), 2);
        assert!(s.reply_audio("v1", b"late".to_vec()).is_empty());
        assert!(s.end_reply("v1").is_empty());
        assert!(s.begin_reply("v1", "again").is_empty());
    }

    #[test]
    fn nothing_is_sent_after_cancel_while_speaking() {
        let mut s = session();
        answered(&mut s, "v1");
        s.begin_reply("v1", "Ответ.");
        s.reply_audio("v1", b"one".to_vec());
        let fx = s.on_frame(cancel_frame("v1"), 0);
        assert_eq!(
            fx,
            [Effect::Cancel {
                message_id: "v1".into()
            }]
        );
        assert!(s.reply_audio("v1", b"two".to_vec()).is_empty());
        assert!(s.end_reply("v1").is_empty());
    }

    #[test]
    fn new_voice_input_cancels_a_speaking_request() {
        let mut s = session();
        answered(&mut s, "v1");
        s.begin_reply("v1", "Ответ.");
        let fx = s.on_frame(voice_input("v2", 3), 0);
        assert_eq!(
            fx[0],
            Effect::Cancel {
                message_id: "v1".into()
            }
        );
        assert!(s.reply_audio("v1", b"x".to_vec()).is_empty());
    }

    #[test]
    fn requests_do_not_share_streams() {
        let mut s = session();
        answered(&mut s, "a");
        s.begin_reply("a", "x");
        s.end_reply("a");
        answered(&mut s, "b");
        let begin = s.begin_reply("b", "y");
        assert_eq!(server_event(&begin[2]).0.stream_id, Some(4));
        assert!(s.reply_audio("a", b"old".to_vec()).is_empty());
        assert_eq!(
            s.reply_audio("b", b"new".to_vec()),
            [Outbound::Audio {
                stream: 4,
                data: b"new".to_vec()
            }]
        );
    }

    #[test]
    fn server_streams_advance_by_two() {
        let mut s = session();
        for (i, id) in ["a", "b"].iter().enumerate() {
            s.on_frame(voice_input(id, 1), 0);
            s.on_frame(client_close(1), 0);
            s.recognized(id, "x");
            let out = s.reply(
                id,
                Reply {
                    text: "y".into(),
                    audio: vec![],
                },
            );
            let expected = 2 + 2 * i as i64;
            assert_eq!(server_event(&out[2]).0.stream_id, Some(expected));
        }
    }

    #[test]
    fn empty_recognition_finishes_without_reply() {
        let mut s = session();
        s.on_frame(voice_input("v1", 1), 0);
        s.on_frame(client_close(1), 0);
        let out = s.recognized("v1", "");
        assert!(matches!(server_event(&out[0]).1, ServerEv::AsrResult(_)));
        assert!(
            s.reply(
                "v1",
                Reply {
                    text: "x".into(),
                    audio: vec![]
                }
            )
            .is_empty()
        );
    }

    #[test]
    fn cancel_aborts_and_suppresses_late_replies() {
        let mut s = session();
        s.on_frame(voice_input("v1", 1), 0);
        s.on_frame(client_close(1), 0);
        let cancel = ClientEv::CancelRequest(RequestRef {
            request_message_id: "v1".into(),
        });
        let fx = s.on_frame(event("c9", None, cancel.clone()), 0);
        assert_eq!(
            fx,
            [Effect::Cancel {
                message_id: "v1".into()
            }]
        );
        assert!(s.recognized("v1", "x").is_empty());
        assert!(s.on_frame(event("c10", None, cancel), 0).is_empty());
    }

    #[test]
    fn new_voice_input_cancels_unfinished_requests() {
        let mut s = session();
        s.on_frame(voice_input("v1", 1), 0);
        s.on_frame(client_close(1), 0);
        let fx = s.on_frame(voice_input("v2", 3), 0);
        assert_eq!(
            fx[0],
            Effect::Cancel {
                message_id: "v1".into()
            }
        );
        assert!(matches!(
            server_event(sent(&fx)[0]).1,
            ServerEv::InputStartAck(_)
        ));
    }
}
