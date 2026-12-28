//! What all turns share, and those that start without the microphone: a server
//! action and a text.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{broadcast, mpsc};
use tokio::time::Instant;

use super::execute::execute_directives;
use super::sound::{play_stream, tts_level_override};
use super::state::SharedState;
use super::{AbortOnDrop, AnsweringGuard};
use crate::journal::log;
use crate::proto::{AliceResponse, Directive};
use crate::ring::Hold;
use crate::yandex::uniproxy::UniProxyEvent;

pub(super) const TURN_TIMEOUT: Duration = Duration::from_secs(20);

/// The cloud's answer to one request, as far as it has come.
#[derive(Default)]
pub(super) struct Reply {
    pub(super) directives: Vec<Directive>,
    pub(super) should_listen: bool,
    /// Whether any speech came.
    spoken: bool,
    tts: Option<AbortOnDrop>,
}

impl Reply {
    /// Takes in a response and returns whether speech is to follow it.
    pub(super) fn take(&mut self, response: AliceResponse) -> bool {
        if let Some(response) = response.response {
            self.directives = response.directives;
        }
        response.voice_response.is_some_and(|voice| {
            self.should_listen = voice.should_listen;
            voice.has_voice_response
        })
    }

    /// Carries the directives out around the speech and waits for its end.
    pub(super) async fn carry_out(self, shared: &Arc<SharedState>) {
        execute_directives(shared, &self.directives, self.tts).await;
    }
}

/// The request a turn waits on, and what sets one kind of turn apart.
pub(super) struct Request<'a> {
    pub(super) message_id: &'a str,
    pub(super) deadline: Instant,
    /// Shows the speech on the ring and to Glagol clients.
    pub(super) ring: Option<&'a mut Hold>,
    /// Logs what is said.
    pub(super) log_speech: bool,
    /// The request ID whose deferred answer is logged, and under what name.
    pub(super) deferred: Option<(&'a str, &'a str)>,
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
                    if self.log_speech
                        && let Some(voice) = response.voice_response.as_ref()
                        && let Some(said) = voice.output_speech.as_ref()
                        && let Some(text) = said.text.as_deref()
                    {
                        log(format_args!("yandex alice: {text}"));
                    }
                    if !reply.take(*response) && speech.is_none() {
                        break;
                    }
                }
                UniProxyEvent::DeferredResponse { response } => {
                    if let Some((request_id, name)) = self.deferred
                        && response.request_id == request_id
                        && let Some(answer) = response.answer
                    {
                        log(format_args!("{name}: {}", answer.text));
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
            log_speech: false,
            deferred: None,
        };
        request.receive(&shared, &mut events, &mut reply).await;
        reply.carry_out(&shared).await;
    })
}

/// Whether the cloud answered aloud.
pub(super) async fn run_text_turn(shared: &Arc<SharedState>, text: &str) -> bool {
    let _answering = AnsweringGuard::new(shared.deps.sounding.clone());
    let Some(handle) = shared.session.read().await.clone() else {
        log(format_args!("yandex text: no active UniProxy session"));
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
    let _duck = shared.deps.ducker.hold();
    let mut ring_hold = shared.deps.ring.show(shared.show_thinking());
    shared.set_alice_state("THINKING");

    let mut reply = Reply::default();
    let request = Request {
        message_id: &msg_id,
        deadline: Instant::now() + TURN_TIMEOUT,
        ring: Some(&mut ring_hold),
        log_speech: false,
        deferred: Some((&req_id, "yandex alice")),
    };
    request.receive(shared, &mut events, &mut reply).await;
    let spoken = reply.spoken;
    reply.carry_out(shared).await;
    drop(ring_hold);
    shared.set_alice_state("IDLE");
    spoken
}
