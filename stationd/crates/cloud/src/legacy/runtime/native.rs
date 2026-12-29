//! The runtime's session as the `alice` provider uses it.

use std::fmt;
use std::sync::{Arc, OnceLock};

use anyhow::Result;
use tokio::sync::broadcast;
use tokio::time::Instant;

use super::execute::{can_execute, execute_one};
use super::state::SharedState;
use crate::legacy::alice::{Incoming, transport};
use crate::legacy::directives::parse_directive;
use crate::legacy::uniproxy::{UniProxyEvent, UniProxyHandle};
use crate::proto::server_event::Event as S;
use crate::proto::{Directive, EventHeader};
use stationd_core::legacy::ProviderError;

/// The native runtime; empty until it starts, and for good if it cannot.
#[derive(Clone, Default)]
pub struct Native(Arc<OnceLock<Arc<SharedState>>>);

impl fmt::Debug for Native {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Native")
    }
}

/// It is no setting: configs that differ in it alone are the same.
impl PartialEq for Native {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Native {
    pub(super) fn started(&self, shared: Arc<SharedState>) {
        let _ = self.0.set(shared);
    }

    pub(crate) async fn link(&self) -> Result<Link, ProviderError> {
        let shared = self
            .0
            .get()
            .ok_or_else(|| transport("yandex is not running"))?;
        let handle = shared.session.read().await.clone();
        let handle = handle.ok_or_else(|| transport("no session with the cloud"))?;
        Ok(Link {
            shared: shared.clone(),
            events: handle.subscribe(),
            handle,
            asked: None,
        })
    }

    /// Whether the speaker can do what `d` tells, as things are now.
    pub(crate) fn can(&self, d: &Directive) -> bool {
        self.0
            .get()
            .is_some_and(|shared| can_execute(shared, &parse_directive(d)))
    }

    pub async fn carry_out(&self, d: &Directive) -> Result<()> {
        match self.0.get() {
            Some(shared) => execute_one(shared, parse_directive(d)).await,
            None => anyhow::bail!("yandex is not running"),
        }
    }
}

/// One request's use of the session. A question dropped before its answer
/// is taken back.
pub(crate) struct Link {
    shared: Arc<SharedState>,
    handle: UniProxyHandle,
    events: broadcast::Receiver<UniProxyEvent>,
    asked: Option<String>,
}

impl Link {
    pub(crate) fn new_stream(&self) -> u32 {
        self.handle.new_stream()
    }

    pub(crate) fn send(&self, frame: Vec<u8>) -> Result<(), ProviderError> {
        self.handle
            .send(frame)
            .map_err(|e| transport(e.to_string()))
    }

    /// Asks `phrase` as if typed, with the speaker's state; the message and
    /// request IDs to know the answer by.
    pub(crate) async fn ask(&mut self, phrase: &str) -> Result<(String, String), ProviderError> {
        let creds = self.shared.auth.credentials();
        let creds = creds.ok_or_else(|| transport("no account"))?;
        let state = self.shared.device_state().await;
        let ids = self
            .handle
            .send_text_input(&creds.auth_token, phrase, state)
            .map_err(|e| transport(e.to_string()))?;
        self.asked = Some(ids.0.clone());
        Ok(ids)
    }

    pub(crate) async fn next(&mut self, by: Instant) -> Result<Incoming, ProviderError> {
        let event = tokio::time::timeout_at(by, self.events.recv())
            .await
            .map_err(|_| ProviderError::Timeout)?
            .map_err(|e| transport(e.to_string()))?;
        let answer = |ref_message_id, stream_id, event| {
            let header = EventHeader {
                ref_message_id,
                stream_id,
                ..Default::default()
            };
            Incoming::Event(header, event)
        };
        Ok(match event {
            UniProxyEvent::AsrResult {
                ref_message_id,
                result,
            } => answer(ref_message_id, None, S::AsrResult(result)),
            UniProxyEvent::AliceResponse {
                ref_message_id,
                response,
            } => {
                if self.asked.as_ref() == Some(&ref_message_id) {
                    self.asked = None;
                }
                answer(ref_message_id, None, S::AliceResponse(response))
            }
            UniProxyEvent::DeferredResponse { response } => {
                answer(String::new(), None, S::DeferredAliceResponse(response))
            }
            UniProxyEvent::TtsStart {
                ref_message_id,
                stream_id,
                speak,
            } => answer(ref_message_id, Some(stream_id), S::TtsSpeak(speak)),
            UniProxyEvent::TtsAudio { stream_id, data } => Incoming::Audio(stream_id, data),
            UniProxyEvent::StreamClosed { stream_id } => Incoming::Closed(stream_id),
            UniProxyEvent::Disconnected { reason } => {
                return Err(transport(format!("disconnected: {reason}")));
            }
            UniProxyEvent::Connected { .. }
            | UniProxyEvent::SpotterValidation { .. }
            | UniProxyEvent::Push { .. } => Incoming::Other,
        })
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        if let Some(message_id) = self.asked.take() {
            let _ = self.handle.cancel(&message_id);
        }
    }
}
