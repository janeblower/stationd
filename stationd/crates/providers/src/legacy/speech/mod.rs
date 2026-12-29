//! Speech engines other than OpenAI-compatible APIs: Wyoming, Home
//! Assistant, WebSocket recognizers and HTTP APIs described by templates.

#[cfg(test)]
use std::collections::BTreeMap;
#[cfg(test)]
use std::path::PathBuf;
use std::time::Duration;

use reqwest::Client;
use tokio::time::Instant;

#[cfg(test)]
use crate::legacy::config::HomeAssistantConnection;
use crate::legacy::config::{Connections, Provider, SttRoute, TtsRoute};
use crate::legacy::providers::Transcript;
use stationd_core::legacy::ProviderError;
use stationd_helpers::legacy::convert::{self, Speech};
use stationd_helpers::legacy::http::{Deadlines, timeout_at};
#[cfg(test)]
use stationd_helpers::legacy::web::HttpConnection;

pub mod home_assistant;
pub mod http;
pub mod websocket;
pub mod wyoming;

/// The most audio one synthesis may return: minutes of speech.
pub const MAX_AUDIO_BYTES: usize = 16 << 20;
/// The most text an answer about a transcript may hold.
pub const MAX_TEXT_BYTES: usize = 64 << 10;
/// Bounds a health probe.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// What engines need from the daemon: their connections and a client for
/// Home Assistant.
#[derive(Clone, Copy)]
pub struct Ctx<'a> {
    pub http: &'a Client,
    pub connections: &'a dyn Connections,
}

fn not_an_engine() -> ProviderError {
    ProviderError::Transport("an OpenAI-compatible provider is called directly".into())
}

/// Recognizes one Ogg/Opus utterance within `route.timeout_ms`.
pub async fn transcribe(
    ctx: Ctx<'_>,
    provider: &Provider,
    route: &SttRoute,
    ogg: &[u8],
) -> Result<String, ProviderError> {
    let by = Instant::now() + Duration::from_millis(route.timeout_ms);
    let pcm = |rate| convert::ogg_to_pcm(ogg, rate);
    let text = match provider {
        Provider::Openai(_) | Provider::Alice(_) => return Err(not_an_engine()),
        Provider::Wyoming(w) => {
            wyoming::transcribe(&w.address, route, &pcm(convert::STT_RATE)?, by).await?
        }
        Provider::HomeAssistant(h) => {
            let pcm = pcm(convert::STT_RATE)?;
            timeout_at(by, home_assistant::transcribe(ctx, h, route, &pcm)).await??
        }
        Provider::Websocket(w) => {
            timeout_at(by, websocket::transcribe(w, &pcm(w.sample_rate)?)).await??
        }
        Provider::Http(h) => timeout_at(by, http::transcribe(ctx, h, route, ogg)).await??,
    };
    if text.is_empty() {
        return Err(ProviderError::BadResponse("empty transcript".into()));
    }
    Ok(text)
}

/// Recognition on a streaming route, fed while the phrase is said; see
/// [`websocket::transcribe_live`]. Dropping it ends the recognition.
pub struct Live(pub tokio::task::JoinHandle<Result<Transcript, ProviderError>>);

impl Drop for Live {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl Live {
    /// The text once the phrase has ended, within `route.timeout_ms`.
    pub async fn result(mut self, route: &SttRoute) -> Result<Transcript, ProviderError> {
        let by = Instant::now() + Duration::from_millis(route.timeout_ms);
        let heard = timeout_at(by, &mut self.0)
            .await?
            .map_err(|e| ProviderError::Transport(e.to_string()))??;
        if heard.text.is_empty() {
            // asr-golos hears nothing at all in some phrases, scoring them near zero.
            let score = heard.score.map(|s| format!(", score {s:.3}"));
            return Err(ProviderError::BadResponse(format!(
                "empty transcript{}",
                score.unwrap_or_default()
            )));
        }
        Ok(heard)
    }
}

/// Synthesizes `text`, handing PCM to `on_pcm` as it arrives with its
/// rate, which it also returns. `route.timeout_ms` bounds the wait for the
/// first audio and every pause after it.
pub async fn speak_stream(
    ctx: Ctx<'_>,
    provider: &Provider,
    route: &TtsRoute,
    text: &str,
    mut on_pcm: impl FnMut(&[i16], u32),
) -> Result<u32, ProviderError> {
    let mut deadlines = Deadlines::new(route.timeout_ms);
    let whole = |speech: Speech, on_pcm: &mut dyn FnMut(&[i16], u32)| {
        on_pcm(&speech.pcm, speech.rate);
        speech.rate
    };
    match provider {
        Provider::Openai(_) | Provider::Websocket(_) | Provider::Alice(_) => Err(not_an_engine()),
        Provider::Wyoming(w) => {
            wyoming::speak(&w.address, route, text, &mut deadlines, on_pcm).await
        }
        Provider::HomeAssistant(h) => {
            let speech =
                timeout_at(deadlines.next(), home_assistant::speak(ctx, h, route, text)).await??;
            Ok(whole(speech, &mut on_pcm))
        }
        Provider::Http(h) => {
            let speech = timeout_at(deadlines.next(), http::speak(ctx, h, route, text)).await??;
            Ok(whole(speech, &mut on_pcm))
        }
    }
}

/// Whether a provider answers, with a line about what it offers.
pub async fn probe(ctx: Ctx<'_>, provider: &Provider) -> Result<String, ProviderError> {
    let by = Instant::now() + PROBE_TIMEOUT;
    match provider {
        Provider::Openai(_) | Provider::Alice(_) => Err(not_an_engine()),
        Provider::Wyoming(w) => Ok(summary(&wyoming::describe(&w.address, by).await?)),
        Provider::HomeAssistant(h) => timeout_at(by, home_assistant::probe(ctx, h)).await?,
        Provider::Websocket(w) => timeout_at(by, websocket::probe(w)).await?,
        Provider::Http(h) => timeout_at(by, http::probe(ctx, h)).await?,
    }
}

/// `asr: faster-whisper (tiny-int8) · tts: piper (3 voices)` from a Wyoming `info`.
fn summary(info: &serde_json::Map<String, serde_json::Value>) -> String {
    let names = |kind: &str, items: &str| -> Option<String> {
        let list = info.get(kind)?.as_array()?;
        let parts: Vec<String> = list
            .iter()
            .map(|p| {
                let inner = p[items].as_array().map_or(0, Vec::len);
                format!("{} ({inner} {items})", p["name"].as_str().unwrap_or("?"))
            })
            .collect();
        (!parts.is_empty()).then(|| format!("{kind}: {}", parts.join(", ")))
    };
    let parts: Vec<String> = [names("asr", "models"), names("tts", "voices")]
        .into_iter()
        .flatten()
        .collect();
    if parts.is_empty() {
        "no asr or tts services".into()
    } else {
        parts.join(" · ")
    }
}

/// Connections a test gives as the config would hold them.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct Fixed {
    pub(crate) dir: PathBuf,
    home: BTreeMap<String, HomeAssistantConnection>,
    http: BTreeMap<String, HttpConnection>,
}

#[cfg(test)]
impl Connections for Fixed {
    fn home_assistant(&self, id: &str) -> Option<&HomeAssistantConnection> {
        self.home.get(id)
    }

    fn http(&self, id: &str) -> Option<&HttpConnection> {
        self.http.get(id)
    }

    fn key_file(&self, id: &str) -> PathBuf {
        self.dir.join(id)
    }
}

/// `home` and `http` connections by id, with a directory for their secrets.
#[cfg(test)]
pub(crate) fn test_connections(home: serde_json::Value, http: serde_json::Value) -> Fixed {
    let dir = std::env::temp_dir().join(format!("stationd-speech-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    Fixed {
        dir,
        home: serde_json::from_value(home).unwrap(),
        http: serde_json::from_value(http).unwrap(),
    }
}

#[cfg(test)]
pub(crate) fn test_client() -> Client {
    let _ = rustls::crypto::ring::default_provider().install_default();
    stationd_helpers::legacy::http::http_client().unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn an_empty_live_phrase_keeps_its_score() {
        let heard = Transcript {
            score: Some(-0.57),
            ..String::new().into()
        };
        let live = Live(tokio::spawn(async move { Ok(heard) }));
        let route: SttRoute =
            serde_json::from_value(serde_json::json!({"provider": "golos"})).unwrap();
        assert_eq!(
            live.result(&route).await.unwrap_err(),
            ProviderError::BadResponse("empty transcript, score -0.570".into())
        );
    }

    #[tokio::test]
    async fn openai_providers_are_not_engines() {
        let connections = Fixed::default();
        let ctx = Ctx {
            http: &test_client(),
            connections: &connections,
        };
        let openai: Provider =
            serde_json::from_value(serde_json::json!({"base_url": "https://x", "key_file": "k"}))
                .unwrap();
        assert!(probe(ctx, &openai).await.is_err());
    }
}
