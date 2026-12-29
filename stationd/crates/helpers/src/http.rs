//! Requests to other people's servers, and the time their answers may take.

use std::fmt;
use std::sync::OnceLock;
use std::time::Duration;

use reqwest::header::RETRY_AFTER;
use reqwest::{Client, ClientBuilder, RequestBuilder, Response};
use tokio::time::Instant;

use crate::text::cut;

/// Cloudflare in front of some providers rejects clients without a user agent.
pub const USER_AGENT: &str = concat!("stationd/", env!("CARGO_PKG_VERSION"));
const ERROR_BODY_CHARS: usize = 300;
/// As much of an error's body as is read for those characters.
const ERROR_BODY_BYTES: usize = 4 * 1024;
const ERROR_BODY_WAIT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq)]
pub enum Error {
    /// `body` holds its first characters.
    Status {
        code: u16,
        retry_after: Option<Duration>,
        body: String,
    },
    Timeout,
    TooLarge,
    Transport(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Status { code, body, .. } => write!(f, "HTTP {code}: {body}"),
            Self::Timeout => f.write_str("timed out"),
            Self::TooLarge => f.write_str("the answer is too large"),
            Self::Transport(why) => write!(f, "transport: {why}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<reqwest::Error> for Error {
    fn from(err: reqwest::Error) -> Self {
        if err.is_timeout() {
            Self::Timeout
        } else {
            // The URL may hold a key.
            Self::Transport(err.without_url().to_string())
        }
    }
}

/// The one client of the process, for everything but Yandex.
///
/// # Panics
/// If TLS cannot be set up, which no speaker can cause.
pub fn client() -> Client {
    static CLIENT: OnceLock<Client> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            let builder = builder();
            // An idle connection dies with the runtime of its test, and wiremock
            // gives the port to the next one.
            #[cfg(any(test, feature = "testing"))]
            let builder = builder.pool_max_idle_per_host(0);
            builder
                .build()
                .expect("a client with the built-in TLS settings")
        })
        .clone()
}

fn builder() -> ClientBuilder {
    // An error only says that a provider is installed already.
    let _ = rustls::crypto::ring::default_provider().install_default();
    Client::builder().user_agent(USER_AGENT)
}

/// For streams of radio and music. hostingradio.ru binds a station's session
/// to the headers its playlist was asked with; a `Referer` from the redirect
/// to it breaks that. SHOUTcast v1 answers `ICY 200 OK`, which only passes as
/// HTTP/0.9: its headers then lead the body, and the decoder skips them.
pub fn streaming() -> ClientBuilder {
    builder().referer(false).http09_responses()
}

/// Sends the request; an answer other than 2xx is an error.
pub async fn send(request: RequestBuilder) -> Result<Response, Error> {
    let response = request.send().await?;
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    let retry_after = response
        .headers()
        .get(RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse().ok())
        .map(Duration::from_secs);
    let read = tokio::time::timeout(ERROR_BODY_WAIT, head(response, ERROR_BODY_BYTES)).await;
    let (body, _) = read.ok().and_then(Result::ok).unwrap_or_default();
    Err(Error::Status {
        code: status.as_u16(),
        retry_after,
        body: cut(&String::from_utf8_lossy(&body), ERROR_BODY_CHARS),
    })
}

/// The whole body, if it is not over `max` bytes.
pub async fn body(response: Response, max: usize) -> Result<Vec<u8>, Error> {
    match head(response, max).await? {
        (body, false) => Ok(body),
        (_, true) => Err(Error::TooLarge),
    }
}

/// At most `max` bytes of the body, and whether there was more.
pub(crate) async fn head(
    mut response: Response,
    max: usize,
) -> Result<(Vec<u8>, bool), reqwest::Error> {
    let mut out = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        let room = max - out.len();
        if chunk.len() > room {
            out.extend_from_slice(&chunk[..room]);
            return Ok((out, true));
        }
        out.extend_from_slice(&chunk);
    }
    Ok((out, false))
}

/// Bounds an answer that comes in pieces: each may take `piece`, all of them
/// together `total`.
#[derive(Debug, Clone, Copy)]
pub struct Deadlines {
    piece: Duration,
    limit: Instant,
}

impl Deadlines {
    pub fn new(piece: Duration, total: Duration) -> Self {
        Self {
            piece,
            limit: Instant::now() + total,
        }
    }

    /// Waits for the next piece.
    pub async fn wait<T>(&self, piece: impl Future<Output = T>) -> Result<T, Error> {
        let by = (Instant::now() + self.piece).min(self.limit);
        tokio::time::timeout_at(by, piece)
            .await
            .map_err(|_| Error::Timeout)
    }
}

#[cfg(test)]
mod tests {
    use wiremock::matchers::path;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;

    #[tokio::test]
    async fn an_error_keeps_its_code_its_pause_and_the_head_of_its_body() {
        let server = MockServer::start().await;
        let limited = ResponseTemplate::new(429)
            .insert_header("retry-after", "7")
            .set_body_string("я".repeat(2_000));
        Mock::given(path("/limited"))
            .respond_with(limited)
            .mount(&server)
            .await;
        Mock::given(path("/fine"))
            .respond_with(ResponseTemplate::new(200).set_body_string("12345"))
            .mount(&server)
            .await;
        let get = |at: &str| client().get(format!("{}{at}", server.uri()));

        let Err(Error::Status {
            code,
            retry_after,
            body: text,
        }) = send(get("/limited")).await
        else {
            panic!("no status");
        };
        assert_eq!((code, retry_after), (429, Some(Duration::from_secs(7))));
        assert_eq!(text.chars().count(), ERROR_BODY_CHARS);

        let read = |max| async move { body(send(get("/fine")).await.unwrap(), max).await };
        assert_eq!(read(5).await.unwrap(), b"12345");
        assert_eq!(read(4).await, Err(Error::TooLarge));
        assert!(matches!(
            send(client().get("http://127.0.0.1:1/")).await,
            Err(Error::Transport(_))
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn each_piece_and_the_whole_answer_are_bounded() {
        let ms = Duration::from_millis;
        let deadlines = Deadlines::new(ms(100), ms(250));
        let after = |t| tokio::time::sleep(ms(t));
        assert_eq!(deadlines.wait(after(200)).await, Err(Error::Timeout));
        assert_eq!(deadlines.wait(after(90)).await, Ok(()));
        assert_eq!(deadlines.wait(after(90)).await, Err(Error::Timeout));
    }
}
