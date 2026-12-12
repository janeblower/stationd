use futures_util::{SinkExt, StreamExt};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio_tungstenite::accept_async;

use super::*;

/// Serves one connection: records what came in, and answers each binary
/// frame and the end marker with `reply(index, message)`.
async fn server(
    reply: fn(usize, &Message) -> Vec<String>,
) -> (WebsocketProvider, mpsc::UnboundedReceiver<Message>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}", listener.local_addr().unwrap());
    let (seen_tx, seen) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut ws = accept_async(stream).await.unwrap();
        let mut index = 0;
        while let Some(Ok(message)) = ws.next().await {
            if message.is_close() {
                break;
            }
            for answer in reply(index, &message) {
                if answer == "<close>" {
                    let _ = ws.close(None).await;
                } else {
                    let _ = ws.send(Message::text(answer)).await;
                }
            }
            index += 1;
            let _ = seen_tx.send(message);
        }
    });
    let provider = WebsocketProvider {
        url,
        protocol: WsProtocol::Vosk,
        sample_rate: 16_000,
        check_url: None,
    };
    (provider, seen)
}

/// The rest of what the server got, once it has hung up.
async fn all(seen: &mut mpsc::UnboundedReceiver<Message>) -> Vec<Message> {
    let mut out = Vec::new();
    while let Some(m) = seen.recv().await {
        out.push(m);
    }
    out
}

#[tokio::test]
async fn vosk_finals_are_joined_and_partials_ignored() {
    let (p, mut seen) = server(|_, m| match m {
        Message::Binary(_) => vec![r#"{"partial": "при"}"#.into()],
        Message::Text(t) if t.as_str().contains("eof") => vec![
            r#"{"result": [], "text": "привет"}"#.into(),
            r#"{"text": "мир"}"#.into(),
            "<close>".into(),
        ],
        _ => vec![],
    })
    .await;
    let pcm = vec![1i16; 5_000];
    assert_eq!(transcribe(&p, &pcm).await.unwrap(), "привет мир");
    let config = seen.recv().await.unwrap();
    assert_eq!(
        config.to_text().unwrap(),
        r#"{"config":{"sample_rate":16000}}"#
    );
    let frames = all(&mut seen).await;
    assert_eq!(frames.len(), 3, "two audio frames and eof");
    assert_eq!(frames[0].len(), FRAME_SAMPLES * 2);
}

#[tokio::test]
async fn live_speech_goes_out_as_it_is_said() {
    let (p, mut seen) = server(|_, m| match m {
        Message::Text(t) if t.as_str().contains("eof") => {
            vec![
                r#"{"text": "стоп", "score": -1.35}"#.into(),
                "<close>".into(),
            ]
        }
        _ => vec![],
    })
    .await;
    let (audio, heard) = mpsc::unbounded_channel();
    let live = tokio::spawn(async move { transcribe_live(&p, heard).await });
    audio.send(Arc::from(vec![1i16; 512])).unwrap();
    let config = seen.recv().await.unwrap();
    assert!(config.to_text().unwrap().contains("16000"));
    assert_eq!(
        seen.recv().await.unwrap().len(),
        1_024,
        "sent before the end"
    );
    audio.send(Arc::from(vec![2i16; 512])).unwrap();
    drop(audio);
    let heard = live.await.unwrap().unwrap();
    assert_eq!((heard.text.as_str(), heard.score), ("стоп", Some(-1.35)));
    let rest = all(&mut seen).await;
    assert_eq!(rest.len(), 2, "the second block and eof");
}

#[test]
fn only_streaming_protocols_at_the_rate_stream() {
    let p = |protocol, sample_rate| WebsocketProvider {
        url: String::new(),
        protocol,
        sample_rate,
        check_url: None,
    };
    assert!(streams(&p(WsProtocol::Vosk, 16_000), 16_000));
    assert!(streams(&p(WsProtocol::Sherpa, 16_000), 16_000));
    assert!(!streams(&p(WsProtocol::SherpaOffline, 16_000), 16_000));
    assert!(!streams(&p(WsProtocol::Vosk, 8_000), 16_000));
}

#[tokio::test]
async fn sherpa_keeps_the_last_text_of_each_segment() {
    let (mut p, mut seen) = server(|i, m| match m {
        Message::Binary(_) => vec![format!(r#"{{"text": "раз{i}", "segment": 0}}"#)],
        Message::Text(t) if t.as_str() == "Done" => vec![
            r#"{"text": "раз два", "segment": 0, "is_final": true}"#.into(),
            r#"{"text": "три", "segment": 1}"#.into(),
            "<close>".into(),
        ],
        _ => vec![],
    })
    .await;
    p.protocol = WsProtocol::Sherpa;
    assert_eq!(transcribe(&p, &[16_384; 10]).await.unwrap(), "раз два три");
    let Message::Binary(frame) = seen.recv().await.unwrap() else {
        panic!("audio first")
    };
    assert_eq!(f32::from_le_bytes(frame[..4].try_into().unwrap()), 0.5);
}

#[tokio::test]
async fn sherpa_offline_sends_a_header_and_reads_one_result() {
    let (mut p, mut seen) = server(|_, m| match m {
        Message::Binary(b) if b.len() < OFFLINE_PIECE => vec![r#"{"text": "проверка"}"#.into()],
        _ => vec![],
    })
    .await;
    p.protocol = WsProtocol::SherpaOffline;
    let pcm = vec![0i16; 3_000];
    assert_eq!(transcribe(&p, &pcm).await.unwrap(), "проверка");
    let Message::Binary(first) = seen.recv().await.unwrap() else {
        panic!("header first")
    };
    assert_eq!(u32::from_le_bytes(first[..4].try_into().unwrap()), 16_000);
    assert_eq!(u32::from_le_bytes(first[4..8].try_into().unwrap()), 12_000);
    let rest = all(&mut seen).await;
    assert!(
        rest.iter().any(|m| m.to_text().ok() == Some("Done")),
        "{rest:?}"
    );
}

#[test]
fn plain_text_results_count_as_final() {
    let mut t = Transcript::default();
    t.add(" ответ ");
    t.add(r#"{"partial": "x"}"#);
    t.add(r#""ещё""#);
    assert_eq!(t.text().text, "ответ ещё");
}

#[tokio::test]
async fn probe_needs_a_server() {
    let (p, _) = server(|_, _| vec![]).await;
    assert!(probe(&p).await.is_ok());
    let p = WebsocketProvider {
        url: "ws://127.0.0.1:9".into(),
        ..p
    };
    assert!(matches!(probe(&p).await, Err(ProviderError::Transport(_))));
}

#[tokio::test]
async fn the_wake_check_falls_back_to_the_phrase_server() {
    let (mut p, mut seen) = server(|_, m| match m {
        Message::Text(t) if t.as_str().contains("eof") => {
            vec![r#"{"text": "алиса"}"#.into(), "<close>".into()]
        }
        _ => Vec::new(),
    })
    .await;
    p.check_url = Some("ws://127.0.0.1:1".into());
    let (tx, audio) = mpsc::unbounded_channel();
    for _ in 0..3 {
        tx.send(Arc::from(vec![7i16; 1600])).unwrap();
    }
    drop(tx);
    let heard = transcribe_check(&p, audio, std::time::Duration::from_secs(2))
        .await
        .unwrap();
    assert_eq!(heard.text, "алиса");
    let sent: usize = all(&mut seen)
        .await
        .iter()
        .filter(|m| m.is_binary())
        .map(|m| m.len())
        .sum();
    assert_eq!(sent, 3 * 1600 * 2, "the whole clip, again");
}
