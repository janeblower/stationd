use std::time::Duration;

use tokio::net::TcpListener;
use tokio::sync::mpsc;

use super::*;

/// Tells every event it gets; hears by counting samples and speaks a tone in
/// two pieces.
async fn serve() -> (String, mpsc::UnboundedReceiver<Event>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let (tell, told) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let mut conn = BufReader::new(stream);
            let mut samples = 0;
            while let Ok(event) = read(&mut conn).await {
                let _ = tell.send(event.clone());
                samples += event.payload.len() / 2;
                answer(&mut conn, &event, samples).await;
            }
        }
    });
    (address, told)
}

async fn answer(conn: &mut Conn, event: &Event, samples: usize) {
    let (kind, data) = match event.kind.as_str() {
        "describe" => {
            let info = json!({
                "asr": [{"name": "whisper", "models": [{"name": "tiny", "description": "Tiny"}]}],
                "tts": [{"name": "piper", "voices": [
                    {"name": "en_US-amy", "languages": ["en_US"]},
                    {"name": "ru_RU-old", "languages": ["ru_RU"], "installed": false},
                    {"name": "ru_RU-irina", "languages": ["ru_RU"]},
                ]}],
            });
            ("info", info)
        }
        "audio-stop" => ("transcript", json!({"text": format!("{samples} samples")})),
        "synthesize" if event.text() == "fail" => ("error", json!({"text": "no voice"})),
        "synthesize" => return tone(conn).await,
        _ => return,
    };
    write(conn, kind, data, &[]).await.unwrap();
}

/// Stereo, the second piece with its data after the header as newer servers
/// send it.
async fn tone(conn: &mut Conn) {
    let format = json!({"rate": 22_050, "width": 2, "channels": 2});
    let stereo: Vec<u8> = pcm_bytes(&[100, 300, -100, -300]).collect();
    let start = write(conn, "audio-start", format.clone(), &[]).await;
    start.unwrap();
    let chunk = write(conn, "audio-chunk", format.clone(), &stereo).await;
    chunk.unwrap();
    let data = format.to_string();
    let header = json!({"type": "audio-chunk", "data_length": data.len(),
                        "payload_length": stereo.len()});
    let mut raw = format!("{header}\n{data}").into_bytes();
    raw.extend_from_slice(&stereo);
    conn.write_all(&raw).await.unwrap();
    let stop = write(conn, "audio-stop", json!({}), &[]).await;
    stop.unwrap();
}

fn hearing() -> HearingRoute {
    serde_json::from_value(json!({"provider": "w", "model": "tiny"})).unwrap()
}

fn limits() -> Deadlines {
    Deadlines::new(Duration::from_secs(2), Duration::from_secs(5))
}

async fn said(
    address: &str,
    voice: Value,
    text: &str,
) -> Result<Vec<(u32, Vec<i16>)>, ProviderError> {
    let route = json!({"provider": "w", "voice": voice, "language": "ru"});
    let route = serde_json::from_value(route).unwrap();
    let (out, mut heard) = mpsc::unbounded_channel();
    speak(address, &route, text, limits(), &out).await?;
    Ok(std::iter::from_fn(|| heard.try_recv().ok())
        .map(|pcm| (pcm.rate, pcm.samples))
        .collect())
}

#[tokio::test]
async fn data_may_be_in_the_header_and_after_it() {
    let (mut a, b) = tokio::io::duplex(1 << 16);
    let chunk = write(&mut a, "audio-chunk", json!({"rate": 16000}), &[1, 2]).await;
    chunk.unwrap();
    let split = b"{\"type\":\"x\",\"data\":{\"a\":1},\"data_length\":7}\n{\"b\":2}";
    a.write_all(split).await.unwrap();
    drop(a);
    let mut b = BufReader::new(b);
    let first = read(&mut b).await.unwrap();
    assert_eq!(
        (first.kind.as_str(), first.number("rate")),
        ("audio-chunk", Some(16_000))
    );
    assert_eq!(first.payload, [1, 2]);
    let second = read(&mut b).await.unwrap();
    assert_eq!((second.number("a"), second.number("b")), (Some(1), Some(2)));
    let end = read(&mut b).await;
    assert!(matches!(end, Err(ProviderError::Transport(_))));
}

#[tokio::test]
async fn a_huge_payload_is_refused_before_it_is_read() {
    let header = format!("{{\"type\":\"x\",\"payload_length\":{}}}\n", MAX_AUDIO + 1);
    let err = read(&mut header.as_bytes()).await.unwrap_err();
    assert!(matches!(err, ProviderError::BadResponse(_)), "{err:?}");
}

#[tokio::test]
async fn a_phrase_goes_in_chunks_with_its_language_and_model() {
    let (address, mut told) = serve().await;
    let heard = transcribe(&address, &hearing(), &[7; 4_000]).await;
    assert_eq!(heard.unwrap().text, "4000 samples");
    let ask = told.recv().await.unwrap();
    assert_eq!(json!(ask.data), json!({"language": "ru", "name": "tiny"}));
    let events = std::iter::from_fn(|| told.try_recv().ok());
    assert_eq!(events.filter(|e| e.kind == "audio-chunk").count(), 3);
}

#[tokio::test]
async fn speech_is_mono_and_the_voice_is_chosen_or_found_by_language() {
    let (address, mut told) = serve().await;
    let sound = said(&address, json!("ru_RU-irina#2"), "Привет").await;
    let piece = (22_050, vec![200, -200]);
    assert_eq!(sound.unwrap(), [piece.clone(), piece]);
    let ask = told.recv().await.unwrap();
    let voice = json!({"name": "ru_RU-irina", "language": "ru", "speaker": "2"});
    assert_eq!(ask.data["voice"], voice);

    said(&address, Value::Null, "Привет").await.unwrap();
    assert_eq!(told.recv().await.unwrap().kind, "describe");
    let ask = told.recv().await.unwrap();
    assert_eq!(ask.data["voice"]["name"], "ru_RU-irina");

    let refused = said(&address, json!("x"), "fail").await;
    assert_eq!(refused, Err(ProviderError::BadResponse("no voice".into())));
}

#[tokio::test]
async fn a_silent_server_times_out() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let route = serde_json::from_value(json!({"provider": "w", "voice": "x"})).unwrap();
    let (out, _heard) = mpsc::unbounded_channel();
    let soon = Deadlines::new(Duration::from_millis(100), Duration::from_secs(5));
    let silent = speak(&address, &route, "x", soon, &out).await;
    assert_eq!(silent, Err(ProviderError::Timeout));
}

#[tokio::test]
async fn the_server_lists_models_and_voices() {
    let (address, _told) = serve().await;
    let ears = list(&address, Stage::Hearing).await.unwrap();
    assert_eq!(
        (ears[0].id.as_str(), ears[0].name.as_str()),
        ("tiny", "Tiny")
    );
    let voices = list(&address, Stage::Voices).await.unwrap();
    assert_eq!(voices[0].voices, ["ru_RU-irina", "en_US-amy"]);
}
