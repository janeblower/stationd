//! Connections of the panel: HTTPS only, plain HTTP on the same port is sent
//! there.

use std::collections::HashMap;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use stationd_assistant::Assistant;
use stationd_helpers::http_server::{HttpError, Request, Response, read_request, write_response};
use stationd_helpers::journal::log;
use stationd_helpers::lock;
use stationd_wifi::Wifi;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;
use tokio_rustls::TlsAcceptor;

use crate::api::Api;
use crate::auth::Auth;
use crate::tls;

const IO_TIMEOUT: Duration = Duration::from_secs(15);
const ACCEPT_PAUSE: Duration = Duration::from_secs(1);
const BIND_PAUSE: Duration = Duration::from_secs(5);
/// Connections at a time: nobody in the network may take the speaker's memory
/// and file descriptors without a password.
const MAX_CONNECTIONS: usize = 64;
/// A browser that refuses the certificate retries every poll; the same error
/// from a peer is logged again only after this long without it.
const REPEAT_QUIET: Duration = Duration::from_secs(60);
/// A TLS handshake starts with this record type; plain HTTP never does.
const TLS_HANDSHAKE: u8 = 0x16;

/// Serves the panel at `panel.listen` of the config until the process ends;
/// the certificate and the password in `dir` are made at the first start. An
/// address the speaker does not have yet, as before Wi-Fi is up, is tried again
/// until it does.
pub async fn start(dir: &Path, a: Arc<Assistant>, w: Arc<Wifi>) -> Result<SocketAddr> {
    let listen = a.config().panel.listen.clone();
    let auth = Auth::load(dir)?;
    let tls = tls::load(dir, &listen).context("tls")?;
    let bound = TcpListener::bind(&listen).await;
    let address = match &bound {
        Ok(listener) => listener.local_addr()?,
        Err(err) => {
            log(format_args!("panel: {listen}: {err}"));
            listen.parse().with_context(|| listen.clone())?
        }
    };
    log(format_args!(
        "panel: https://{address}, certificate SHA-256 {}",
        tls.fingerprint
    ));
    let api = Api::new(dir, a, w, auth, tls.fingerprint);
    tokio::spawn(async move {
        let listener = match bound {
            Ok(listener) => listener,
            Err(_) => bind(address).await,
        };
        serve(listener, Arc::new(api), tls.acceptor).await;
    });
    Ok(address)
}

async fn bind(address: SocketAddr) -> TcpListener {
    loop {
        tokio::time::sleep(BIND_PAUSE).await;
        if let Ok(listener) = TcpListener::bind(address).await {
            log(format_args!("panel: {address} is there now"));
            return listener;
        }
    }
}

async fn serve(listener: TcpListener, api: Arc<Api>, tls: TlsAcceptor) {
    let repeats = Arc::new(Repeats::default());
    let places = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    loop {
        let place = places.clone().acquire_owned().await;
        let (stream, peer) = match listener.accept().await {
            Ok(accepted) => accepted,
            Err(err) => {
                log(format_args!("panel: accept: {err}"));
                tokio::time::sleep(ACCEPT_PAUSE).await;
                continue;
            }
        };
        let (api, tls, repeats) = (api.clone(), tls.clone(), repeats.clone());
        tokio::spawn(async move {
            let _place = place;
            let Err(err) = connection(stream, &api, &tls).await else {
                return;
            };
            let text = err.to_string();
            if !left(&err) && repeats.fresh(peer.ip(), &text, Instant::now()) {
                log(format_args!("panel: {peer}: {text}"));
            }
        });
    }
}

/// Browsers open connections ahead and drop those they do not need.
fn left(err: &HttpError) -> bool {
    match err {
        HttpError::Closed => true,
        HttpError::Io(err) => err.kind() == io::ErrorKind::UnexpectedEof,
        _ => false,
    }
}

async fn connection(stream: TcpStream, api: &Api, tls: &TlsAcceptor) -> Result<(), HttpError> {
    let mut first = [0];
    if within(stream.peek(&mut first)).await? == 0 {
        return Err(HttpError::Closed);
    }
    if first[0] != TLS_HANDSHAKE {
        return exchange(stream, async |req| to_https(&req)).await;
    }
    let stream = within(tls.accept(stream)).await?;
    exchange(stream, async |req| api.answer(&req).await).await
}

async fn exchange(
    mut stream: impl AsyncRead + AsyncWrite + Unpin,
    answer: impl AsyncFnOnce(Request) -> Response,
) -> Result<(), HttpError> {
    let resp = match within(read_request(&mut stream)).await {
        Ok(req) => answer(req).await,
        Err(HttpError::TooLarge) => Response::error(413, "Запрос слишком большой"),
        Err(HttpError::Malformed(why)) => Response::error(400, &why),
        Err(err) => return Err(err),
    };
    within(async {
        write_response(&mut stream, &resp).await?;
        stream.shutdown().await
    })
    .await
}

fn to_https(req: &Request) -> Response {
    let host = req
        .header("host")
        .filter(|h| h.chars().all(|c| c.is_ascii_graphic()));
    match host {
        Some(host) => Response::new(301, "text/plain; charset=utf-8", "use https")
            .with_header("Location", format!("https://{host}{}", req.path)),
        None => Response::error(400, "use https"),
    }
}

async fn within<T, E>(work: impl Future<Output = Result<T, E>>) -> Result<T, HttpError>
where
    HttpError: From<E>,
{
    match tokio::time::timeout(IO_TIMEOUT, work).await {
        Ok(done) => Ok(done?),
        Err(_) => Err(io::Error::from(io::ErrorKind::TimedOut).into()),
    }
}

/// Connection errors seen lately, by peer and message.
#[derive(Default)]
struct Repeats(Mutex<HashMap<(IpAddr, String), Instant>>);

impl Repeats {
    /// Whether `err` from `peer` is worth logging: not seen in the last
    /// [`REPEAT_QUIET`].
    fn fresh(&self, peer: IpAddr, err: &str, now: Instant) -> bool {
        let mut seen = lock(&self.0);
        seen.retain(|_, at| now.duration_since(*at) < REPEAT_QUIET);
        seen.insert((peer, err.to_owned()), now).is_none()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn an_address_that_is_not_there_yet_is_waited_for() {
        let busy = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = busy.local_addr().unwrap();
        let waiting = tokio::spawn(bind(address));
        tokio::time::sleep(BIND_PAUSE * 3).await;
        assert!(!waiting.is_finished());
        drop(busy);
        assert_eq!(waiting.await.unwrap().local_addr().unwrap(), address);
    }

    #[test]
    fn a_repeated_connection_error_is_logged_once_until_quiet() {
        let repeats = Repeats::default();
        let ip: IpAddr = "192.168.1.5".parse().unwrap();
        let t = Instant::now();
        let at = |s| t + Duration::from_secs(s);
        let err = "io: received fatal alert: CertificateUnknown";
        assert!(repeats.fresh(ip, err, t));
        assert!(!repeats.fresh(ip, err, at(3)));
        assert!(repeats.fresh(ip, "io: other", at(4)));
        assert!(repeats.fresh("192.168.1.6".parse().unwrap(), err, at(5)));
        assert!(!repeats.fresh(ip, err, at(60)));
        assert!(repeats.fresh(ip, err, at(121)));
    }
}
