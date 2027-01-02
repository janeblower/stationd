//! Requests to other people's servers, and the time their answers may take.

use std::error::Error as _;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use std::{fmt, io};

use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::header::RETRY_AFTER;
use reqwest::{Client, ClientBuilder, Request, RequestBuilder, Response};
use tokio::time::Instant;

use crate::gate::closed;
use crate::text::cut;
use crate::web::HIDDEN;

/// Cloudflare in front of some providers rejects clients without a user agent.
pub const USER_AGENT: &str = concat!("stationd/", env!("CARGO_PKG_VERSION"));
/// A host that drops packets must not take the time of the next one.
pub(crate) const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const POOL_IDLE_TIMEOUT: Duration = Duration::from_secs(60);
const TCP_KEEPALIVE: Duration = Duration::from_secs(30);
const CLOSED: &str = "сети Яндекса закрыты";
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
            Self::Timeout => f.write_str("не отвечает вовремя"),
            Self::TooLarge => f.write_str("слишком большой ответ"),
            Self::Transport(why) => write!(f, "нет связи: {why}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<reqwest::Error> for Error {
    fn from(err: reqwest::Error) -> Self {
        if err.is_timeout() {
            Self::Timeout
        } else {
            Self::Transport(reason(&err))
        }
    }
}

/// Why a request failed, for people, without its URL, which may hold a key.
fn reason(err: &reqwest::Error) -> String {
    let host = err.url().and_then(|url| url.host_str());
    let ip = host.and_then(|host| host.trim_matches(['[', ']']).parse::<IpAddr>().ok());
    if err.is_connect() && ip.is_some_and(closed) {
        return CLOSED.into();
    }
    if let Some(why) = plain(err) {
        return why.into();
    }
    let mut last = err.source();
    while let Some(deeper) = last.and_then(std::error::Error::source) {
        last = Some(deeper);
    }
    last.map_or_else(|| "запрос не удался".into(), ToString::to_string)
}

/// The usual failures of a connection, for people.
pub fn plain(err: &(dyn std::error::Error + 'static)) -> Option<&'static str> {
    use io::ErrorKind as Kind;
    let (mut kind, mut next) = (None, Some(err));
    while let Some(cause) = next {
        let io = cause.downcast_ref::<io::Error>().map(io::Error::kind);
        kind = io.or(kind);
        next = cause.source();
    }
    match kind? {
        Kind::ConnectionRefused => Some("сервер не принимает соединения"),
        Kind::HostUnreachable | Kind::NetworkUnreachable => Some("до сервера не дойти"),
        Kind::ConnectionReset | Kind::ConnectionAborted | Kind::UnexpectedEof => {
            Some("соединение оборвалось")
        }
        Kind::TimedOut => Some("не отвечает вовремя"),
        _ => None,
    }
}

/// The addresses of `host` but those the firewall refuses.
///
/// On Linux (musl), `getaddrinfo(AF_UNSPEC)` aborts the entire lookup with
/// `EAI_AGAIN` whenever the `AAAA` query times out even if `A` succeeded.
/// Resolving IPv4 first (and falling back to `AF_UNSPEC` only when IPv4 yields
/// nothing) prevents IPv6 resolver timeouts from flapping HTTP connections while
/// still supporting IPv6-only hosts.
pub(crate) async fn resolve(host: &str) -> Result<Vec<SocketAddr>, String> {
    if let Ok(ip) = host.trim_matches(['[', ']']).parse::<IpAddr>() {
        return match closed(ip) {
            true => Err(CLOSED.into()),
            false => Ok(vec![SocketAddr::new(ip, 0)]),
        };
    }
    let found = lookup_addrs(host)
        .await
        .map_err(|_| format!("адрес {host} не находится"))?;
    let (shut, open): (Vec<_>, Vec<_>) = found.into_iter().partition(|addr| closed(addr.ip()));
    match open.is_empty() && !shut.is_empty() {
        true => Err(CLOSED.into()),
        false => Ok(open),
    }
}

#[cfg(target_os = "linux")]
async fn lookup_addrs(host: &str) -> io::Result<Vec<SocketAddr>> {
    if let Ok(ips) = lookup_ipv4(host).await
        && !ips.is_empty()
    {
        return Ok(ips
            .into_iter()
            .map(|ip| SocketAddr::new(IpAddr::V4(ip), 0))
            .collect());
    }
    Ok(tokio::net::lookup_host((host, 0)).await?.collect())
}

#[cfg(not(target_os = "linux"))]
async fn lookup_addrs(host: &str) -> io::Result<Vec<SocketAddr>> {
    Ok(tokio::net::lookup_host((host, 0)).await?.collect())
}

#[cfg(target_os = "linux")]
async fn lookup_ipv4(host: &str) -> io::Result<Vec<std::net::Ipv4Addr>> {
    let host = std::ffi::CString::new(host)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "host contains NUL"))?;
    tokio::task::spawn_blocking(move || lookup_ipv4_sync(&host))
        .await
        .map_err(io::Error::other)?
}

#[cfg(target_os = "linux")]
fn lookup_ipv4_sync(host: &std::ffi::CStr) -> io::Result<Vec<std::net::Ipv4Addr>> {
    use std::net::Ipv4Addr;
    use std::ptr;

    // SAFETY: zeroed `addrinfo` is valid C hints; valid C string pointer is
    // passed and `res` is always freed with `freeaddrinfo` on success.
    unsafe {
        let mut hints: libc::addrinfo = std::mem::zeroed();
        hints.ai_family = libc::AF_INET;
        hints.ai_socktype = libc::SOCK_STREAM;
        let mut res: *mut libc::addrinfo = ptr::null_mut();
        let rc = libc::getaddrinfo(host.as_ptr(), ptr::null(), &hints, &mut res);
        if rc != 0 {
            return Err(io::Error::other("ipv4 lookup failed"));
        }
        let mut ips = Vec::new();
        let mut cur = res;
        while !cur.is_null() {
            let ai = &*cur;
            if ai.ai_family == libc::AF_INET && !ai.ai_addr.is_null() {
                let sin = &*(ai.ai_addr.cast::<libc::sockaddr_in>());
                let ip = Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr));
                if !ips.contains(&ip) {
                    ips.push(ip);
                }
            }
            cur = ai.ai_next;
        }
        libc::freeaddrinfo(res);
        Ok(ips)
    }
}

struct Names;

impl Resolve for Names {
    fn resolve(&self, name: Name) -> Resolving {
        Box::pin(async move {
            let found: Addrs = Box::new(resolve(name.as_str()).await?.into_iter());
            Ok(found)
        })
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
    Client::builder()
        .user_agent(USER_AGENT)
        .connect_timeout(CONNECT_TIMEOUT)
        .pool_idle_timeout(POOL_IDLE_TIMEOUT)
        .tcp_keepalive(TCP_KEEPALIVE)
        .dns_resolver(Arc::new(Names))
}

/// For streams of radio and music. hostingradio.ru binds a station's session
/// to the headers its playlist was asked with; a `Referer` from the redirect
/// to it breaks that. SHOUTcast v1 answers `ICY 200 OK`, which only passes as
/// HTTP/0.9: its headers then lead the body, and the decoder skips them.
pub fn streaming() -> ClientBuilder {
    builder().referer(false).http09_responses()
}

/// The values of the headers that carry a key, without the scheme.
fn keys_of(request: &Request) -> Vec<String> {
    let headers = request.headers().iter();
    headers
        .filter(|(name, value)| value.is_sensitive() || *name == "x-api-key")
        .filter_map(|(_, value)| Some(value.to_str().ok()?.rsplit(' ').next()?.to_owned()))
        .filter(|key| !key.is_empty())
        .collect()
}

/// Sends the request; an answer other than 2xx is an error. A key of the
/// request is hidden in it: some servers echo it.
pub async fn send(request: RequestBuilder) -> Result<Response, Error> {
    let (client, request) = request.build_split();
    let request = request?;
    let keys = keys_of(&request);
    let response = client.execute(request).await?;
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
    let body = String::from_utf8_lossy(&body).into_owned();
    let body = keys
        .iter()
        .fold(body, |body, key| body.replace(key, HIDDEN));
    Err(Error::Status {
        code: status.as_u16(),
        retry_after,
        body: cut(&body, ERROR_BODY_CHARS),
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
    }

    #[tokio::test]
    async fn a_failure_is_told_in_plain_words() {
        let why = |url: &'static str| async move {
            match send(client().get(url)).await {
                Err(Error::Transport(why)) => why,
                other => panic!("{other:?}"),
            }
        };
        assert_eq!(
            why("http://127.0.0.1:1/?key=k3y").await,
            "сервер не принимает соединения"
        );
        assert_eq!(
            why("http://nowhere.invalid/").await,
            "адрес nowhere.invalid не находится"
        );
        assert_eq!(resolve("77.88.8.8").await, Err(CLOSED.into()));
        assert_eq!(resolve("127.0.0.1").await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_key_a_server_echoes_is_hidden() {
        let server = MockServer::start().await;
        let echo = ResponseTemplate::new(400).set_body_string("no such key: k3y-one, k3y-two");
        Mock::given(path("/"))
            .respond_with(echo)
            .mount(&server)
            .await;
        let request = client().get(server.uri());
        let asked = send(
            request
                .bearer_auth("k3y-one")
                .header("x-api-key", "k3y-two"),
        );
        let Err(Error::Status { body, .. }) = asked.await else {
            panic!("no status");
        };
        assert_eq!(body, format!("no such key: {HIDDEN}, {HIDDEN}"));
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

    #[tokio::test]
    async fn resolve_handles_literals_and_localhost_without_ipv6_failure() {
        assert_eq!(
            resolve("127.0.0.1").await.unwrap(),
            [SocketAddr::new(
                IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
                0
            )]
        );
        assert_eq!(
            resolve("[::1]").await.unwrap(),
            [SocketAddr::new(
                IpAddr::V6(std::net::Ipv6Addr::LOCALHOST),
                0
            )]
        );
        assert_eq!(resolve("2a02:6b8::1").await, Err(CLOSED.into()));
        let localhost = resolve("localhost").await.unwrap();
        assert!(
            localhost
                .iter()
                .any(|a| a.ip() == IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)),
            "{localhost:?}"
        );
    }
}
