use serde_json::json;
use wiremock::matchers::{body_partial_json, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;
use crate::config::Config;
use crate::speech::convert::wav;
use crate::speech::{test_client, test_config};

fn config(server: &MockServer, token: &str) -> Config {
    let dir = std::env::temp_dir().join(format!("stationd-ha-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let token_file = dir.join("token");
    std::fs::write(&token_file, token).unwrap();
    test_config(
        json!({"home_assistant": {"connections": {"home_assistant": {
        "type": "home_assistant", "base_url": server.uri(),
        "token_file": token_file.display().to_string()}}}}),
    )
}

fn speech() -> HaSpeech {
    HaSpeech {
        connection: "home_assistant".into(),
    }
}

fn stt() -> SttRoute {
    SttRoute {
        provider: "ha".into(),
        model: "stt.faster_whisper".into(),
        language: Some("ru".into()),
        timeout_ms: 2_000,
    }
}

fn tts(model: &str) -> TtsRoute {
    TtsRoute {
        name: "ha".into(),
        provider: "ha".into(),
        model: model.into(),
        voice: "irina".into(),
        language: Some("ru".into()),
        pcm_rate: 0,
        timeout_ms: 2_000,
        speed: None,
        instructions: None,
        prefix: None,
    }
}

#[tokio::test]
async fn stt_posts_raw_pcm_with_speech_headers() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/stt/stt.faster_whisper"))
        .and(header("authorization", "Bearer t0k"))
        .and(header(
            "x-speech-content",
            "format=wav; codec=pcm; sample_rate=16000; bit_rate=16; channel=1; language=ru",
        ))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"result": "success", "text": " Привет "})),
        )
        .expect(1)
        .mount(&server)
        .await;
    let config = config(&server, "t0k\n");
    let ctx = Ctx {
        http: &test_client(),
        config: &config,
    };
    let text = transcribe(ctx, &speech(), &stt(), &[1, 2, 3])
        .await
        .unwrap();
    assert_eq!(text, "Привет");
    let got = &server.received_requests().await.unwrap()[0];
    assert_eq!(got.body, [1, 0, 2, 0, 3, 0]);
}

#[tokio::test]
async fn stt_failure_is_an_error() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"result": "error"})))
        .mount(&server)
        .await;
    let config = config(&server, "t0k");
    let ctx = Ctx {
        http: &test_client(),
        config: &config,
    };
    let err = transcribe(ctx, &speech(), &stt(), &[1]).await.unwrap_err();
    assert!(matches!(err, ProviderError::BadResponse(_)), "{err:?}");
}

#[tokio::test]
async fn tts_gets_a_url_and_fetches_wav_from_the_same_host() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/tts_get_url"))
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
    Mock::given(method("GET"))
        .and(path("/api/tts_proxy/abc.wav"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(wav(&[5, -5], 22_050)))
        .mount(&server)
        .await;
    let config = config(&server, "t0k");
    let ctx = Ctx {
        http: &test_client(),
        config: &config,
    };
    let said = speak(ctx, &speech(), &tts("tts.piper"), "Привет")
        .await
        .unwrap();
    assert_eq!((said.pcm, said.rate), (vec![5, -5], 22_050));
}

#[tokio::test]
async fn legacy_engines_go_by_platform_and_mp3_is_refused() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(body_partial_json(json!({"platform": "google_translate"})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"path": "/a.mp3"})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"ID3\x03".to_vec()))
        .mount(&server)
        .await;
    let config = config(&server, "t0k");
    let ctx = Ctx {
        http: &test_client(),
        config: &config,
    };
    let err = speak(ctx, &speech(), &tts("google_translate"), "x")
        .await
        .unwrap_err();
    assert!(err.to_string().contains("WAV"), "{err}");
}

#[tokio::test]
async fn a_missing_token_or_connection_fails_before_any_request() {
    let server = MockServer::start().await;
    let config = config(&server, " ");
    let ctx = Ctx {
        http: &test_client(),
        config: &config,
    };
    let err = probe(ctx, &speech()).await.unwrap_err();
    assert!(err.to_string().contains("token"), "{err}");
    let other = HaSpeech {
        connection: "nope".into(),
    };
    assert!(probe(ctx, &other).await.is_err());
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn entities_and_probe() {
    let server = MockServer::start().await;
    Mock::given(path("/api/"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"message": "API running."})))
        .mount(&server)
        .await;
    Mock::given(path("/api/states"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {"entity_id": "stt.faster_whisper", "attributes": {"friendly_name": "Whisper"}},
            {"entity_id": "tts.piper", "attributes": {}},
            {"entity_id": "light.kitchen", "attributes": {}},
        ])))
        .mount(&server)
        .await;
    let config = config(&server, "t0k");
    let ctx = Ctx {
        http: &test_client(),
        config: &config,
    };
    assert_eq!(probe(ctx, &speech()).await.unwrap(), "API running.");
    let (stt, tts) = entities(ctx, &speech()).await.unwrap();
    assert_eq!(
        (stt[0].id.as_str(), stt[0].name.as_str()),
        ("stt.faster_whisper", "Whisper")
    );
    assert_eq!((tts.len(), tts[0].name.as_str()), (1, "tts.piper"));
}
