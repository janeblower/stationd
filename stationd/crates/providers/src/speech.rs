//! Hearing and voices over OpenAI's `/audio` paths.

use reqwest::multipart::{Form, Part};
use reqwest::{Method, Response};
use serde_json::json;
use stationd_core::{MIC_RATE, Pcm, PcmTx, ProviderError, Transcript};
use stationd_helpers::audio::{encode_ogg_opus, pcm_from_le_bytes, wav};
use stationd_helpers::http::{self, Deadlines};
use stationd_helpers::text::normalize;

use crate::api::{Api, MAX_AUDIO, bad, content_type, json, read_json, send, transport};
use crate::{HearingRoute, VoiceRoute};

/// Sent when there is no hint: `language` alone did not stop
/// gpt-4o-mini-transcribe from writing «выключи радио» in Polish.
const RUSSIAN_PROMPT: &str = "Команда умной колонке на русском языке.";
const VOICE_RATE: u32 = 24_000;
/// Models whose raw audio has another rate and that do not tell it.
const VOICE_RATES: [(&str, u32); 2] = [("fish-audio/", 44_100), ("heygen/", 44_100)];

/// Recognizes 16 kHz `pcm`; `hint` is what was probably said.
pub(crate) async fn transcribe(
    api: &Api,
    route: &HearingRoute,
    pcm: &[i16],
    hint: Option<&str>,
) -> Result<Transcript, ProviderError> {
    let pcm = pcm.to_vec();
    let ogg = tokio::task::spawn_blocking(move || encode_ogg_opus(&pcm, MIC_RATE, 1))
        .await
        .map_err(transport)??;
    let file = Part::bytes(ogg).file_name("phrase.ogg");
    let file = file.mime_str("audio/ogg").map_err(transport)?;
    let model = route.model.clone().unwrap_or_default();
    // The successor of OpenAI's other models takes a list and refuses both.
    let language = match model.starts_with("gpt-transcribe") {
        true => "languages[]",
        false => "language",
    };
    let mut form = Form::new()
        .text(language, route.language.clone())
        .text("response_format", "json")
        .part("file", file);
    if !model.is_empty() {
        form = form.text("model", model);
    }
    let prompt = hint.or_else(|| route.language.starts_with("ru").then_some(RUSSIAN_PROMPT));
    if let Some(prompt) = prompt.filter(|_| !api.preset.strict) {
        form = form.text("prompt", prompt.to_owned());
    }
    let request = api.request(Method::POST, "audio/transcriptions");
    let answer = json(request.multipart(form)).await?;
    let text = answer["text"]
        .as_str()
        .ok_or_else(|| bad("no text in the transcription"))?;
    // Given silence, a model may write out its prompt instead.
    if hint.is_none() && normalize(text) == normalize(RUSSIAN_PROMPT) {
        return Err(ProviderError::NoSpeech);
    }
    Ok(Transcript {
        text: text.to_owned(),
        score: None,
    })
}

/// Speaks `text`, sending the sound to `out` as it arrives.
pub(crate) async fn speak(
    api: &Api,
    route: &VoiceRoute,
    text: &str,
    whisper: bool,
    limits: Deadlines,
    out: &PcmTx,
) -> Result<(), ProviderError> {
    let mut body = json!({"input": text, "response_format": "pcm"});
    let mut set = |name: &str, value: Option<serde_json::Value>| {
        if let Some(value) = value {
            body[name] = value;
        }
    };
    set("model", route.model.as_ref().map(|m| json!(m)));
    set("voice", route.voice.as_ref().map(|v| json!(v)));
    set("speed", route.speed.map(|s| json!(s)));
    let manner = route
        .instructions
        .as_ref()
        .map(|i| match whisper && !route.whisper {
            true => json!(format!("{i} Говори шёпотом.")),
            false => json!(i),
        });
    set("instructions", manner);
    let request = api.request(Method::POST, "audio/speech").json(&body);
    let first = async {
        let mut sound = Sound::open(request, route).await?;
        let pcm = sound.next().await?;
        Ok::<_, ProviderError>((sound, pcm))
    };
    let (mut sound, mut pcm) = limits.wait(first).await??;
    if pcm.is_none() {
        return Err(bad("empty audio"));
    }
    while let Some(piece) = pcm {
        if out.send(piece).is_err() {
            return Ok(());
        }
        pcm = limits.wait(sound.next()).await??;
    }
    Ok(())
}

enum Sound {
    /// Raw samples, with the odd byte a piece may end with.
    Raw {
        response: Response,
        rate: u32,
        odd: Vec<u8>,
    },
    Whole(Option<Pcm>),
}

impl Sound {
    async fn open(
        request: reqwest::RequestBuilder,
        route: &VoiceRoute,
    ) -> Result<Self, ProviderError> {
        let response = send(request).await?;
        let kind = content_type(&response);
        if kind.starts_with("application/json") {
            read_json(response).await?;
            return Err(bad("the answer is not audio"));
        }
        // Some servers of one's own know no raw samples.
        if kind.starts_with("audio/wav") || kind.starts_with("audio/x-wav") {
            let (rate, samples) = wav::read(&http::body(response, MAX_AUDIO).await?)?;
            let pcm = (!samples.is_empty()).then_some(Pcm { rate, samples });
            return Ok(Self::Whole(pcm));
        }
        let packed = ["mpeg", "mp3", "ogg", "opus", "flac", "aac"];
        let packed = packed.iter().any(|p| {
            kind.strip_prefix("audio/")
                .is_some_and(|k| k.starts_with(p))
        });
        if packed || kind.starts_with("text/") {
            return Err(bad(format!("the voice sent {kind} instead of raw samples")));
        }
        Ok(Self::Raw {
            rate: told_rate(kind).unwrap_or_else(|| usual_rate(route)),
            response,
            odd: Vec::new(),
        })
    }

    async fn next(&mut self) -> Result<Option<Pcm>, ProviderError> {
        let (response, rate, odd) = match self {
            Self::Whole(pcm) => return Ok(pcm.take()),
            Self::Raw {
                response,
                rate,
                odd,
            } => (response, *rate, odd),
        };
        while let Some(chunk) = response.chunk().await? {
            let mut bytes = std::mem::take(odd);
            bytes.extend_from_slice(&chunk);
            if bytes.len() % 2 == 1 {
                odd.extend(bytes.pop());
            }
            if !bytes.is_empty() {
                let samples = pcm_from_le_bytes(&bytes);
                return Ok(Some(Pcm { rate, samples }));
            }
        }
        Ok(None)
    }
}

/// The rate in a content type such as `audio/pcm;rate=24000;channels=1`.
fn told_rate(kind: &str) -> Option<u32> {
    let mut parameters = kind.split(';').map(str::trim);
    let rate = parameters.find_map(|p| p.strip_prefix("rate="))?;
    rate.parse().ok().filter(|rate| *rate > 0)
}

fn usual_rate(route: &VoiceRoute) -> u32 {
    let model = route.model.as_deref().unwrap_or_default();
    let known = VOICE_RATES.iter().find(|(m, _)| model.starts_with(m));
    route
        .rate
        .unwrap_or_else(|| known.map_or(VOICE_RATE, |(_, rate)| *rate))
}

#[cfg(test)]
mod tests;
