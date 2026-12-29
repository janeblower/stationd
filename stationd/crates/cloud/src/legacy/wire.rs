//! Framing of Uniproxy WebSocket binary messages.
//!
//! Protocol messages are `"AAPI"` followed by a protobuf body. Audio frames are
//! a big-endian `u32` stream id followed by Ogg/Opus bytes.

#[cfg(any(test, feature = "testing"))]
use prost::Message;

#[cfg(any(test, feature = "testing"))]
use crate::proto::{ClientMessage, ServerMessage};

pub const PREFIX: &[u8; 4] = b"AAPI";

/// What the fake cloud of the tests receives.
#[cfg(any(test, feature = "testing"))]
#[derive(Debug, PartialEq)]
pub enum ClientFrame {
    Proto(ClientMessage),
    Audio { stream: u32, data: Vec<u8> },
}

#[cfg(any(test, feature = "testing"))]
pub fn decode_client(frame: &[u8]) -> Result<ClientFrame, String> {
    match frame.strip_prefix(PREFIX.as_slice()) {
        Some(body) => ClientMessage::decode(body)
            .map(ClientFrame::Proto)
            .map_err(|e| e.to_string()),
        None => {
            let (head, data) = frame.split_first_chunk::<4>().ok_or("a short frame")?;
            Ok(ClientFrame::Audio {
                stream: u32::from_be_bytes(*head),
                data: data.to_vec(),
            })
        }
    }
}

#[cfg(any(test, feature = "testing"))]
pub fn encode_server(msg: &ServerMessage) -> Vec<u8> {
    [PREFIX.as_slice(), &msg.encode_to_vec()].concat()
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
    use crate::legacy::fixtures;
    use crate::proto::server_event::Event as S;
    use crate::proto::server_message;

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
        assert!(decode_client(&[0, 1]).is_err());
    }
}
