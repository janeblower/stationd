//! Speech of any provider that is not OpenAI-compatible: through Alice's
//! session, or an engine of [`stationd_providers`].

use std::time::Duration;

use stationd_cloud::legacy::alice::{self, Alice};
use stationd_cloud::legacy::runtime::Native;
use stationd_core::legacy::ProviderError;
use stationd_helpers::legacy::convert::ogg_to_pcm;
use stationd_helpers::legacy::http::Deadlines;
use stationd_providers::legacy::config::{AliceProvider, Provider, SttRoute, TtsRoute};
use stationd_providers::legacy::speech::{self, Ctx};
use tokio::time::Instant;

/// Alice's own voice, the one checked to work.
pub const ALICE_VOICE: &str = "shitova.us";

/// A short Russian phrase for checking recognizers.
pub const TEST_CLIP: &[u8] = include_bytes!("../check.ogg");
/// What [`TEST_CLIP`] says.
pub const TEST_CLIP_TEXT: &str = "Привет, это проверка связи.";
pub const TEST_PHRASE: &str = "Проверка синтеза речи.";

fn alice(settings: &AliceProvider, native: &Native) -> Alice {
    Alice {
        settings: settings.clone(),
        native: native.clone(),
    }
}

/// Like [`speech::transcribe`], for Alice too.
pub async fn transcribe(
    ctx: Ctx<'_>,
    native: &Native,
    provider: &Provider,
    route: &SttRoute,
    ogg: &[u8],
) -> Result<String, ProviderError> {
    let Provider::Alice(a) = provider else {
        return speech::transcribe(ctx, provider, route, ogg).await;
    };
    let by = Instant::now() + Duration::from_millis(route.timeout_ms);
    let a = alice(a, native);
    let text = alice::recognize(alice::enabled(&a)?, route.language.as_deref(), ogg, by).await?;
    if text.is_empty() {
        return Err(ProviderError::BadResponse("empty transcript".into()));
    }
    Ok(text)
}

/// Like [`speech::speak_stream`], for Alice too.
pub async fn speak_stream(
    ctx: Ctx<'_>,
    native: &Native,
    provider: &Provider,
    route: &TtsRoute,
    text: &str,
    mut on_pcm: impl FnMut(&[i16], u32),
) -> Result<u32, ProviderError> {
    let Provider::Alice(a) = provider else {
        return speech::speak_stream(ctx, provider, route, text, on_pcm).await;
    };
    let voice = Some(route.voice.as_str()).filter(|v| !v.is_empty());
    let speed = route.speed.map_or(1.0, f64::from);
    let by = Deadlines::new(route.timeout_ms).next();
    let a = alice(a, native);
    let voice = voice.unwrap_or(ALICE_VOICE);
    let ogg = alice::synthesize(alice::enabled(&a)?, text, voice, speed, by).await?;
    on_pcm(&ogg_to_pcm(&ogg, route.pcm_rate)?, route.pcm_rate);
    Ok(route.pcm_rate)
}

/// Like [`speech::probe`], for Alice too.
pub async fn probe(
    ctx: Ctx<'_>,
    native: &Native,
    provider: &Provider,
) -> Result<String, ProviderError> {
    match provider {
        Provider::Alice(a) => alice::probe(alice::enabled(&alice(a, native))?).await,
        _ => speech::probe(ctx, provider).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_test_clip_is_a_second_or_two_of_speech() {
        let pcm = ogg_to_pcm(TEST_CLIP, 16_000).unwrap();
        let seconds = pcm.len() as f64 / 16_000.0;
        assert!((1.0..4.0).contains(&seconds), "{seconds}");
    }
}
