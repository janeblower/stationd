use std::time::Duration;

use serde_json::Value;
use tokio::sync::mpsc;
use wiremock::{MockServer, ResponseTemplate};

use super::*;
use crate::api::tests::{answering, api};

fn hearing(route: Value) -> HearingRoute {
    serde_json::from_value(route).unwrap()
}

async fn heard(
    id: &str,
    route: Value,
    hint: Option<&str>,
    text: &str,
) -> (String, Result<Transcript, ProviderError>) {
    let answer = json!({"text": text, "usage": {"input_tokens": 41}});
    let server = answering(ResponseTemplate::new(200).set_body_json(answer)).await;
    let api = api(id, &server);
    let heard = transcribe(&api, &hearing(route), &[0; 1_600], hint).await;
    let sent = &server.received_requests().await.unwrap()[0];
    assert_eq!(sent.url.path(), "/audio/transcriptions");
    (String::from_utf8_lossy(&sent.body).into_owned(), heard)
}

#[tokio::test]
async fn a_phrase_goes_as_ogg_with_a_hint_or_a_russian_prompt() {
    let route = json!({"provider": "p", "model": "gpt-4o-transcribe"});
    let (sent, text) = heard("openrouter", route.clone(), None, "Который час?").await;
    assert_eq!(text.unwrap().text, "Который час?");
    for part in [
        "OggS",
        "gpt-4o-transcribe",
        "name=\"language\"",
        RUSSIAN_PROMPT,
    ] {
        assert!(sent.contains(part), "{part}");
    }
    let hint = "включи кино группа крови";
    let (sent, _) = heard("openrouter", route, Some(hint), "да").await;
    assert!(sent.contains(hint) && !sent.contains(RUSSIAN_PROMPT));

    let english = json!({"provider": "p", "language": "en"});
    let (sent, _) = heard("openai-compatible", english, None, "yes").await;
    assert!(!sent.contains("name=\"prompt\"") && !sent.contains("name=\"model\""));
    let mistral = json!({"provider": "p", "model": "voxtral-mini-transcribe-3"});
    let (sent, _) = heard("mistral", mistral, Some(hint), "да").await;
    assert!(
        !sent.contains("name=\"prompt\""),
        "a field it does not know"
    );
    let successor = json!({"provider": "p", "model": "gpt-transcribe"});
    let (sent, _) = heard("openai", successor, None, "да").await;
    assert!(sent.contains("name=\"languages[]\"") && !sent.contains("name=\"language\""));
}

#[tokio::test]
async fn a_prompt_written_back_is_silence() {
    let route = json!({"provider": "p", "model": "m"});
    let echo = "команда умной колонке на русском языке";
    let (_, text) = heard("openrouter", route.clone(), None, echo).await;
    assert_eq!(text, Err(ProviderError::NoSpeech));
    let (_, text) = heard("openrouter", route, Some(RUSSIAN_PROMPT), echo).await;
    assert!(text.is_ok(), "that was said");
}

async fn said(server: &MockServer, route: Value, whisper: bool) -> Result<Vec<Pcm>, ProviderError> {
    let route: VoiceRoute = serde_json::from_value(route).unwrap();
    let (out, mut sound) = mpsc::unbounded_channel();
    let limits = Deadlines::new(Duration::from_millis(500), Duration::from_secs(5));
    let api = api("openrouter", server);
    speak(&api, &route, "Привет", whisper, limits, &out).await?;
    Ok(std::iter::from_fn(|| sound.try_recv().ok()).collect())
}

async fn rate(route: Value, kind: &str) -> u32 {
    let answer = ResponseTemplate::new(200).set_body_raw(vec![1, 0, 0xff, 0xff], kind);
    let sound = said(&answering(answer).await, route, false).await.unwrap();
    assert_eq!(sound[0].samples, [1, -1]);
    sound[0].rate
}

#[tokio::test]
async fn the_rate_is_told_or_set_or_known_or_usual() {
    let heygen = |rate: Option<u32>| json!({"provider": "p", "model": "heygen/heygen-voice-1:free", "rate": rate});
    assert_eq!(
        rate(heygen(Some(8_000)), "audio/pcm;rate=16000;channels=1").await,
        16_000
    );
    assert_eq!(rate(heygen(Some(8_000)), "audio/pcm").await, 8_000);
    assert_eq!(rate(heygen(None), "audio/pcm").await, 44_100);
    let other = json!({"provider": "p", "model": "tts-1"});
    assert_eq!(rate(other, "application/octet-stream").await, VOICE_RATE);
}

#[tokio::test]
async fn only_what_is_set_goes_out_and_a_whisper_is_asked_for() {
    let answer = ResponseTemplate::new(200).set_body_bytes([0, 0]);
    let server = answering(answer).await;
    let sent = async |n: usize| -> Value {
        server.received_requests().await.unwrap()[n]
            .body_json()
            .unwrap()
    };
    let plain = json!({"provider": "p", "model": "m", "voice": "v"});
    said(&server, plain, true).await.unwrap();
    let expected = json!({"model": "m", "voice": "v", "input": "Привет", "response_format": "pcm"});
    assert_eq!(sent(0).await, expected);
    let manner = json!({"provider": "p", "instructions": "Тепло.", "speed": 1.5});
    said(&server, manner, true).await.unwrap();
    let request = sent(1).await;
    assert_eq!(request["instructions"], "Тепло. Говори шёпотом.");
    assert_eq!(request["speed"], 1.5);
}

#[tokio::test]
async fn a_wav_is_played_and_what_is_no_audio_refused() {
    let route = json!({"provider": "p"});
    let answer =
        |body: Vec<u8>, kind: &str| answering(ResponseTemplate::new(200).set_body_raw(body, kind));
    let server = answer(wav::write(&[5, -5], 22_050), "audio/wav").await;
    let sound = said(&server, route.clone(), false).await.unwrap();
    assert_eq!(
        (sound[0].rate, &sound[0].samples[..]),
        (22_050, &[5, -5][..])
    );

    let error = br#"{"error": {"code": 402, "message": "add credits"}}"#;
    let server = answer(error.to_vec(), "application/json").await;
    let sound = said(&server, route.clone(), false).await;
    assert_eq!(sound.unwrap_err(), ProviderError::NoCredits);
    for (body, kind) in [
        (vec![1, 2], "audio/mpeg"),
        (vec![1, 2], "audio/ogg; codecs=opus"),
        (b"<html>".to_vec(), "text/html"),
        (vec![], "audio/pcm"),
    ] {
        let sound = said(&answer(body, kind).await, route.clone(), false).await;
        assert!(
            matches!(sound, Err(ProviderError::BadResponse(_))),
            "{kind}"
        );
    }
}

#[tokio::test]
async fn a_slow_voice_times_out() {
    let late = Duration::from_secs(5);
    let server = answering(ResponseTemplate::new(200).set_delay(late)).await;
    let sound = said(&server, json!({"provider": "p"}), false).await;
    assert_eq!(sound.unwrap_err(), ProviderError::Timeout);
}

#[tokio::test]
async fn an_odd_byte_waits_for_its_other_half() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut api = api("openrouter", &MockServer::start().await);
    api.base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let _ = stream.read(&mut [0; 4096]).await;
        stream.write_all(b"HTTP/1.1 200 OK\r\n\r\n").await.unwrap();
        for piece in [&[1][..], &[0, 2, 0, 3], &[0]] {
            stream.write_all(piece).await.unwrap();
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    });
    let route: VoiceRoute = serde_json::from_value(json!({"provider": "p"})).unwrap();
    let (out, mut sound) = mpsc::unbounded_channel();
    let limits = Deadlines::new(Duration::from_secs(2), Duration::from_secs(5));
    speak(&api, &route, "x", false, limits, &out).await.unwrap();
    let pieces = std::iter::from_fn(|| sound.try_recv().ok());
    let samples: Vec<i16> = pieces.flat_map(|p| p.samples).collect();
    assert_eq!(samples, [1, 2, 3]);
}
