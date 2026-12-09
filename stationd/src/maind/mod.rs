//! maind's local sockets: the activation spotter's events on :9875 and the
//! microphone stream on :9850. stationd sends on :9875 only in `own`
//! mode: BLOCK while it hears the microphone itself, UNBLOCK otherwise.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use futures_util::future::BoxFuture;
use tokio::io::{AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::{broadcast, mpsc, watch};

use crate::brain::Brain;
use crate::capture::Capture;
use crate::eou;
use crate::journal::log;

pub mod frame;
pub mod mic;
pub mod remoting;
mod shadow;

const REMOTING: &str = "127.0.0.1:9875";
const MIC: &str = "127.0.0.1:9850";
const MIN_PAUSE: Duration = Duration::from_secs(1);
const MAX_PAUSE: Duration = Duration::from_secs(30);
/// Audio before the wake event that goes into the phrase: the command
/// follows the word at once.
const PRE_ROLL: Duration = Duration::from_millis(300);
/// No block this long while a phrase is taken: the stream is gone.
const STALL: Duration = Duration::from_secs(1);
/// Blocks of 32 ms a phrase may fall behind the stream by.
const LIVE_BLOCKS: usize = 64;
const UNBLOCK_TIMEOUT: Duration = Duration::from_secs(3);
/// How often `STATIOND_PULSE` is touched while the microphone is heard:
/// without it the no-maind watchdog (`S95nomaind`) rolls back to maind.
const PULSE_EVERY: Duration = Duration::from_secs(60);

/// The microphone: its last seconds, and each block as it comes.
struct Mic {
    ring: mic::Ring,
    live: broadcast::Sender<Arc<[i16]>>,
}

type Shared = Arc<Mutex<Mic>>;

/// The phrase after a wake word, still being said.
pub struct Spot {
    pub phrase: BoxFuture<'static, Result<Phrase, String>>,
    /// The audio of [`Phrase::pcm`] as it comes.
    pub audio: mpsc::UnboundedReceiver<Arc<[i16]>>,
}

/// What becomes of each wake word.
pub enum Listener {
    /// Heard and logged next to the Uniproxy request of the same word.
    Shadow {
        brain: Arc<Brain>,
        capture: Option<Arc<Capture>>,
    },
    /// Handed over to be answered; aliced is blocked while the microphone
    /// is heard. The flag says maind's player plays: it is turned down for
    /// the phrase.
    Own(mpsc::UnboundedSender<Spot>, Arc<AtomicBool>),
}

/// What was said after the wake word.
pub struct Phrase {
    /// 16 kHz mono, from [`PRE_ROLL`] before the wake event.
    pub pcm: Vec<i16>,
    pub end: eou::End,
    /// Audio taken after the wake event.
    pub listened: Duration,
    pub speech: Duration,
}

/// Follows both sockets for good.
pub async fn run(listener: Listener) {
    let mic = Arc::new(Mutex::new(Mic {
        ring: mic::Ring::default(),
        live: broadcast::channel(LIVE_BLOCKS).0,
    }));
    let listener = Arc::new(listener);
    let heard = Arc::new(watch::Sender::new(false));
    tokio::join!(
        keep_connected(MIC, |s| hear(s, mic.clone(), heard.clone())),
        keep_connected(REMOTING, |s| spot(
            s,
            mic.clone(),
            listener.clone(),
            heard.subscribe()
        )),
    );
}

/// Sends UNBLOCK once, so that aliced answers again.
pub async fn unblock() -> std::io::Result<()> {
    unblock_at(REMOTING).await
}

async fn unblock_at(addr: &str) -> std::io::Result<()> {
    let send = async {
        let mut stream = TcpStream::connect(addr).await?;
        stream.write_all(&remoting::unblock()).await?;
        stream.shutdown().await
    };
    tokio::time::timeout(UNBLOCK_TIMEOUT, send)
        .await
        .map_err(|_| std::io::Error::other(format!("{addr}: timed out")))?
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

async fn spot(
    stream: TcpStream,
    mic: Shared,
    listener: Arc<Listener>,
    heard: watch::Receiver<bool>,
) -> std::io::Result<()> {
    let (mut rd, wr) = stream.into_split();
    let reading = async {
        while let Some(env) = frame::read(&mut rd).await? {
            take(&env, &mic, &listener);
        }
        Ok(())
    };
    match *listener {
        Listener::Own(..) => tokio::select! {
            r = reading => r,
            r = hold_block(wr, heard) => r,
        },
        Listener::Shadow { .. } => reading.await,
    }
}

/// Keeps aliced blocked while stationd hears the microphone, so that a
/// lost stream leaves Alice answering rather than nobody. Sent on every
/// connection: a restarted maind forgets the block.
async fn hold_block(
    mut wr: impl AsyncWrite + Unpin,
    mut heard: watch::Receiver<bool>,
) -> std::io::Result<()> {
    loop {
        if *heard.borrow_and_update() {
            wr.write_all(&remoting::block()).await?;
            log(format_args!(
                "maind {REMOTING}: aliced blocked, stationd answers"
            ));
        } else {
            wr.write_all(&remoting::unblock()).await?;
            log(format_args!(
                "maind {REMOTING}: aliced unblocked, no microphone"
            ));
        }
        if heard.changed().await.is_err() {
            return std::future::pending().await;
        }
    }
}

fn take(env: &frame::Envelope, mic: &Shared, listener: &Listener) {
    let remoting::Event::Spotted(word) = remoting::parse(env) else {
        return;
    };
    let at = Instant::now();
    let (pre_roll, before, live) = {
        let m = lock(mic);
        (
            m.ring.available(at),
            m.ring.tail(mic::KEEP),
            m.live.subscribe(),
        )
    };
    let mut eou = eou::Detector::new(&before);
    if let Listener::Own(_, playing) = listener
        && playing.load(Ordering::Relaxed)
    {
        eou = eou.ducked();
    }
    let ms = pre_roll.as_millis();
    let room = eou.room();
    log(format_args!(
        "spotted «{word}», pre-roll {ms} ms, room {room:.0} dB"
    ));
    if pre_roll.is_zero() {
        return;
    }
    let (tap, audio) = mpsc::unbounded_channel();
    let phrase = utterance(before, eou, live, tap);
    match listener {
        Listener::Shadow { brain, capture } => {
            tokio::spawn(shadow::compare(brain.clone(), capture.clone(), at, phrase));
        }
        Listener::Own(spots, _) => {
            // Closed only when stationd is going down.
            let _ = spots.send(Spot {
                phrase: Box::pin(phrase),
                audio,
            });
        }
    }
}

/// The phrase after the wake word: the end of `before`, the audio up to
/// the word, and `live` up to the end of speech.
async fn utterance(
    before: Vec<i16>,
    mut eou: eou::Detector,
    mut live: broadcast::Receiver<Arc<[i16]>>,
    tap: mpsc::UnboundedSender<Arc<[i16]>>,
) -> Result<Phrase, String> {
    let start = before.len().saturating_sub(eou::samples(PRE_ROLL));
    let mut pcm = before[start..].to_vec();
    // Nobody listening is no error.
    let _ = tap.send(pcm.as_slice().into());
    loop {
        let block = match tokio::time::timeout(STALL, live.recv()).await {
            Ok(Ok(block)) => block,
            Ok(Err(err)) => return Err(err.to_string()),
            Err(_) => return Err("stream stalled".into()),
        };
        pcm.extend_from_slice(&block);
        let _ = tap.send(block.clone());
        if let Some(end) = eou.push(&block) {
            return Ok(Phrase {
                pcm,
                end,
                listened: eou.listened(),
                speech: eou.speech(),
            });
        }
    }
}

async fn hear(
    mut stream: TcpStream,
    mic: Shared,
    heard: Arc<watch::Sender<bool>>,
) -> std::io::Result<()> {
    stream.write_all(&mic::subscribe()).await?;
    let pulse_path = std::env::var_os("STATIOND_PULSE").map(PathBuf::from);
    let mut last_pulse = None;
    let result = async {
        while let Some(env) = frame::read(&mut stream).await? {
            let block = mic::samples(&env).map_err(std::io::Error::other)?;
            if let Some(block) = block {
                heard.send_if_modified(|h| !std::mem::replace(h, true));
                if let Some(path) = &pulse_path {
                    pulse(path, &mut last_pulse, Instant::now());
                }
                let mut m = lock(&mic);
                if m.ring.push(&block, Instant::now()) {
                    log(format_args!("maind {MIC}: stream paused, audio dropped"));
                }
                // No phrase being taken is no receiver; that is not an error.
                let _ = m.live.send(block.into());
            }
        }
        Ok(())
    }
    .await;
    lock(&mic).ring.clear();
    heard.send_if_modified(|h| std::mem::replace(h, false));
    result
}

fn pulse(path: &Path, last: &mut Option<Instant>, now: Instant) {
    if last.is_some_and(|t| now.duration_since(t) < PULSE_EVERY) {
        return;
    }
    *last = Some(now);
    if let Err(err) = std::fs::write(path, b"") {
        log(format_args!("pulse {}: {err}", path.display()));
    }
}

fn lock(mic: &Shared) -> std::sync::MutexGuard<'_, Mic> {
    mic.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::speech::convert::ogg_to_pcm;
    use tokio::io::AsyncReadExt;

    #[test]
    fn pulses_once_a_minute() {
        let path = std::env::temp_dir().join(format!("stationd-pulse-{}", uuid::Uuid::new_v4()));
        let t0 = Instant::now();
        let mut last = None;
        pulse(&path, &mut last, t0);
        assert!(path.exists());
        std::fs::remove_file(&path).unwrap();
        pulse(&path, &mut last, t0 + Duration::from_secs(59));
        assert!(!path.exists());
        pulse(&path, &mut last, t0 + PULSE_EVERY);
        assert!(path.exists());
        std::fs::remove_file(&path).unwrap();
    }

    #[tokio::test]
    async fn takes_the_phrase_from_the_stream() {
        let ogg = include_bytes!("../eou/fixtures/quiet_command.ogg");
        let pcm = ogg_to_pcm(ogg, mic::SAMPLE_RATE).unwrap();
        let (before, after) = pcm.split_at(eou::samples(mic::KEEP));
        let (tx, rx) = broadcast::channel(LIVE_BLOCKS);
        let eou = eou::Detector::new(before);
        let (tap, mut audio) = mpsc::unbounded_channel();
        let phrase = tokio::spawn(utterance(before.to_vec(), eou, rx, tap));
        for block in after.chunks(512) {
            let _ = tx.send(Arc::from(block));
            tokio::task::yield_now().await;
        }
        let phrase = phrase.await.unwrap().unwrap();
        assert_eq!(phrase.end, eou::End::Spoken);
        let taken = eou::samples(PRE_ROLL + phrase.listened);
        assert!(
            phrase.pcm.len().abs_diff(taken) < 512,
            "{}",
            phrase.pcm.len()
        );
        assert_eq!(&phrase.pcm[..100], &before[before.len() - 4_800..][..100]);
        let mut tapped = Vec::new();
        while let Some(block) = audio.recv().await {
            tapped.extend_from_slice(&block);
        }
        assert_eq!(tapped, phrase.pcm);
    }

    #[tokio::test]
    async fn blocks_on_each_connection_while_the_microphone_is_heard() {
        let heard = watch::Sender::new(true);
        for _ in 0..2 {
            let (wr, mut rd) = tokio::io::duplex(1024);
            let holding = tokio::spawn(hold_block(wr, heard.subscribe()));
            let mut got = vec![0; remoting::block().len()];
            rd.read_exact(&mut got).await.unwrap();
            assert_eq!(got, remoting::block());
            heard.send_replace(false);
            rd.read_exact(&mut got).await.unwrap();
            assert_eq!(got, remoting::unblock());
            heard.send_replace(true);
            rd.read_exact(&mut got).await.unwrap();
            assert_eq!(got, remoting::block());
            holding.abort();
        }
    }

    #[tokio::test]
    async fn unblock_sends_one_frame_and_closes() {
        let maind = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = maind.local_addr().unwrap().to_string();
        let (sent, accepted) = tokio::join!(unblock_at(&addr), maind.accept());
        sent.unwrap();
        let mut got = Vec::new();
        accepted.unwrap().0.read_to_end(&mut got).await.unwrap();
        assert_eq!(got, remoting::unblock());
    }

    #[tokio::test]
    async fn starts_unblocked_without_the_microphone() {
        let heard = watch::Sender::new(false);
        let (wr, mut rd) = tokio::io::duplex(1024);
        let holding = tokio::spawn(hold_block(wr, heard.subscribe()));
        let mut got = vec![0; remoting::unblock().len()];
        rd.read_exact(&mut got).await.unwrap();
        assert_eq!(got, remoting::unblock());
        holding.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn a_stalled_stream_ends_the_phrase() {
        let (tx, rx) = broadcast::channel(LIVE_BLOCKS);
        let tap = mpsc::unbounded_channel().0;
        let phrase = utterance(vec![0; 32_000], eou::Detector::new(&[]), rx, tap).await;
        assert_eq!(phrase.err().as_deref(), Some("stream stalled"));
        drop(tx);
    }
}
