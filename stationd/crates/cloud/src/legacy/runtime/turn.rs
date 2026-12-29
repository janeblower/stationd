//! What all turns share, and those that start without the microphone: a server
//! action and a text.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{broadcast, mpsc};
use tokio::time::Instant;

use super::execute::{Outcome, execute_directives};
use super::sound::{play_stream, tts_level_override};
use super::state::SharedState;
use super::talk::Talk;
use super::{AbortOnDrop, AnsweringGuard};
use crate::legacy::alice::{answer_of, best_text};
use crate::legacy::uniproxy::UniProxyEvent;
use crate::proto::{AliceResponse, Directive};
use stationd_helpers::journal::log;
use stationd_hw::legacy::ring::Hold;

pub(super) const TURN_TIMEOUT: Duration = Duration::from_secs(20);

/// The cloud's answer to one request, as far as it has come.
#[derive(Default)]
pub(super) struct Reply {
    pub(super) directives: Vec<Directive>,
    pub(super) should_listen: bool,
    /// What Alice says, as text.
    pub(super) text: String,
    /// Whether any speech came.
    spoken: bool,
    tts: Option<AbortOnDrop>,
}

impl Reply {
    /// Takes in a response and returns whether speech is to follow it.
    pub(super) fn take(&mut self, response: AliceResponse) -> bool {
        self.text = answer_of(&response).text;
        if let Some(response) = response.response {
            self.directives = response.directives;
        }
        response.voice_response.is_some_and(|voice| {
            self.should_listen = voice.should_listen;
            voice.has_voice_response
        })
    }

    /// Carries the directives out around the speech and waits for its end.
    pub(super) async fn carry_out(self, shared: &Arc<SharedState>) -> Vec<Outcome> {
        execute_directives(shared, &self.directives, self.tts).await
    }

    /// [`Self::carry_out`], journalled.
    pub(super) async fn finish(self, shared: &Arc<SharedState>, talk: &mut Talk) {
        if !self.spoken && self.text.is_empty() && self.directives.is_empty() {
            talk.failed("llm", "no answer");
            self.carry_out(shared).await;
            return;
        }
        talk.answered(&self.text);
        let outcomes = self.carry_out(shared).await;
        talk.acted(&outcomes);
        talk.done();
    }
}

/// The request a turn waits on, and what sets one kind of turn apart.
pub(super) struct Request<'a> {
    pub(super) message_id: &'a str,
    pub(super) deadline: Instant,
    /// Shows the speech on the ring and to Glagol clients.
    pub(super) ring: Option<&'a mut Hold>,
    /// The request ID whose deferred answer is taken for the text.
    pub(super) deferred: Option<&'a str>,
    /// The phrase may be recognized in full only after its end.
    pub(super) talk: Option<&'a mut Talk>,
}

impl Request<'_> {
    /// Receives the answer and plays its speech until the stream closes, the
    /// link is lost or the deadline comes.
    pub(super) async fn receive(
        mut self,
        shared: &Arc<SharedState>,
        events: &mut broadcast::Receiver<UniProxyEvent>,
        reply: &mut Reply,
    ) {
        let mut speech: Option<(u32, mpsc::UnboundedSender<Vec<u8>>)> = None;
        while Instant::now() < self.deadline {
            let Ok(Ok(event)) = tokio::time::timeout_at(self.deadline, events.recv()).await else {
                break;
            };
            match event {
                UniProxyEvent::AliceResponse {
                    ref_message_id,
                    response,
                } if ref_message_id == self.message_id => {
                    if let Some(talk) = self.talk.as_mut() {
                        talk.answers();
                    }
                    if !reply.take(*response) && speech.is_none() {
                        break;
                    }
                }
                UniProxyEvent::AsrResult {
                    ref_message_id,
                    result,
                } if ref_message_id == self.message_id => {
                    if let Some(talk) = self.talk.as_mut() {
                        talk.hears(best_text(&result));
                    }
                }
                UniProxyEvent::DeferredResponse { response } => {
                    if self.deferred == Some(response.request_id.as_str())
                        && let Some(answer) = response.answer
                    {
                        reply.text = answer.text.trim().to_owned();
                    }
                }
                UniProxyEvent::TtsStart {
                    ref_message_id,
                    stream_id,
                    speak,
                } if ref_message_id == self.message_id => {
                    if let Some(ring) = self.ring.as_mut() {
                        **ring = shared.deps.ring.show(shared.show_speaking());
                        shared.set_alice_state("SPEAKING");
                    }
                    let (audio, played) = mpsc::unbounded_channel();
                    speech = Some((stream_id as u32, audio));
                    reply.tts = Some(AbortOnDrop(tokio::spawn(play_stream(
                        shared.deps.ducker.clone(),
                        played,
                        tts_level_override(
                            &speak,
                            shared
                                .whisper_mode
                                .load(std::sync::atomic::Ordering::Relaxed),
                        ),
                    ))));
                }
                UniProxyEvent::TtsAudio { stream_id, data } => {
                    if let Some((id, audio)) = speech.as_ref()
                        && *id == stream_id
                    {
                        reply.spoken = true;
                        let _ = audio.send(data);
                    }
                }
                UniProxyEvent::StreamClosed { stream_id }
                    if speech
                        .as_ref()
                        .is_some_and(|(id, _)| *id == stream_id as u32) =>
                {
                    break;
                }
                UniProxyEvent::Disconnected { .. } => break,
                _ => {}
            }
        }
    }
}

pub(super) fn run_server_action(
    shared: Arc<SharedState>,
    name: String,
    payload: Option<prost_types::Struct>,
) -> Pin<Box<dyn Future<Output = ()> + Send>> {
    Box::pin(async move {
        let Some(handle) = shared.session.read().await.clone() else {
            log(format_args!(
                "yandex action {name}: no active UniProxy session"
            ));
            return;
        };
        let Some(creds) = shared.auth.credentials() else {
            return;
        };
        let mut events = handle.subscribe();
        let msg_id = match handle.send_server_action(
            &creds.auth_token,
            &name,
            payload,
            shared.device_state().await,
        ) {
            Ok(id) => id,
            Err(err) => {
                log(format_args!("yandex action {name}: send failed: {err:#}"));
                return;
            }
        };
        let mut reply = Reply::default();
        let request = Request {
            message_id: &msg_id,
            deadline: Instant::now() + TURN_TIMEOUT,
            ring: None,
            deferred: None,
            talk: None,
        };
        request.receive(&shared, &mut events, &mut reply).await;
        reply.carry_out(&shared).await;
    })
}

/// Whether the cloud answered aloud.
pub(super) async fn run_text_turn(shared: &Arc<SharedState>, text: &str) -> bool {
    // The pipeline's answers, reminders and rings wait for one another.
    let _speaking = match shared.deps.pipeline {
        true => Some(shared.deps.sounding.speaking.lock().await),
        false => None,
    };
    let _answering = AnsweringGuard::new(shared.deps.sounding.clone());
    let Some(handle) = shared.session.read().await.clone() else {
        let mut talk = Talk::new(&uuid::Uuid::new_v4().to_string());
        talk.typed(text);
        talk.failed("llm", "no session with the cloud");
        return false;
    };
    let Some(creds) = shared.auth.credentials() else {
        return false;
    };
    let mut events = handle.subscribe();
    let (msg_id, req_id) =
        match handle.send_text_input(&creds.auth_token, text, shared.device_state().await) {
            Ok(ids) => ids,
            Err(err) => {
                log(format_args!("yandex text: send failed: {err:#}"));
                return false;
            }
        };
    let mut talk = Talk::new(&req_id);
    talk.typed(text);
    let _duck = shared.deps.ducker.hold();
    let mut ring_hold = shared.deps.ring.show(shared.show_thinking());
    shared.set_alice_state("THINKING");

    let mut reply = Reply::default();
    let request = Request {
        message_id: &msg_id,
        deadline: Instant::now() + TURN_TIMEOUT,
        ring: Some(&mut ring_hold),
        deferred: Some(&req_id),
        talk: Some(&mut talk),
    };
    request.receive(shared, &mut events, &mut reply).await;
    let spoken = reply.spoken;
    reply.finish(shared, &mut talk).await;
    drop(ring_hold);
    shared.set_alice_state("IDLE");
    spoken
}
