//! Home Assistant as a speech proxy: its STT and TTS entities.

use reqwest::header::CONTENT_TYPE;
use reqwest::{Method, RequestBuilder};
use serde_json::{Value, json};
use stationd_core::{MIC_RATE, Pcm, ProviderError, Transcript};
use stationd_helpers::audio::{pcm_bytes, wav};
use stationd_helpers::http;

use crate::api::{MAX_AUDIO, bad, json as ask, send};
use crate::{HaAccess, HearingRoute, Model, Stage, VoiceRoute};

fn request(ha: &HaAccess, method: Method, path: &str) -> RequestBuilder {
    let url = format!("{}{path}", ha.url.trim_end_matches('/'));
    let request = http::client().request(method, url);
    request.bearer_auth(ha.token.expose())
}

fn engine(model: Option<&String>) -> Result<&String, ProviderError> {
    model.ok_or_else(|| bad("no speech engine is chosen"))
}

pub(crate) async fn transcribe(
    ha: &HaAccess,
    route: &HearingRoute,
    pcm: &[i16],
) -> Result<Transcript, ProviderError> {
    let path = format!("/api/stt/{}", engine(route.model.as_ref())?);
    let content = format!(
        "format=wav; codec=pcm; sample_rate={MIC_RATE}; bit_rate=16; channel=1; language={}",
        route.language
    );
    let request = request(ha, Method::POST, &path)
        .header("X-Speech-Content", content)
        .header(CONTENT_TYPE, "audio/wav")
        .body(pcm_bytes(pcm).collect::<Vec<u8>>());
    let answer = ask(request).await?;
    if answer["result"] != "success" {
        return Err(bad(format!("Home Assistant: {}", answer["result"])));
    }
    Ok(Transcript {
        text: answer["text"].as_str().unwrap_or_default().to_owned(),
        score: None,
    })
}

pub(crate) async fn speak(
    ha: &HaAccess,
    route: &VoiceRoute,
    text: &str,
) -> Result<Pcm, ProviderError> {
    let model = engine(route.model.as_ref())?;
    let mut options = json!({
        "preferred_format": "wav",
        "preferred_sample_channels": 1,
        "preferred_sample_bytes": 2,
    });
    if let Some(voice) = &route.voice {
        options["voice"] = json!(voice);
    }
    // Entities go by `engine_id`; older engines by `platform`.
    let by = match model.starts_with("tts.") {
        true => "engine_id",
        false => "platform",
    };
    let mut body = json!({"message": text, "options": options, by: model});
    if let Some(language) = &route.language {
        body["language"] = json!(language);
    }
    let answer = ask(request(ha, Method::POST, "/api/tts_get_url").json(&body)).await?;
    // `path` stays on the host of the settings; `url` names the external one.
    let path = answer["path"].as_str().filter(|p| p.starts_with('/'));
    let path = path.ok_or_else(|| bad("no path in the answer of tts_get_url"))?;
    let response = send(request(ha, Method::GET, path)).await?;
    let audio = http::body(response, MAX_AUDIO).await?;
    let (rate, samples) =
        wav::read(&audio).map_err(|_| bad("Home Assistant did not convert the speech to WAV"))?;
    if samples.is_empty() {
        return Err(bad("empty audio"));
    }
    Ok(Pcm { rate, samples })
}

/// Its engines for `stage`.
pub(crate) async fn list(ha: &HaAccess, stage: Stage) -> Result<Vec<Model>, ProviderError> {
    let prefix = match stage {
        Stage::Voices => "tts.",
        _ => "stt.",
    };
    let states = ask(request(ha, Method::GET, "/api/states")).await?;
    let states = states.as_array().into_iter().flatten();
    let named = states.filter_map(|s: &Value| {
        let id = s["entity_id"]
            .as_str()
            .filter(|id| id.starts_with(prefix))?;
        let name = s["attributes"]["friendly_name"].as_str().unwrap_or(id);
        Some(Model {
            id: id.to_owned(),
            name: name.to_owned(),
            ..Model::default()
        })
    });
    Ok(named.collect())
}

#[cfg(test)]
mod tests {
    use wiremock::matchers::{body_partial_json, header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;
    use crate::Secret;
    use crate::api::tests::answering;

    fn access(server: &MockServer) -> HaAccess {
        HaAccess {
            url: server.uri() + "/",
            token: Secret::new("t0k"),
        }
    }

    fn hearing() -> HearingRoute {
        let route = json!({"provider": "ha", "model": "stt.whisper"});
        serde_json::from_value(route).unwrap()
    }

    fn voice(model: &str) -> VoiceRoute {
        let route = json!({"provider": "ha", "model": model, "voice": "irina", "language": "ru"});
        serde_json::from_value(route).unwrap()
    }

    #[tokio::test]
    async fn speech_is_posted_raw_with_its_format_in_a_header() {
        let server = MockServer::start().await;
        let format =
            "format=wav; codec=pcm; sample_rate=16000; bit_rate=16; channel=1; language=ru";
        let heard = json!({"result": "success", "text": "Привет"});
        Mock::given(path("/api/stt/stt.whisper"))
            .and(header("authorization", "Bearer t0k"))
            .and(header("x-speech-content", format))
            .respond_with(ResponseTemplate::new(200).set_body_json(heard))
            .mount(&server)
            .await;
        let heard = transcribe(&access(&server), &hearing(), &[1, 2]).await;
        assert_eq!(heard.unwrap().text, "Привет");
        let sent = &server.received_requests().await.unwrap()[0];
        assert_eq!(sent.body, [1, 0, 2, 0]);

        let failed = json!({"result": "error"});
        let server = answering(ResponseTemplate::new(200).set_body_json(failed)).await;
        let heard = transcribe(&access(&server), &hearing(), &[1]).await;
        assert!(matches!(heard, Err(ProviderError::BadResponse(_))));
    }

    #[tokio::test]
    async fn a_voice_is_fetched_from_the_same_host() {
        let server = MockServer::start().await;
        Mock::given(path("/api/tts_get_url"))
            .and(body_partial_json(json!({
                "engine_id": "tts.piper", "message": "Привет", "language": "ru",
                "options": {"voice": "irina", "preferred_format": "wav"},
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "url": "https://external.example/api/tts_proxy/abc.wav",
                "path": "/api/tts_proxy/abc.wav",
            })))
            .mount(&server)
            .await;
        let sound = ResponseTemplate::new(200).set_body_bytes(wav::write(&[5, -5], 22_050));
        Mock::given(path("/api/tts_proxy/abc.wav"))
            .respond_with(sound)
            .mount(&server)
            .await;
        let said = speak(&access(&server), &voice("tts.piper"), "Привет").await;
        let said = said.unwrap();
        assert_eq!((said.rate, said.samples), (22_050, vec![5, -5]));
    }

    #[tokio::test]
    async fn older_engines_go_by_platform_and_mp3_is_refused() {
        let server = MockServer::start().await;
        Mock::given(body_partial_json(json!({"platform": "google_translate"})))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"path": "/a.mp3"})))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(b"ID3\x03"))
            .mount(&server)
            .await;
        let said = speak(&access(&server), &voice("google_translate"), "x").await;
        assert!(said.unwrap_err().to_string().contains("WAV"));
    }

    #[tokio::test]
    async fn engines_are_listed_by_stage() {
        let states = json!([
            {"entity_id": "stt.whisper", "attributes": {"friendly_name": "Whisper"}},
            {"entity_id": "tts.piper", "attributes": {}},
            {"entity_id": "light.kitchen", "attributes": {}},
        ]);
        let server = answering(ResponseTemplate::new(200).set_body_json(states)).await;
        let ha = access(&server);
        let ears = list(&ha, Stage::Hearing).await.unwrap();
        assert_eq!((ears.len(), ears[0].name.as_str()), (1, "Whisper"));
        let voices = list(&ha, Stage::Voices).await.unwrap();
        assert_eq!((voices.len(), voices[0].name.as_str()), (1, "tts.piper"));
    }
}
