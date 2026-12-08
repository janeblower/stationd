//! maind's local sockets: the activation spotter's events on :9875 and the
//! microphone stream on :9850. stationd only listens; it sends nothing on
//! :9875.

use std::future::Future;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;
use tokio::sync::broadcast;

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

/// The microphone: its last seconds, and each block as it comes.
struct Mic {
    ring: mic::Ring,
    live: broadcast::Sender<Arc<[i16]>>,
}

type Shared = Arc<Mutex<Mic>>;

/// What was said after the wake word.
pub struct Phrase {
    /// 16 kHz mono, from [`PRE_ROLL`] before the wake event.
    pub pcm: Vec<i16>,
    pub end: eou::End,
    /// Audio taken after the wake event.
    pub listened: Duration,
    pub speech: Duration,
}

/// Follows both sockets for good. Each activation phrase is logged and
/// heard in shadow next to the Uniproxy request of the same word.
pub async fn run(brain: Arc<Brain>, capture: Option<Arc<Capture>>) {
    let mic = Arc::new(Mutex::new(Mic {
        ring: mic::Ring::default(),
        live: broadcast::channel(LIVE_BLOCKS).0,
    }));
    tokio::join!(
        keep_connected(MIC, |s| hear(s, mic.clone())),
        keep_connected(REMOTING, |s| spot(
            s,
            mic.clone(),
            brain.clone(),
            capture.clone()
        )),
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

async fn spot(
    mut stream: TcpStream,
    mic: Shared,
    brain: Arc<Brain>,
    capture: Option<Arc<Capture>>,
) -> std::io::Result<()> {
    while let Some(env) = frame::read(&mut stream).await? {
        if let remoting::Event::Spotted(phrase) = remoting::parse(&env) {
            let at = Instant::now();
            let (pre_roll, before, live) = {
                let m = lock(&mic);
                (
                    m.ring.available(at),
                    m.ring.tail(mic::KEEP),
                    m.live.subscribe(),
                )
            };
            let ms = pre_roll.as_millis();
            log(format_args!("spotted «{phrase}», pre-roll {ms} ms"));
            if !pre_roll.is_zero() {
                let phrase = utterance(before, live);
                tokio::spawn(shadow::compare(brain.clone(), capture.clone(), at, phrase));
            }
        }
    }
    Ok(())
}

/// The phrase after the wake word: the end of `before`, the audio up to
/// the word, and `live` up to the end of speech.
async fn utterance(
    before: Vec<i16>,
    mut live: broadcast::Receiver<Arc<[i16]>>,
) -> Result<Phrase, String> {
    let mut eou = eou::Detector::new(&before);
    let start = before.len().saturating_sub(eou::samples(PRE_ROLL));
    let mut pcm = before[start..].to_vec();
    loop {
        let block = match tokio::time::timeout(STALL, live.recv()).await {
            Ok(Ok(block)) => block,
            Ok(Err(err)) => return Err(err.to_string()),
            Err(_) => return Err("stream stalled".into()),
        };
        pcm.extend_from_slice(&block);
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

async fn hear(mut stream: TcpStream, mic: Shared) -> std::io::Result<()> {
    stream.write_all(&mic::subscribe()).await?;
    let result = async {
        while let Some(env) = frame::read(&mut stream).await? {
            let block = mic::samples(&env).map_err(std::io::Error::other)?;
            if let Some(block) = block {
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
    result
}

fn lock(mic: &Shared) -> std::sync::MutexGuard<'_, Mic> {
    mic.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::speech::convert::ogg_to_pcm;

    #[tokio::test]
    async fn takes_the_phrase_from_the_stream() {
        let ogg = include_bytes!("../eou/fixtures/quiet_command.ogg");
        let pcm = ogg_to_pcm(ogg, mic::SAMPLE_RATE).unwrap();
        let (before, after) = pcm.split_at(eou::samples(mic::KEEP));
        let (tx, rx) = broadcast::channel(LIVE_BLOCKS);
        let phrase = tokio::spawn(utterance(before.to_vec(), rx));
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
    }

    #[tokio::test(start_paused = true)]
    async fn a_stalled_stream_ends_the_phrase() {
        let (tx, rx) = broadcast::channel(LIVE_BLOCKS);
        let phrase = utterance(vec![0; 32_000], rx).await;
        assert_eq!(phrase.err().as_deref(), Some("stream stalled"));
        drop(tx);
    }
}
