//! `TServerMessage`.

use super::directive::Directive;
use super::{EventHeader, StreamControl};

#[derive(Clone, PartialEq, prost::Message)]
pub struct ServerMessage {
    #[prost(oneof = "server_message::Message", tags = "1, 2")]
    pub message: Option<server_message::Message>,
}

pub mod server_message {
    #[derive(Clone, PartialEq, prost::Oneof)]
    pub enum Message {
        #[prost(message, tag = "1")]
        Event(super::ServerEvent),
        #[prost(message, tag = "2")]
        StreamControl(super::StreamControl),
    }
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct ServerEvent {
    #[prost(message, optional, tag = "1")]
    pub header: Option<EventHeader>,
    #[prost(oneof = "Event", tags = "2, 3, 5, 9, 13, 14, 16, 17, 24")]
    pub event: Option<Event>,
}

#[derive(Clone, PartialEq, prost::Oneof)]
pub enum Event {
    #[prost(message, boxed, tag = "2")]
    AliceResponse(Box<AliceResponse>),
    #[prost(message, tag = "3")]
    Deferred(Deferred),
    #[prost(message, tag = "5")]
    Push(Push),
    #[prost(message, tag = "9")]
    Exception(Exception),
    #[prost(message, tag = "13")]
    AsrResult(AsrResult),
    #[prost(message, tag = "14")]
    TtsSpeak(Unit),
    #[prost(message, tag = "16")]
    SpotterValidation(SpotterValidation),
    #[prost(message, tag = "17")]
    InvalidAuth(Unit),
    #[prost(message, tag = "24")]
    SynchronizeStateResponse(Unit),
}

/// A message that matters by its coming only.
#[derive(Clone, Copy, PartialEq, Eq, prost::Message)]
pub struct Unit {}

/// `TDeferedAliceResponseProto`: an answer after a response that held only a
/// placeholder of speech.
#[derive(Clone, PartialEq, prost::Message)]
pub struct Deferred {
    #[prost(message, optional, tag = "1")]
    pub answer: Option<DeferredAnswer>,
    /// The number of a part, 0 when the answer comes whole.
    #[prost(uint32, tag = "3")]
    pub part: u32,
    #[prost(bool, tag = "4")]
    pub last: bool,
    #[prost(string, tag = "6")]
    pub request_id: String,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct DeferredAnswer {
    #[prost(string, tag = "1")]
    pub text: String,
}

/// Directives the server sends on its own, outside any request.
#[derive(Clone, PartialEq, prost::Message)]
pub struct Push {
    #[prost(message, repeated, tag = "3")]
    pub directives: Vec<Directive>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct Exception {
    #[prost(message, optional, tag = "1")]
    pub error: Option<ExceptionError>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct ExceptionError {
    #[prost(string, tag = "1")]
    pub message: String,
}

/// Whether the cloud heard the wake word too.
#[derive(Clone, Copy, PartialEq, Eq, prost::Message)]
pub struct SpotterValidation {
    /// 0 is a rejection.
    #[prost(int32, tag = "1")]
    pub result: i32,
    /// Multi-device arbitration picked another speaker.
    #[prost(bool, tag = "3")]
    pub canceled_cause_of_multiactivation: bool,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct AsrResult {
    #[prost(bool, tag = "3")]
    pub end_of_utt: bool,
    #[prost(message, repeated, tag = "4")]
    pub recognition: Vec<AsrRecognition>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct AsrRecognition {
    #[prost(message, repeated, tag = "2")]
    pub words: Vec<AsrWord>,
    #[prost(string, tag = "3")]
    pub normalized: String,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct AsrWord {
    #[prost(string, tag = "1")]
    pub value: String,
}

impl AsrResult {
    pub fn text(&self) -> String {
        let Some(best) = self.recognition.first() else {
            return String::new();
        };
        if !best.normalized.is_empty() {
            return best.normalized.clone();
        }
        let words: Vec<&str> = best.words.iter().map(|w| w.value.as_str()).collect();
        words.join(" ")
    }
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct AliceResponse {
    #[prost(message, optional, tag = "2")]
    pub voice_response: Option<VoiceResponse>,
    #[prost(message, optional, tag = "3")]
    pub response: Option<Response>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct VoiceResponse {
    #[prost(message, optional, tag = "1")]
    pub output_speech: Option<OutputSpeech>,
    #[prost(bool, tag = "2")]
    pub should_listen: bool,
    #[prost(bool, tag = "9")]
    pub has_voice_response: bool,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct OutputSpeech {
    #[prost(string, tag = "2")]
    pub text: String,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct Response {
    #[prost(message, repeated, tag = "1")]
    pub cards: Vec<Card>,
    #[prost(message, repeated, tag = "2")]
    pub directives: Vec<Directive>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub struct Card {
    #[prost(string, tag = "2")]
    pub text: String,
}

impl AliceResponse {
    /// The words of the answer; those of the speech may hold its markup.
    pub fn text(&self) -> String {
        let cards = self.response.iter().flat_map(|r| &r.cards);
        let cards: Vec<&str> = cards
            .map(|c| c.text.trim())
            .filter(|t| !t.is_empty())
            .collect();
        if !cards.is_empty() {
            return cards.join(" ");
        }
        let speech = self
            .voice_response
            .as_ref()
            .and_then(|v| v.output_speech.as_ref());
        speech.map_or_else(String::new, |s| s.text.trim().to_owned())
    }
}
