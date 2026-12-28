//! Turns that start without the microphone: a server action and a text.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::mpsc;

use super::execute::execute_directives;
use super::sound::{play_stream, tts_level_override};
use super::state::SharedState;
use super::{AbortOnDrop, AnsweringGuard};
use crate::journal::log;
use crate::ring::Show;
use crate::yandex::uniproxy::UniProxyEvent;

pub(super) const TURN_TIMEOUT: Duration = Duration::from_secs(20);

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
        let mut directives = Vec::new();
        let mut tts_stream_id: Option<u32> = None;
        let mut tts_tx: Option<mpsc::UnboundedSender<Vec<u8>>> = None;
        let mut tts_task: Option<AbortOnDrop> = None;
        let deadline = tokio::time::Instant::now() + TURN_TIMEOUT;

        while tokio::time::Instant::now() < deadline {
            let ev = match tokio::time::timeout_at(deadline, events.recv()).await {
                Ok(Ok(ev)) => ev,
                _ => break,
            };
            match ev {
                UniProxyEvent::AliceResponse {
                    ref_message_id,
                    response,
                } if ref_message_id == msg_id => {
                    let has_voice = response
                        .voice_response
                        .as_ref()
                        .is_some_and(|v| v.has_voice_response);
                    if let Some(resp) = response.response {
                        directives = resp.directives;
                    }
                    if !has_voice && tts_stream_id.is_none() {
                        break;
                    }
                }
                UniProxyEvent::TtsStart {
                    ref_message_id,
                    stream_id,
                    speak,
                } if ref_message_id == msg_id => {
                    tts_stream_id = Some(stream_id as u32);
                    let (tx, rx) = mpsc::unbounded_channel();
                    tts_tx = Some(tx);
                    let ducker = shared.deps.ducker.clone();
                    let level_override = tts_level_override(&speak);
                    tts_task = Some(AbortOnDrop(tokio::spawn(play_stream(
                        ducker,
                        rx,
                        level_override,
                    ))));
                }
                UniProxyEvent::TtsAudio { stream_id, data } if tts_stream_id == Some(stream_id) => {
                    if let Some(tx) = tts_tx.as_ref() {
                        let _ = tx.send(data);
                    }
                }
                UniProxyEvent::StreamClosed { stream_id }
                    if tts_stream_id == Some(stream_id as u32) =>
                {
                    drop(tts_tx.take());
                    break;
                }
                UniProxyEvent::Disconnected { .. } => break,
                _ => {}
            }
        }
        drop(tts_tx.take());
        if !directives.is_empty() {
            execute_directives(&shared, &directives, tts_task).await;
        } else if let Some(task) = tts_task {
            task.wait().await;
        }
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
    let mut ring_hold = Some(shared.deps.ring.show(Show::Thinking));
    shared.set_alice_state("THINKING");

    let mut directives = Vec::new();
    let mut spoken = false;
    let mut tts_stream_id: Option<u32> = None;
    let mut tts_tx: Option<mpsc::UnboundedSender<Vec<u8>>> = None;
    let mut tts_task: Option<AbortOnDrop> = None;
    let deadline = tokio::time::Instant::now() + TURN_TIMEOUT;

    while tokio::time::Instant::now() < deadline {
        let ev = match tokio::time::timeout_at(deadline, events.recv()).await {
            Ok(Ok(ev)) => ev,
            _ => break,
        };
        match ev {
            UniProxyEvent::AliceResponse {
                ref_message_id,
                response,
            } if ref_message_id == msg_id => {
                let has_voice = response
                    .voice_response
                    .as_ref()
                    .is_some_and(|v| v.has_voice_response);
                if let Some(resp) = response.response {
                    directives = resp.directives;
                }
                if !has_voice && tts_stream_id.is_none() {
                    break;
                }
            }
            UniProxyEvent::DeferredResponse { response } if response.request_id == req_id => {
                if let Some(ans) = response.answer {
                    log(format_args!("yandex alice: {}", ans.text));
                }
            }
            UniProxyEvent::TtsStart {
                ref_message_id,
                stream_id,
                speak,
            } if ref_message_id == msg_id => {
                tts_stream_id = Some(stream_id as u32);
                ring_hold = Some(shared.deps.ring.show(Show::Speaking));
                shared.set_alice_state("SPEAKING");
                let (tx, rx) = mpsc::unbounded_channel();
                tts_tx = Some(tx);
                let ducker = shared.deps.ducker.clone();
                let level_override = tts_level_override(&speak);
                tts_task = Some(AbortOnDrop(tokio::spawn(play_stream(
                    ducker,
                    rx,
                    level_override,
                ))));
            }
            UniProxyEvent::TtsAudio { stream_id, data } if tts_stream_id == Some(stream_id) => {
                spoken = true;
                if let Some(tx) = tts_tx.as_ref() {
                    let _ = tx.send(data);
                }
            }
            UniProxyEvent::StreamClosed { stream_id }
                if tts_stream_id == Some(stream_id as u32) =>
            {
                drop(tts_tx.take());
                break;
            }
            UniProxyEvent::Disconnected { .. } => break,
            _ => {}
        }
    }
    drop(tts_tx.take());
    execute_directives(shared, &directives, tts_task).await;
    drop(ring_hold);
    shared.set_alice_state("IDLE");
    spoken
}
