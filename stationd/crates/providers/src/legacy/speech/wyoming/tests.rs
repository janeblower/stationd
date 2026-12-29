use std::time::Duration;

use super::*;
use stationd_helpers::legacy::http::Deadlines;

fn stt() -> SttRoute {
    SttRoute {
        provider: "w".into(),
        model: "tiny".into(),
        language: Some("ru".into()),
        timeout_ms: 2_000,
    }
}

fn tts(voice: &str) -> TtsRoute {
    TtsRoute {
        name: "w".into(),
        provider: "w".into(),
        model: String::new(),
        voice: voice.into(),
        language: Some("ru".into()),
        pcm_rate: 0,
        timeout_ms: 2_000,
        speed: None,
        instructions: None,
        prefix: None,
    }
}

fn soon() -> Instant {
    Instant::now() + Duration::from_secs(2)
}

#[tokio::test]
async fn events_roundtrip_with_inline_and_separate_data() {
    let (mut a, b) = tokio::io::duplex(1 << 16);
    write_event(&mut a, "audio-chunk", json!({"rate": 16000}), &[1, 2, 3])
        .await
        .unwrap();
    a.write_all(b"{\"type\":\"x\",\"data\":{\"a\":1},\"data_length\":7}\n{\"b\":2}")
        .await
        .unwrap();
    drop(a);
    let mut b = BufReader::new(b);
    let first = read_event(&mut b).await.unwrap();
    assert_eq!(first.kind, "audio-chunk");
    assert_eq!(first.data["rate"], 16000);
    assert_eq!(first.payload, [1, 2, 3]);
    let second = read_event(&mut b).await.unwrap();
    assert_eq!(
        (second.data["a"].clone(), second.data["b"].clone()),
        (json!(1), json!(2))
    );
    assert!(matches!(
        read_event(&mut b).await,
        Err(ProviderError::Transport(_))
    ));
}

#[tokio::test]
async fn oversized_payload_is_refused() {
    let (mut a, b) = tokio::io::duplex(1 << 10);
    let header = format!(
        "{{\"type\":\"x\",\"payload_length\":{}}}\n",
        MAX_AUDIO_BYTES + 1
    );
    a.write_all(header.as_bytes()).await.unwrap();
    let err = read_event(&mut BufReader::new(b)).await.unwrap_err();
    assert!(matches!(err, ProviderError::BadResponse(_)), "{err:?}");
}

#[tokio::test]
async fn transcribes_in_chunks_with_language_and_model() {
    let (address, mut seen) = fake::serve().await;
    let pcm = vec![7i16; 4_000];
    let text = transcribe(&address, &stt(), &pcm, soon()).await.unwrap();
    assert_eq!(text, "4000 samples");
    let ask = seen.recv().await.unwrap();
    assert_eq!(ask.kind, "transcribe");
    assert_eq!(
        (ask.data["language"].clone(), ask.data["name"].clone()),
        (json!("ru"), json!("tiny"))
    );
    let start = seen.recv().await.unwrap();
    assert_eq!(start.data["rate"], 16_000);
    let chunks = std::iter::from_fn(|| seen.try_recv().ok())
        .filter(|e| e.kind == "audio-chunk")
        .count();
    assert_eq!(chunks, 3);
}

#[tokio::test]
async fn speaks_mono_from_stereo_chunks() {
    let (address, mut seen) = fake::serve().await;
    let mut deadlines = Deadlines::new(2_000);
    let mut got = Vec::new();
    let rate = speak(
        &address,
        &tts("ru_RU-irina#2"),
        "Привет",
        &mut deadlines,
        |pcm, rate| {
            got.push((pcm.to_vec(), rate));
        },
    )
    .await
    .unwrap();
    assert_eq!(rate, 22_050);
    assert_eq!(got, [(vec![200, -200], 22_050), (vec![200, -200], 22_050)]);
    let ask = seen.recv().await.unwrap();
    assert_eq!(
        ask.data["voice"],
        json!({"name": "ru_RU-irina", "language": "ru", "speaker": "2"})
    );
}

#[tokio::test]
async fn an_empty_voice_is_picked_by_language() {
    let (address, mut seen) = fake::serve().await;
    let mut deadlines = Deadlines::new(2_000);
    speak(&address, &tts(""), "Привет", &mut deadlines, |_, _| {})
        .await
        .unwrap();
    assert_eq!(seen.recv().await.unwrap().kind, "describe");
    let ask = seen.recv().await.unwrap();
    assert_eq!(ask.data["voice"]["name"], "ru_RU-irina");
}

#[tokio::test]
async fn server_errors_and_dead_servers_fail_the_route() {
    let (address, _seen) = fake::serve().await;
    let mut deadlines = Deadlines::new(2_000);
    let err = speak(&address, &tts("x"), "fail", &mut deadlines, |_, _| {})
        .await
        .unwrap_err();
    assert_eq!(err, ProviderError::BadResponse("no voice".into()));
    let dead = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gone = dead.local_addr().unwrap().to_string();
    drop(dead);
    // Windows retries a refused connection until the deadline.
    let err = transcribe(&gone, &stt(), &[0; 10], soon())
        .await
        .unwrap_err();
    assert!(
        matches!(err, ProviderError::Transport(_) | ProviderError::Timeout),
        "{err:?}"
    );
}

#[tokio::test]
async fn a_silent_server_times_out() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap().to_string();
    tokio::spawn(async move {
        let kept = listener.accept().await;
        tokio::time::sleep(Duration::from_secs(5)).await;
        drop(kept);
    });
    let by = Instant::now() + Duration::from_millis(100);
    assert_eq!(
        transcribe(&address, &stt(), &[0; 10], by).await,
        Err(ProviderError::Timeout)
    );
}

#[tokio::test]
async fn describe_reads_the_info() {
    let (address, _seen) = fake::serve().await;
    let info = describe(&address, soon()).await.unwrap();
    assert_eq!(
        crate::legacy::speech::summary(&info),
        "asr: faster-whisper (1 models) · tts: piper (2 voices)"
    );
}
