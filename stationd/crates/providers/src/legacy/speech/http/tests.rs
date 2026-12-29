use serde_json::json;
use wiremock::matchers::{body_partial_json, header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;
use crate::legacy::config::Connections;
use crate::legacy::speech::{Fixed, test_client, test_connections};
use stationd_helpers::legacy::convert::AudioFormat;

const TEST_CLIP: &[u8] = include_bytes!("../../../../../assistant/src/check.ogg");

fn config(server: &MockServer, allow_private: bool) -> Fixed {
    let config = test_connections(
        json!({}),
        json!({"api": {"base_url": format!("{}/v1", server.uri()),
        "allow_private": allow_private,
        "auth": {"header": "Authorization", "scheme": "Bearer"}}}),
    );
    std::fs::write(config.key_file("api"), "s3cret\n").unwrap();
    config
}

fn provider(spec: Value) -> HttpSpeech {
    let mut value = json!({"connection": "api"});
    value
        .as_object_mut()
        .unwrap()
        .extend(spec.as_object().unwrap().clone());
    serde_json::from_value(value).unwrap()
}

fn stt() -> SttRoute {
    SttRoute {
        provider: "h".into(),
        model: "large-v3".into(),
        language: Some("ru".into()),
        timeout_ms: 2_000,
    }
}

fn tts() -> TtsRoute {
    TtsRoute {
        name: "h".into(),
        provider: "h".into(),
        model: "xtts".into(),
        voice: "baya".into(),
        language: Some("ru".into()),
        pcm_rate: 8_000,
        timeout_ms: 2_000,
        speed: None,
        instructions: None,
        prefix: None,
    }
}

#[tokio::test]
async fn stt_uploads_wav_in_a_form_with_the_secret() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/asr"))
        .and(query_param("language", "ru"))
        .and(header("authorization", "Bearer s3cret"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"result": {"text": " да "}})))
        .expect(1)
        .mount(&server)
        .await;
    let config = config(&server, true);
    let ctx = Ctx {
        http: &test_client(),
        connections: &config,
    };
    let p = provider(
        json!({"stt": {"url": "/asr?language={lang}", "file_field": "audio_file",
        "fields": {"model": "{model}"}, "transcript": "/result/text"}}),
    );
    assert_eq!(transcribe(ctx, &p, &stt(), TEST_CLIP).await.unwrap(), "да");
    let body = &server.received_requests().await.unwrap()[0].body;
    let has = |part: &[u8]| body.windows(part.len()).any(|w| w == part);
    assert!(has(b"name=\"audio_file\"; filename=\"audio.wav\""));
    assert!(has(b"large-v3") && has(b"RIFF"));
}

#[tokio::test]
async fn stt_raw_upload_and_plain_text_answer() {
    let server = MockServer::start().await;
    Mock::given(method("PUT"))
        .and(path("/v1/raw"))
        .and(header("content-type", "audio/ogg"))
        .respond_with(ResponseTemplate::new(200).set_body_string("привет\n"))
        .expect(1)
        .mount(&server)
        .await;
    let config = config(&server, true);
    let ctx = Ctx {
        http: &test_client(),
        connections: &config,
    };
    let p = provider(
        json!({"stt": {"method": "PUT", "url": "raw", "upload": "raw",
        "audio": "ogg_opus", "transcript": ""}}),
    );
    assert_eq!(
        transcribe(ctx, &p, &stt(), TEST_CLIP).await.unwrap(),
        "привет"
    );
    let got = &server.received_requests().await.unwrap()[0];
    assert_eq!(got.body, TEST_CLIP);
}

#[tokio::test]
async fn tts_fills_the_body_and_decodes_raw_pcm() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/tts"))
        .and(body_partial_json(
            json!({"input": "Скажи \"да\"", "speaker": "baya", "lang": "ru"}),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![2, 0, 254, 255]))
        .mount(&server)
        .await;
    let config = config(&server, true);
    let ctx = Ctx {
        http: &test_client(),
        connections: &config,
    };
    let p = provider(json!({"tts": {"url": "/tts", "format": "pcm",
        "body": {"input": "{text}", "speaker": "{voice}", "lang": "{lang}", "n": 1}}}));
    let said = speak(ctx, &p, &tts(), "Скажи \"да\"").await.unwrap();
    assert_eq!((said.pcm, said.rate), (vec![2, -2], 8_000));
}

#[tokio::test]
async fn tts_base64_in_json() {
    let server = MockServer::start().await;
    let audio = base64::engine::general_purpose::STANDARD.encode(wav(&[9, 9], 24_000));
    Mock::given(method("GET"))
        .and(path("/v1/say"))
        .and(query_param("text", "a b&c"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"audio": {"data": audio}})))
        .mount(&server)
        .await;
    let config = config(&server, true);
    let ctx = Ctx {
        http: &test_client(),
        connections: &config,
    };
    let p = provider(json!({"tts": {"method": "GET", "url": "/say?text={text}",
        "response": "base64", "pointer": "/audio/data"}}));
    let said = speak(ctx, &p, &tts(), "a b&c").await.unwrap();
    assert_eq!((said.pcm, said.rate), (vec![9, 9], 24_000));
}

#[tokio::test]
async fn tts_url_answer_is_fetched_on_the_same_host() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/tts"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"file": "/files/1.wav"})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/files/1.wav"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(wav(&[3], 16_000)))
        .mount(&server)
        .await;
    let config = config(&server, true);
    let ctx = Ctx {
        http: &test_client(),
        connections: &config,
    };
    let p = provider(json!({"tts": {"url": "/tts", "response": "url", "pointer": "/file"}}));
    assert_eq!(speak(ctx, &p, &tts(), "x").await.unwrap().pcm, [3]);
}

#[tokio::test]
async fn hosts_private_networks_and_size_are_enforced() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![0; 64]))
        .mount(&server)
        .await;
    let ctx_config = config(&server, true);
    let ctx = Ctx {
        http: &test_client(),
        connections: &ctx_config,
    };
    let elsewhere = provider(json!({"tts": {"url": "https://evil.example/tts"}}));
    let err = speak(ctx, &elsewhere, &tts(), "x").await.unwrap_err();
    assert!(err.to_string().contains("not allowed"), "{err}");
    let small = provider(json!({"tts": {"url": "/tts", "format": "pcm", "max_bytes": 10}}));
    let err = speak(ctx, &small, &tts(), "x").await.unwrap_err();
    assert!(err.to_string().contains("larger"), "{err}");

    let public_only = config(&server, false);
    let ctx = Ctx {
        http: &test_client(),
        connections: &public_only,
    };
    let p = provider(json!({"tts": {"url": "/tts", "format": "pcm"}}));
    let err = speak(ctx, &p, &tts(), "x").await.unwrap_err();
    assert!(err.to_string().contains("private network"), "{err}");
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}

#[tokio::test]
async fn errors_keep_status_and_hide_the_secret() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(401).set_body_string("bad key s3cret"))
        .mount(&server)
        .await;
    let config = config(&server, true);
    let ctx = Ctx {
        http: &test_client(),
        connections: &config,
    };
    let p = provider(json!({"stt": {"url": "/asr"}}));
    let err = transcribe(ctx, &p, &stt(), TEST_CLIP).await.unwrap_err();
    let ProviderError::Status { status, body } = err else {
        panic!("{err:?}")
    };
    assert_eq!(status, 401);
    assert!(!body.contains("s3cret"), "{body}");
}

#[test]
fn placeholders_are_checked() {
    let params = Params {
        text: "a/b c",
        voice: "",
        lang: "ru",
        model: "",
    };
    assert_eq!(
        params.fill("/x/{text}", url_encode).unwrap(),
        "/x/a%2Fb%20c"
    );
    assert!(params.fill("{nope}", str::to_owned).is_err());
    assert_eq!(AudioFormat::default(), AudioFormat::Wav);
}
