//! Framing of Uniproxy WebSocket binary messages.
//!
//! Protocol messages are `"AAPI"` followed by a protobuf body. Audio frames are
//! a big-endian `u32` stream id followed by Ogg/Opus bytes.

use prost::Message;

use crate::proto::{ClientMessage, ServerMessage};

pub const PREFIX: &[u8; 4] = b"AAPI";

#[derive(Debug, thiserror::Error)]
pub enum WireError {
    #[error("frame is shorter than its header")]
    Truncated,
    #[error("protobuf decode failed: {0}")]
    Decode(#[from] prost::DecodeError),
}

/// A binary WebSocket message from aliced.
#[derive(Debug, PartialEq)]
pub enum ClientFrame {
    Proto(ClientMessage),
    Audio { stream: u32, data: Vec<u8> },
}

pub fn decode_client(frame: &[u8]) -> Result<ClientFrame, WireError> {
    match frame.strip_prefix(PREFIX.as_slice()) {
        Some(body) => Ok(ClientFrame::Proto(ClientMessage::decode(body)?)),
        None => {
            let (head, data) = frame.split_first_chunk::<4>().ok_or(WireError::Truncated)?;
            Ok(ClientFrame::Audio {
                stream: u32::from_be_bytes(*head),
                data: data.to_vec(),
            })
        }
    }
}

pub fn encode_server(msg: &ServerMessage) -> Vec<u8> {
    let mut out = Vec::with_capacity(PREFIX.len() + msg.encoded_len());
    out.extend_from_slice(PREFIX);
    msg.encode(&mut out)
        .expect("Vec<u8> grows on demand, encoding cannot run out of space");
    out
}

pub fn audio_frame(stream: u32, data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + data.len());
    out.extend_from_slice(&stream.to_be_bytes());
    out.extend_from_slice(data);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures;
    use crate::proto::{
        CloseReason, client_event::Event as C, client_message, server_event::Event as S,
        server_message, stream_control,
    };

    fn client(hex_body: &str) -> ClientMessage {
        let mut frame = PREFIX.to_vec();
        frame.extend(hex::decode(hex_body).unwrap());
        match decode_client(&frame).unwrap() {
            ClientFrame::Proto(msg) => msg,
            other => panic!("expected proto, got {other:?}"),
        }
    }

    fn client_event(hex_body: &str) -> (String, Option<i64>, C) {
        match client(hex_body).message {
            Some(client_message::Message::Event(ev)) => {
                let header = ev.header.unwrap();
                (header.message_id, header.stream_id, ev.event.unwrap())
            }
            other => panic!("expected event, got {other:?}"),
        }
    }

    fn server(hex_body: &str) -> ServerMessage {
        ServerMessage::decode(hex::decode(hex_body).unwrap().as_slice()).unwrap()
    }

    fn server_event(hex_body: &str) -> S {
        match server(hex_body).message {
            Some(server_message::Message::Event(ev)) => ev.event.unwrap(),
            other => panic!("expected event, got {other:?}"),
        }
    }

    #[test]
    fn decodes_voice_input_header_and_stream() {
        let (id, stream, event) = client_event(fixtures::VOICE_INPUT);
        assert_eq!(id, "m-voice");
        assert_eq!(stream, Some(1));
        let C::VoiceInput(req) = event else {
            panic!("{event:?}")
        };
        let header = req.header.unwrap();
        assert_eq!(header.request_id.as_deref(), Some("req-1"));
        assert_eq!(header.sequence_number, Some(11));
    }

    #[test]
    fn decodes_control_events() {
        assert!(matches!(
            client_event(fixtures::SYNC_REQUEST).2,
            C::SynchronizeStateRequest(_)
        ));
        assert!(matches!(client_event(fixtures::ACK).2, C::Ack(_)));
        let C::ContinueRequest(r) = client_event(fixtures::CONTINUE).2 else {
            panic!()
        };
        assert_eq!(r.request_message_id, "m-voice");
        let C::CancelRequest(r) = client_event(fixtures::CANCEL_LOCAL).2 else {
            panic!()
        };
        assert_eq!(r.request_message_id, "m-voice");
        let C::RequestStat(s) = client_event(fixtures::REQUEST_STAT).2 else {
            panic!()
        };
        assert_eq!(
            (s.request_message_id.as_str(), s.error.as_deref()),
            ("m-voice", Some("e"))
        );
    }

    #[test]
    fn decodes_client_stream_control() {
        let Some(client_message::Message::StreamControl(close)) =
            client(fixtures::CLIENT_CLOSE).message
        else {
            panic!()
        };
        assert_eq!(close.stream_id, 1);
        let Some(stream_control::Action::Close(c)) = close.action else {
            panic!()
        };
        assert_eq!(c.reason, CloseReason::Cancel as i32);
        let Some(client_message::Message::StreamControl(spot)) =
            client(fixtures::SPOTTER_END).message
        else {
            panic!()
        };
        assert!(matches!(
            spot.action,
            Some(stream_control::Action::SpotterEnd(_))
        ));
    }

    #[test]
    fn decodes_server_events_from_full_schema() {
        let S::AliceResponse(resp) = server_event(fixtures::ALICE_RESPONSE) else {
            panic!()
        };
        let voice = resp.voice_response.unwrap();
        assert_eq!(voice.output_speech.unwrap().text.as_deref(), Some("привет"));
        assert!(voice.has_voice_response && !voice.should_listen);
        let body = resp.response.unwrap();
        assert_eq!(body.cards[0].card_type, "simple_text");
        assert_eq!(body.cards[0].card_id.as_deref(), Some("card-1"));
        let directive = &body.directives[0];
        assert_eq!(directive.name, "tts_play_placeholder");
        assert!(directive.is_led_silent);
        assert!(
            directive
                .payload
                .as_ref()
                .unwrap()
                .fields
                .contains_key("channel")
        );
        assert_eq!(resp.header.unwrap().sequence_number, Some(11));

        let S::AsrResult(asr) = server_event(fixtures::ASR_RESULT) else {
            panic!()
        };
        assert_eq!(asr.end_of_utt, Some(true));
        assert_eq!(asr.recognition[0].normalized.as_deref(), Some("Привет"));
        assert_eq!(asr.recognition[0].words[0].value.as_deref(), Some("привет"));

        let S::TtsSpeak(tts) = server_event(fixtures::TTS_SPEAK) else {
            panic!()
        };
        assert_eq!(tts.format, "audio/opus");
        let S::SynchronizeStateResponse(sync) = server_event(fixtures::SYNC_RESPONSE) else {
            panic!()
        };
        assert_eq!(sync.session_id, "sess-1");
    }

    #[test]
    fn server_messages_roundtrip_byte_exact() {
        for hex_body in [
            fixtures::ASR_RESULT,
            fixtures::TTS_SPEAK,
            fixtures::SYNC_RESPONSE,
            fixtures::SERVER_CLOSE,
        ] {
            let encoded = encode_server(&server(hex_body));
            assert_eq!(&encoded[..4], PREFIX);
            assert_eq!(hex::encode(&encoded[4..]), hex_body);
        }
    }

    #[test]
    fn audio_frames_roundtrip() {
        let frame = audio_frame(16, b"OggS");
        assert_eq!(frame, [0, 0, 0, 16, b'O', b'g', b'g', b'S']);
        assert_eq!(
            decode_client(&frame).unwrap(),
            ClientFrame::Audio {
                stream: 16,
                data: b"OggS".to_vec()
            }
        );
        assert!(matches!(decode_client(&[0, 1]), Err(WireError::Truncated)));
    }
}
