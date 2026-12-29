//! Yandex Alice as a provider: recognition, text answers and synthesis
//! through the native runtime's session.

use std::ops::Deref;
use std::time::Duration;

use prost::Message as _;
use serde_json::{Map, Value};
use tokio::time::Instant;

use super::runtime::Native;
use crate::legacy::wire::{self, PREFIX};
use crate::proto::client_event::Event as C;
use crate::proto::server_event::Event as S;
use crate::proto::{
    AsrRecognize, ClientEvent, ClientMessage, Directive, EventHeader, StreamControl, TtsGenerate,
    client_message, stream_control, struct_json,
};
use stationd_core::legacy::ProviderError;
use stationd_providers::legacy::config::AliceProvider;

/// Alice as a provider: her settings and the session they are used with.
#[derive(Debug, Clone, Default)]
pub struct Alice {
    pub settings: AliceProvider,
    pub native: Native,
}

impl Deref for Alice {
    type Target = AliceProvider;

    fn deref(&self) -> &AliceProvider {
        &self.settings
    }
}

/// Audio goes up in pieces about the size the stock client sends.
const AUDIO_CHUNK: usize = 4_000;
/// The tool through which models ask Alice.
pub const TOOL: &str = "ask_alice";
const TOOL_TIMEOUT: Duration = Duration::from_secs(8);
pub(crate) fn transport(why: impl Into<String>) -> ProviderError {
    ProviderError::Transport(format!("alice: {}", why.into()))
}

fn client_frame(message: client_message::Message) -> Vec<u8> {
    let msg = ClientMessage {
        message: Some(message),
    };
    let mut out = PREFIX.to_vec();
    msg.encode(&mut out)
        .expect("Vec<u8> grows on demand, encoding cannot run out of space");
    out
}

fn event_frame(message_id: &str, stream_id: Option<i64>, event: C) -> Vec<u8> {
    client_frame(client_message::Message::Event(ClientEvent {
        header: Some(EventHeader {
            message_id: message_id.to_owned(),
            stream_id,
            ..Default::default()
        }),
        event: Some(event),
    }))
}

pub(crate) fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

pub(crate) enum Incoming {
    Event(EventHeader, S),
    Audio(u32, Vec<u8>),
    Closed(i64),
    /// Anything else: pushes, pings and events this stationd does not read.
    Other,
}

/// Whether there is a session with the cloud now.
pub async fn probe(p: &Alice) -> Result<String, ProviderError> {
    p.native.link().await?;
    Ok("alice: hearing, text, voice".into())
}

/// The provider, or why it cannot be used.
pub fn enabled(p: &Alice) -> Result<&Alice, ProviderError> {
    if p.enabled {
        Ok(p)
    } else {
        Err(transport("the provider is off"))
    }
}

/// Recognizes one Ogg/Opus utterance, without Alice answering it.
pub async fn recognize(
    p: &Alice,
    lang: Option<&str>,
    ogg: &[u8],
    by: Instant,
) -> Result<String, ProviderError> {
    let mut link = p.native.link().await?;
    let stream = link.new_stream();
    let message_id = new_id();
    let asr = AsrRecognize {
        lang: lang.unwrap_or(&p.lang).to_owned(),
        topic: p.topic.clone(),
        format: "audio/opus".into(),
    };
    let asr = C::AsrRecognize(Box::new(asr));
    link.send(event_frame(&message_id, Some(stream.into()), asr))?;
    for chunk in ogg.chunks(AUDIO_CHUNK) {
        link.send(wire::audio_frame(stream, chunk))?;
    }
    let end = StreamControl {
        stream_id: stream.into(),
        message_id: new_id(),
        // A plain close, not SpotterEnd: only then does Uniproxy mark the end of the utterance.
        action: Some(stream_control::Action::Close(crate::proto::Close {
            reason: 0,
        })),
    };
    link.send(client_frame(client_message::Message::StreamControl(end)))?;
    loop {
        if let Incoming::Event(h, S::AsrResult(r)) = link.next(by).await?
            && h.ref_message_id == message_id
            && r.end_of_utt == Some(true)
        {
            return Ok(best_text(&r));
        }
    }
}

pub(crate) fn best_text(r: &crate::proto::AsrResult) -> String {
    let Some(best) = r.recognition.first() else {
        return String::new();
    };
    match best.normalized.as_deref().filter(|n| !n.is_empty()) {
        Some(text) => text.to_owned(),
        None => best
            .words
            .iter()
            .filter_map(|w| w.value.as_deref())
            .collect::<Vec<_>>()
            .join(" "),
    }
}

/// Synthesizes `text` in Alice's voices; Ogg/Opus as Uniproxy sends it.
pub async fn synthesize(
    p: &Alice,
    text: &str,
    voice: &str,
    speed: f64,
    by: Instant,
) -> Result<Vec<u8>, ProviderError> {
    let mut link = p.native.link().await?;
    let message_id = new_id();
    let tts = TtsGenerate {
        lang: p.lang.clone(),
        emotion: p.emotion.clone(),
        format: "audio/opus".into(),
        quality: "UltraHigh".into(),
        speed,
        text: text.to_owned(),
        voice: voice.to_owned(),
        volume: 1.0,
    };
    let tts = C::TtsGenerate(Box::new(tts));
    link.send(event_frame(&message_id, None, tts))?;
    let mut stream = None;
    let mut ogg = Vec::new();
    loop {
        match link.next(by).await? {
            Incoming::Event(h, S::TtsSpeak(_)) if h.ref_message_id == message_id => {
                stream = h.stream_id;
            }
            Incoming::Audio(id, data) if stream == Some(id.into()) => ogg.extend(data),
            Incoming::Closed(id) if stream == Some(id) => break,
            _ => {}
        }
    }
    if ogg.is_empty() {
        return Err(ProviderError::BadResponse("alice: no audio".into()));
    }
    Ok(ogg)
}

/// Alice's answer to a phrase: what she says and the directives she sends.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Answer {
    pub text: String,
    pub directives: Vec<Directive>,
}

/// Asks Alice `phrase` as if typed on the speaker; her directives come
/// back, none is executed here.
pub async fn ask(p: &Alice, phrase: &str, by: Instant) -> Result<Answer, ProviderError> {
    let mut link = p.native.link().await?;
    let (message_id, request_id) = link.ask(phrase).await?;
    let mut answer = None;
    let mut deferred_by = by;
    loop {
        let got = match link.next(deferred_by).await {
            Err(ProviderError::Timeout) if answer.is_some() => break,
            got => got?,
        };
        match got {
            Incoming::Event(h, S::AliceResponse(r)) if h.ref_message_id == message_id => {
                let found = answer_of(&r);
                let speaks = r.voice_response.is_some_and(|v| v.has_voice_response);
                // An action done in silence: no text is on its way.
                let silent = !found.directives.is_empty() && !speaks;
                if !found.text.is_empty() || silent {
                    answer = Some(found);
                    break;
                }
                answer = Some(found);
                deferred_by = by.min(Instant::now() + Duration::from_millis(p.deferred_ms));
            }
            Incoming::Event(_, S::DeferredAliceResponse(d))
                if answer.is_some() && d.request_id == request_id =>
            {
                if let (Some(a), Some(text)) = (answer.as_mut(), d.answer.map(|a| a.text)) {
                    a.text = text.trim().to_owned();
                }
                break;
            }
            _ => {}
        }
    }
    answer.ok_or_else(|| transport("no answer"))
}

pub(crate) fn answer_of(r: &crate::proto::AliceResponse) -> Answer {
    let response = r.response.clone().unwrap_or_default();
    let cards: Vec<String> = response
        .cards
        .iter()
        .filter_map(|c| c.text.clone())
        .collect();
    let text = if cards.is_empty() {
        r.voice_response
            .as_ref()
            .and_then(|v| v.output_speech.as_ref())
            .and_then(|o| o.text.clone())
            .unwrap_or_default()
    } else {
        cards.join(" ")
    };
    Answer {
        text: text.trim().to_owned(),
        directives: response.directives,
    }
}

/// How `ask_alice` is offered to a model.
pub fn definition() -> Value {
    serde_json::json!({"type": "function", "function": {
        "name": TOOL,
        "description": "Ask Yandex Alice and get her answer as text: facts, fresh news, \
                        weather, search on the web. Use it when the user asks to ask Alice.",
        "parameters": {"type": "object", "properties": {
            "question": {"type": "string", "description": "The question for Alice, in the user's language"}
        }, "required": ["question"]}
    }})
}

/// `ask_alice`: her text for a model to use; her directives never run.
pub async fn tool(p: Option<&Alice>, args: &Value) -> anyhow::Result<Value> {
    let p = p.ok_or_else(|| anyhow::anyhow!("Alice is off"))?;
    let question = args["question"].as_str().unwrap_or_default().trim();
    if question.is_empty() {
        anyhow::bail!("say what to ask");
    }
    let answer = ask(p, question, Instant::now() + TOOL_TIMEOUT).await?;
    if answer.text.is_empty() {
        anyhow::bail!("Alice gave no answer");
    }
    Ok(serde_json::json!({ "answer": answer.text }))
}

/// What to do with Alice's answer.
#[derive(Debug, PartialEq)]
pub enum Verdict {
    /// Say her text, after these steps.
    Say { steps: Vec<Step> },
    /// Give the phrase to the next model, for this reason.
    HandOver(String),
}

/// What an action of hers takes.
#[derive(Debug, PartialEq)]
pub enum Step {
    /// One of our tools, with its arguments.
    Tool(String, Value),
    /// The native runtime carries the directive out itself.
    Native(Directive),
}

/// Judges an answer by its directives and text before anything is done:
/// speech only is said, mapped actions run as our tools, the native runtime
/// does what it can, anything else is handed over.
pub fn judge(p: &Alice, answer: &Answer) -> Verdict {
    let mut steps = Vec::new();
    for d in &answer.directives {
        if p.speech_directives.contains(&d.name) {
            continue;
        }
        steps.push(match p.directives.get(&d.name) {
            Some(t) => {
                let payload = d.payload.as_ref().map_or(Value::Null, struct_json);
                Step::Tool(t.tool.clone(), fill(&t.args, &payload))
            }
            None if p.native.can(d) => Step::Native(d.clone()),
            None => return Verdict::HandOver(format!("unmapped directive {}", d.name)),
        });
    }
    let acts = steps.iter().any(|s| matches!(s, Step::Native(_)));
    if answer.text.is_empty() && !acts {
        return Verdict::HandOver("no text".into());
    }
    let lower = answer.text.to_lowercase();
    if let Some(d) = p.declines.iter().find(|d| {
        regex::RegexBuilder::new(d)
            .case_insensitive(true)
            .build()
            .is_ok_and(|r| r.is_match(&lower))
    }) {
        return Verdict::HandOver(format!("declined ({d})"));
    }
    Verdict::Say { steps }
}

/// `args` with each whole `{/pointer}` string replaced by that value of
/// `payload`.
fn fill(args: &Map<String, Value>, payload: &Value) -> Value {
    let filled = args
        .iter()
        .map(|(k, v)| {
            let value = match v
                .as_str()
                .and_then(|s| s.strip_prefix('{')?.strip_suffix('}'))
                .filter(|p| p.starts_with('/'))
            {
                Some(pointer) => payload.pointer(pointer).cloned().unwrap_or(Value::Null),
                None => v.clone(),
            };
            (k.clone(), value)
        })
        .collect();
    Value::Object(filled)
}

#[cfg(test)]
mod tests;
