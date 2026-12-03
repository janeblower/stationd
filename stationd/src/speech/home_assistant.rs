//! Home Assistant as a speech proxy: its STT and TTS entities, reached with
//! the token of an existing Home Assistant connection.

use reqwest::header::CONTENT_TYPE;
use reqwest::{RequestBuilder, Response};
use serde::Serialize;
use serde_json::{Value, json};

use super::convert::{STT_RATE, parse_wav, pcm_bytes};
use super::{Ctx, MAX_AUDIO_BYTES, MAX_TEXT_BYTES};
use crate::config::{
    Connection, HaSpeech, HomeAssistantConnection, SttRoute, TtsRoute, connection,
};
use crate::providers::{ProviderError, Speech};

const ERROR_BODY_CHARS: usize = 300;

struct Ha<'a> {
    ctx: Ctx<'a>,
    conn: &'a HomeAssistantConnection,
    token: String,
}

impl<'a> Ha<'a> {
    fn new(ctx: Ctx<'a>, speech: &HaSpeech) -> Result<Self, ProviderError> {
        let Some(Connection::HomeAssistant(conn)) =
            connection(&ctx.config.plugins, &speech.connection)
        else {
            return Err(ProviderError::Transport(format!(
                "no home_assistant connection {}",
                speech.connection
            )));
        };
        let token = std::fs::read_to_string(&conn.token_file).unwrap_or_default();
        let token = token.trim().to_owned();
        if token.is_empty() {
            return Err(ProviderError::Transport(
                "the Home Assistant token is not set".into(),
            ));
        }
        Ok(Self { ctx, conn, token })
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.conn.base_url.trim_end_matches('/'))
    }

    fn get(&self, path: &str) -> RequestBuilder {
        self.ctx.http.get(self.url(path)).bearer_auth(&self.token)
    }

    fn post(&self, path: &str) -> RequestBuilder {
        self.ctx.http.post(self.url(path)).bearer_auth(&self.token)
    }
}

async fn send(req: RequestBuilder) -> Result<Response, ProviderError> {
    let resp = req.send().await?;
    let status = resp.status();
    if status.is_success() {
        return Ok(resp);
    }
    let body = resp.text().await.unwrap_or_default();
    Err(ProviderError::Status {
        status: status.as_u16(),
        body: body.chars().take(ERROR_BODY_CHARS).collect(),
    })
}

async fn json(resp: Response) -> Result<Value, ProviderError> {
    let (bytes, cut) = read(resp, MAX_TEXT_BYTES).await?;
    if cut {
        return Err(ProviderError::BadResponse("the answer is too large".into()));
    }
    serde_json::from_slice(&bytes).map_err(|e| ProviderError::BadResponse(e.to_string()))
}

async fn read(mut resp: Response, max: usize) -> Result<(Vec<u8>, bool), ProviderError> {
    let mut out = Vec::new();
    while let Some(chunk) = resp.chunk().await? {
        if out.len() + chunk.len() > max {
            return Ok((out, true));
        }
        out.extend_from_slice(&chunk);
    }
    Ok((out, false))
}

/// `ru` or `ru-RU` as HA's STT wants it; it checks the language against the engine.
fn language(route_language: Option<&str>) -> &str {
    route_language.unwrap_or("ru")
}

/// Posts 16 kHz `pcm` to `/api/stt/<route.model>`.
pub async fn transcribe(
    ctx: Ctx<'_>,
    speech: &HaSpeech,
    route: &SttRoute,
    pcm: &[i16],
) -> Result<String, ProviderError> {
    let ha = Ha::new(ctx, speech)?;
    let content = format!(
        "format=wav; codec=pcm; sample_rate={STT_RATE}; bit_rate=16; channel=1; language={}",
        language(route.language.as_deref())
    );
    let body: Vec<u8> = pcm_bytes(pcm).collect();
    let req = ha
        .post(&format!("/api/stt/{}", route.model))
        .header("X-Speech-Content", content)
        .header(CONTENT_TYPE, "audio/wav")
        .body(body);
    let answer = json(send(req).await?).await?;
    if answer["result"].as_str() != Some("success") {
        return Err(ProviderError::BadResponse(format!(
            "Home Assistant could not recognize: {}",
            answer["result"]
        )));
    }
    Ok(answer["text"]
        .as_str()
        .unwrap_or_default()
        .trim()
        .to_owned())
}

/// Asks `/api/tts_get_url` for WAV from the engine in `route.model`, then
/// fetches it from the same Home Assistant.
pub async fn speak(
    ctx: Ctx<'_>,
    speech: &HaSpeech,
    route: &TtsRoute,
    text: &str,
) -> Result<Speech, ProviderError> {
    let ha = Ha::new(ctx, speech)?;
    let mut options = json!({
        "preferred_format": "wav",
        "preferred_sample_channels": 1,
        "preferred_sample_bytes": 2,
    });
    if !route.voice.is_empty() {
        options["voice"] = json!(route.voice);
    }
    // Entities go by `engine_id`; older platform engines by `platform`.
    let engine = if route.model.starts_with("tts.") {
        "engine_id"
    } else {
        "platform"
    };
    let mut ask = json!({"message": text, "options": options, engine: route.model});
    if let Some(lang) = &route.language {
        ask["language"] = json!(lang);
    }
    let answer = json(send(ha.post("/api/tts_get_url").json(&ask)).await?).await?;
    // `path` stays on the configured host; `url` names HA's external address.
    let path = answer["path"]
        .as_str()
        .filter(|p| p.starts_with('/'))
        .ok_or_else(|| ProviderError::BadResponse("no path in tts_get_url answer".into()))?;
    let (audio, cut) = read(send(ha.get(path)).await?, MAX_AUDIO_BYTES).await?;
    if cut {
        return Err(ProviderError::BadResponse("too much audio".into()));
    }
    parse_wav(&audio).map_err(|_| {
        ProviderError::BadResponse("Home Assistant did not convert the speech to WAV".into())
    })
}

/// Whether the API answers with this token.
pub async fn probe(ctx: Ctx<'_>, speech: &HaSpeech) -> Result<String, ProviderError> {
    let ha = Ha::new(ctx, speech)?;
    let answer = json(send(ha.get("/api/")).await?).await?;
    Ok(answer["message"]
        .as_str()
        .unwrap_or("API running")
        .to_owned())
}

#[derive(Debug, Serialize)]
pub struct Entity {
    pub id: String,
    pub name: String,
}

/// The STT and TTS entities Home Assistant has, for picking one in the UI.
pub async fn entities(
    ctx: Ctx<'_>,
    speech: &HaSpeech,
) -> Result<(Vec<Entity>, Vec<Entity>), ProviderError> {
    let ha = Ha::new(ctx, speech)?;
    let (bytes, cut) = read(send(ha.get("/api/states")).await?, MAX_AUDIO_BYTES).await?;
    if cut {
        return Err(ProviderError::BadResponse(
            "the state list is too large".into(),
        ));
    }
    let states: Vec<Value> =
        serde_json::from_slice(&bytes).map_err(|e| ProviderError::BadResponse(e.to_string()))?;
    let pick = |prefix: &str| -> Vec<Entity> {
        states
            .iter()
            .filter_map(|s| {
                let id = s["entity_id"].as_str()?;
                id.starts_with(prefix).then(|| Entity {
                    id: id.to_owned(),
                    name: s["attributes"]["friendly_name"]
                        .as_str()
                        .unwrap_or(id)
                        .to_owned(),
                })
            })
            .collect()
    };
    Ok((pick("stt."), pick("tts.")))
}

#[cfg(test)]
mod tests;
