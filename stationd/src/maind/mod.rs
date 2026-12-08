//! maind's local sockets: the activation spotter's events on :9875 and the
//! microphone stream on :9850. stationd only listens; it sends nothing on
//! :9875.

use std::future::Future;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;

use crate::journal::log;

pub mod frame;
pub mod mic;
pub mod remoting;

const REMOTING: &str = "127.0.0.1:9875";
const MIC: &str = "127.0.0.1:9850";
const MIN_PAUSE: Duration = Duration::from_secs(1);
const MAX_PAUSE: Duration = Duration::from_secs(30);

type Ring = Arc<Mutex<mic::Ring>>;

/// Follows both sockets for good, logging each activation phrase and how
/// much audio before it is at hand.
pub async fn run() {
    let ring = Ring::default();
    tokio::join!(
        keep_connected(MIC, |s| hear(s, ring.clone())),
        keep_connected(REMOTING, |s| spot(s, ring.clone())),
    );
}

async fn keep_connected<F, Fut>(addr: &str, mut session: F)
where
    F: FnMut(TcpStream) -> Fut,
    Fut: Future<Output = std::io::Result<()>>,
{
    let mut pause = MIN_PAUSE;
    let mut down_logged = false;
    loop {
        match TcpStream::connect(addr).await {
            Ok(stream) => {
                log(format_args!("maind {addr}: connected"));
                down_logged = false;
                let since = Instant::now();
                match session(stream).await {
                    Ok(()) => log(format_args!("maind {addr}: closed")),
                    Err(err) => log(format_args!("maind {addr}: {err}")),
                }
                // A connection that held a while is a fresh start, not a retry.
                if since.elapsed() >= MAX_PAUSE {
                    pause = MIN_PAUSE;
                }
            }
            Err(err) if !down_logged => {
                log(format_args!("maind {addr}: {err}"));
                down_logged = true;
            }
            Err(_) => {}
        }
        tokio::time::sleep(pause).await;
        pause = (pause * 2).min(MAX_PAUSE);
    }
}

async fn spot(mut stream: TcpStream, ring: Ring) -> std::io::Result<()> {
    while let Some(env) = frame::read(&mut stream).await? {
        if let remoting::Event::Spotted(phrase) = remoting::parse(&env) {
            let ms = lock(&ring).available(Instant::now()).as_millis();
            log(format_args!("spotted «{phrase}», pre-roll {ms} ms"));
        }
    }
    Ok(())
}

async fn hear(mut stream: TcpStream, ring: Ring) -> std::io::Result<()> {
    stream.write_all(&mic::subscribe()).await?;
    let result = async {
        while let Some(env) = frame::read(&mut stream).await? {
            let block = mic::samples(&env).map_err(std::io::Error::other)?;
            if let Some(block) = block
                && lock(&ring).push(&block, Instant::now())
            {
                log(format_args!("maind {MIC}: stream paused, audio dropped"));
            }
        }
        Ok(())
    }
    .await;
    lock(&ring).clear();
    result
}

fn lock(ring: &Ring) -> std::sync::MutexGuard<'_, mic::Ring> {
    ring.lock().unwrap_or_else(PoisonError::into_inner)
}
