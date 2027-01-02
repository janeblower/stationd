//! A file or a station over HTTP, for a decoder that reads on a thread.

use std::io::{self, Cursor, Read};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use reqwest::{Client, StatusCode, Url, Version, header};
use stationd_helpers::http;
use tokio::sync::mpsc;
use tokio::time::timeout;

/// googlevideo slows a whole-file GET to a trickle but serves ranges fast.
const RANGE: u64 = 1 << 20;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// Retries for transient TCP/CDN failures on seekable ranged transfers.
const MAX_RANGE_RETRIES: u32 = 2;
const RETRY_BASE: Duration = Duration::from_millis(300);

/// The bytes at `url` as they arrive; `endless` is set for a station.
pub(crate) async fn file(
    client: Client,
    url: Url,
    tx: mpsc::Sender<Vec<u8>>,
    endless: &AtomicBool,
) -> Result<()> {
    let mut at = 0;
    let mut total: Option<u64> = None;
    let mut retries = 0;
    loop {
        let from = at;
        match fetch_range(&client, &url, &tx, endless, &mut at, &mut total).await {
            Ok(true) => {
                if at > from {
                    retries = 0;
                }
            }
            Ok(false) => return Ok(()),
            Err(err) => {
                // Retry mid-stream disconnects on known-length ranged streams
                // (or before any bytes were forwarded) from the exact byte `at`.
                let resumable = total.is_some() || at == 0;
                if resumable && retries < MAX_RANGE_RETRIES && !tx.is_closed() {
                    retries += 1;
                    tokio::time::sleep(RETRY_BASE * retries).await;
                    continue;
                }
                return Err(err);
            }
        }
    }
}

/// Fetches one range (or the full stream for live stations) starting at `*at`.
/// Returns `Ok(true)` when more ranges remain, `Ok(false)` when done.
async fn fetch_range(
    client: &Client,
    url: &Url,
    tx: &mpsc::Sender<Vec<u8>>,
    endless: &AtomicBool,
    at: &mut u64,
    total: &mut Option<u64>,
) -> Result<bool> {
    let from = *at;
    let range = format!("bytes={from}-{}", from + RANGE - 1);
    let mut answer = get(client.get(url.clone()).header(header::RANGE, range)).await?;
    let icecast = answer
        .headers()
        .keys()
        .any(|k| k.as_str().starts_with("icy-"));
    let shoutcast = answer.version() == Version::HTTP_09;
    endless.store(icecast || shoutcast, Ordering::Relaxed);
    // The ranges of a station are of a made-up length: each would start
    // over from the live edge.
    if icecast && answer.status() == StatusCode::PARTIAL_CONTENT {
        answer = get(client.get(url.clone())).await?;
    }
    if answer.status() == StatusCode::PARTIAL_CONTENT {
        *total = total_length(answer.headers());
    } else if from > 0 {
        // Server ignored Range on a retry and sent from byte 0; do not
        // splice a duplicate prefix into the decoder stream.
        bail!("server did not honor range resume at byte {from}");
    } else {
        *total = None;
    }
    while let Some(bytes) = timeout(REQUEST_TIMEOUT, answer.chunk())
        .await
        .context("the stream stands still")?
        .map_err(http::Error::from)?
    {
        *at += bytes.len() as u64;
        if tx.send(bytes.into()).await.is_err() {
            return Ok(false);
        }
    }
    match *total {
        Some(total) if *at < total && *at > from => Ok(true),
        Some(total) if *at < total => bail!("nothing past byte {} of {total}", *at),
        _ => Ok(false),
    }
}

/// Waits for the head of the answer only: a body lasts as long as its sound.
async fn get(request: reqwest::RequestBuilder) -> Result<reqwest::Response> {
    Ok(timeout(REQUEST_TIMEOUT, http::send(request))
        .await
        .context("no answer")??)
}

/// The length after the slash of `Content-Range: bytes 0-1023/4096`.
fn total_length(headers: &header::HeaderMap) -> Option<u64> {
    let range = headers.get(header::CONTENT_RANGE)?.to_str().ok()?;
    range.rsplit_once('/')?.1.trim().parse().ok()
}

/// The fetched pieces in order; the end of the channel is the end of the
/// stream.
pub(crate) struct Pipe {
    rx: mpsc::Receiver<Vec<u8>>,
    piece: Cursor<Vec<u8>>,
}

impl Pipe {
    pub fn new(rx: mpsc::Receiver<Vec<u8>>) -> Self {
        Self {
            rx,
            piece: Cursor::default(),
        }
    }
}

impl Read for Pipe {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            let n = self.piece.read(buf)?;
            if n > 0 || buf.is_empty() {
                return Ok(n);
            }
            let Some(piece) = self.rx.blocking_recv() else {
                return Ok(0);
            };
            self.piece = Cursor::new(piece);
        }
    }
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use wiremock::matchers::{header_exists, path};
    use wiremock::{Mock, MockServer, Request, ResponseTemplate};

    use super::*;

    /// What comes from `url`, and whether it has no end.
    async fn fetch(url: String) -> (Vec<u8>, bool) {
        let client = http::streaming().build().unwrap();
        let (tx, rx) = mpsc::channel(4);
        let endless = AtomicBool::new(false);
        let read = tokio::task::spawn_blocking(|| {
            let mut all = Vec::new();
            Pipe::new(rx).read_to_end(&mut all).unwrap();
            all
        });
        let url = url.parse().unwrap();
        file(client, url, tx, &endless).await.unwrap();
        (read.await.unwrap(), endless.into_inner())
    }

    #[tokio::test]
    async fn a_file_comes_in_ranges() {
        let whole: Vec<u8> = (0..(RANGE * 2 + 10)).map(|i| i as u8).collect();
        let served = whole.clone();
        let server = MockServer::start().await;
        Mock::given(path("/track.m4a"))
            .respond_with(move |req: &Request| {
                let range = req.headers.get("range").unwrap().to_str().unwrap();
                let (from, to) = range["bytes=".len()..].split_once('-').unwrap();
                let from: usize = from.parse().unwrap();
                let to = to.parse::<usize>().unwrap().min(served.len() - 1);
                let total = served.len();
                ResponseTemplate::new(206)
                    .insert_header("content-range", format!("bytes {from}-{to}/{total}"))
                    .set_body_bytes(served[from..=to].to_vec())
            })
            .mount(&server)
            .await;
        let (got, endless) = fetch(format!("{}/track.m4a", server.uri())).await;
        assert!(got == whole && !endless);
    }

    #[tokio::test]
    async fn an_icecast_station_is_one_request() {
        let server = MockServer::start().await;
        let station = |code, body: &[u8]| {
            ResponseTemplate::new(code)
                .insert_header("icy-br", "128")
                .set_body_bytes(body)
        };
        let part = station(206, b"abc").insert_header("content-range", "bytes 0-2/1073741823");
        Mock::given(path("/live"))
            .and(header_exists("range"))
            .respond_with(part)
            .mount(&server)
            .await;
        Mock::given(path("/live"))
            .respond_with(station(200, b"the whole stream"))
            .mount(&server)
            .await;
        let (got, endless) = fetch(format!("{}/live", server.uri())).await;
        assert_eq!(got, b"the whole stream");
        assert!(endless);
    }

    #[tokio::test]
    async fn a_shoutcast_v1_answer_is_played() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/;", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0; 1024];
            let _ = socket.read(&mut request).await;
            let answer = b"ICY 200 OK\r\nicy-br:128\r\n\r\nmp3";
            socket.write_all(answer).await.unwrap();
        });
        let (got, endless) = fetch(url).await;
        assert!(got.ends_with(b"\r\n\r\nmp3"), "{got:?}");
        assert!(endless);
    }

    #[tokio::test]
    async fn a_ranged_file_recovers_from_a_transient_mid_stream_failure() {
        use std::sync::Arc;
        use std::sync::atomic::AtomicUsize;

        let whole: Vec<u8> = (0..(RANGE * 2 + 10)).map(|i| (i % 251) as u8).collect();
        let served = whole.clone();
        let attempts = Arc::new(AtomicUsize::new(0));
        let seen = attempts.clone();
        let server = MockServer::start().await;
        Mock::given(path("/track.mp3"))
            .respond_with(move |req: &Request| {
                let n = seen.fetch_add(1, Ordering::Relaxed);
                // Fail the second range request once with 503; retry must resume
                // seamlessly at the exact byte offset without duplicating data.
                if n == 1 {
                    return ResponseTemplate::new(503);
                }
                let range = req.headers.get("range").unwrap().to_str().unwrap();
                let (from, to) = range["bytes=".len()..].split_once('-').unwrap();
                let from: usize = from.parse().unwrap();
                let to = to.parse::<usize>().unwrap().min(served.len() - 1);
                let total = served.len();
                ResponseTemplate::new(206)
                    .insert_header("content-range", format!("bytes {from}-{to}/{total}"))
                    .set_body_bytes(served[from..=to].to_vec())
            })
            .mount(&server)
            .await;
        let (got, endless) = fetch(format!("{}/track.mp3", server.uri())).await;
        assert_eq!(got, whole);
        assert!(!endless);
        assert_eq!(attempts.load(Ordering::Relaxed), 4);
    }
}
