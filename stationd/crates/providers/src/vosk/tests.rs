use std::sync::Arc;

use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio_tungstenite::accept_async;

use super::*;

/// A server that gives `answers` after the end of each phrase and closes.
/// Tells the samples of every phrase it got.
pub(crate) async fn server(
    answers: &'static [&'static str],
) -> (u16, mpsc::UnboundedReceiver<Vec<usize>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tell, told) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let mut ws = accept_async(stream).await.unwrap();
            let mut frames = Vec::new();
            while let Some(Ok(message)) = ws.next().await {
                match message {
                    Message::Binary(pcm) => {
                        frames.push(pcm.len() / 2);
                        let partial = Message::text(r#"{"partial": "при"}"#);
                        ws.send(partial).await.unwrap();
                    }
                    Message::Text(t) if t.as_str().contains("eof") => {
                        for answer in answers {
                            ws.send(Message::text(*answer)).await.unwrap();
                        }
                        let _ = ws.close(None).await;
                    }
                    Message::Text(t) => assert!(t.as_str().contains("16000")),
                    _ => {}
                }
            }
            let _ = tell.send(frames);
        }
    });
    (port, told)
}

fn url(port: u16) -> String {
    format!("ws://127.0.0.1:{port}")
}

#[tokio::test]
async fn final_texts_are_joined_and_partial_ones_ignored() {
    let (port, mut told) = server(&[
        r#"{"result": [], "text": "привет"}"#,
        "garbage",
        r#"{"text": ""}"#,
        r#"{"text": " мир ", "score": -1.35}"#,
    ])
    .await;
    let heard = transcribe(&url(port), &[1; 5_000]).await.unwrap();
    assert_eq!(
        (heard.text.as_str(), heard.score),
        ("привет мир", Some(-1.35))
    );
    assert_eq!(told.recv().await.unwrap(), [3_200, 1_800]);
}

#[tokio::test]
async fn speech_goes_out_while_it_is_said() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tx, audio) = mpsc::unbounded_channel();
    let live = tokio::spawn(async move { live(&url(port), audio).await });
    let (stream, _) = listener.accept().await.unwrap();
    let mut ws = accept_async(stream).await.unwrap();
    tx.send(Arc::from([1i16; 512])).unwrap();
    let mut next = async || ws.next().await.unwrap().unwrap();
    assert!(next().await.is_text());
    assert_eq!(next().await.len(), 1_024, "before the phrase ended");
    drop(tx);
    assert!(next().await.to_text().unwrap().contains("eof"));
    drop(ws);
    assert!(live.await.unwrap().is_err(), "cut off without a result");
}

#[tokio::test]
async fn a_probe_needs_a_server() {
    let (port, _told) = server(&[]).await;
    assert_eq!(probe(&url(port)).await, Ok(()));
    let nobody = probe("ws://127.0.0.1:1").await;
    assert!(matches!(nobody, Err(ProviderError::Transport(_))));
}
