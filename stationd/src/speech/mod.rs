//! Speech engines other than OpenAI-compatible APIs: Wyoming, Home
//! Assistant, WebSocket recognizers and HTTP APIs described by templates.

use std::time::Duration;

use reqwest::Client;
use tokio::time::Instant;

use crate::config::{Config, Provider, SttRoute, TtsRoute};
use crate::providers::{ProviderError, Speech, Transcript};

pub mod convert;
pub mod home_assistant;
pub mod http;
pub mod websocket;
pub mod wyoming;

/// The most audio one synthesis may return: minutes of speech.
pub const MAX_AUDIO_BYTES: usize = 16 << 20;
/// The most text an answer about a transcript may hold.
pub const MAX_TEXT_BYTES: usize = 64 << 10;
/// Hard cap on a whole synthesis; pauses are bounded by the route timeout.
const SPEECH_LIMIT: Duration = Duration::from_secs(60);
/// Bounds a health probe.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// What engines need from the daemon: the config that holds their
/// connections, and a client for Home Assistant.
#[derive(Clone, Copy)]
pub struct Ctx<'a> {
    pub http: &'a Client,
    pub config: &'a Config,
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
        Provider::Openai(_) => return Err(not_an_engine()),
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
        Provider::Alice(a) => {
            crate::alice::recognize(
                crate::alice::enabled(a)?,
                route.language.as_deref(),
                ogg,
                by,
            )
            .await?
        }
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
        Provider::Openai(_) | Provider::Websocket(_) => Err(not_an_engine()),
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
        Provider::Alice(a) => {
            let voice = Some(route.voice.as_str()).filter(|v| !v.is_empty());
            let speed = route.speed.map_or(1.0, f64::from);
            let ogg = crate::alice::synthesize(
                crate::alice::enabled(a)?,
                text,
                voice.unwrap_or(ALICE_VOICE),
                speed,
                deadlines.next(),
            )
            .await?;
            let speech = Speech {
                pcm: convert::ogg_to_pcm(&ogg, route.pcm_rate)?,
                rate: route.pcm_rate,
            };
            Ok(whole(speech, &mut on_pcm))
        }
    }
}

/// Alice's own voice, the one checked to work.
pub const ALICE_VOICE: &str = "shitova.us";

/// Whether a provider answers, with a line about what it offers.
pub async fn probe(ctx: Ctx<'_>, provider: &Provider) -> Result<String, ProviderError> {
    let by = Instant::now() + PROBE_TIMEOUT;
    match provider {
        Provider::Openai(_) => Err(not_an_engine()),
        Provider::Wyoming(w) => Ok(summary(&wyoming::describe(&w.address, by).await?)),
        Provider::HomeAssistant(h) => timeout_at(by, home_assistant::probe(ctx, h)).await?,
        Provider::Websocket(w) => timeout_at(by, websocket::probe(w)).await?,
        Provider::Http(h) => timeout_at(by, http::probe(ctx, h)).await?,
        Provider::Alice(a) => crate::alice::probe(crate::alice::enabled(a)?, by).await,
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

/// When the next piece of audio must arrive: the first by the route
/// timeout, each later one within a pause of the same length.
pub struct Deadlines {
    pause: Duration,
    first_by: Instant,
    limit: Instant,
    heard: bool,
}

impl Deadlines {
    pub fn new(timeout_ms: u64) -> Self {
        let now = Instant::now();
        let pause = Duration::from_millis(timeout_ms);
        Self {
            pause,
            first_by: now + pause,
            limit: now + SPEECH_LIMIT,
            heard: false,
        }
    }

    pub fn next(&self) -> Instant {
        let by = if self.heard {
            Instant::now() + self.pause
        } else {
            self.first_by
        };
        by.min(self.limit)
    }

    pub fn heard(&mut self) {
        self.heard = true;
    }

    pub fn has_heard(&self) -> bool {
        self.heard
    }
}

pub async fn timeout_at<T>(
    deadline: Instant,
    work: impl Future<Output = T>,
) -> Result<T, ProviderError> {
    tokio::time::timeout_at(deadline, work)
        .await
        .map_err(|_| ProviderError::Timeout)
}

/// A short Russian phrase for checking recognizers.
pub const TEST_CLIP: &[u8] = include_bytes!("check.ogg");
/// What [`TEST_CLIP`] says.
pub const TEST_CLIP_TEXT: &str = "Привет, это проверка связи.";
pub const TEST_PHRASE: &str = "Проверка синтеза речи.";

/// A config holding only `plugins`, for engines that use connections.
#[cfg(test)]
pub(crate) fn test_config(plugins: serde_json::Value) -> Config {
    let mut config = Config::from_json(
        &serde_json::json!({
            "listen": "127.0.0.1:1", "timezone": "UTC", "providers": {},
            "stt": [], "llm": [], "tts": [],
            "assistant": {"system_prompt": "", "error_phrase": "", "no_balance_phrase": ""},
            "plugins": plugins,
        })
        .to_string(),
    )
    .unwrap();
    config.dir = std::env::temp_dir().join(format!("stationd-speech-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(config.dir.join("keys")).unwrap();
    config
}

#[cfg(test)]
pub(crate) fn test_client() -> Client {
    let _ = rustls::crypto::ring::default_provider().install_default();
    crate::providers::http_client().unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_test_clip_is_a_second_or_two_of_speech() {
        let pcm = convert::ogg_to_pcm(TEST_CLIP, convert::STT_RATE).unwrap();
        let seconds = pcm.len() as f64 / f64::from(convert::STT_RATE);
        assert!((1.0..4.0).contains(&seconds), "{seconds}");
    }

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
        let config = test_config(serde_json::json!({}));
        let ctx = Ctx {
            http: &test_client(),
            config: &config,
        };
        let openai: Provider =
            serde_json::from_value(serde_json::json!({"base_url": "https://x", "key_file": "k"}))
                .unwrap();
        assert!(probe(ctx, &openai).await.is_err());
    }
}
