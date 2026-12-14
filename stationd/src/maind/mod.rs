//! maind's local sockets: the activation spotter's events on :9875 and the
//! microphone stream on :9850. stationd sends on :9875 only in `own`
//! mode: BLOCK while it hears the microphone itself, UNBLOCK otherwise, and
//! the speaker's directives in place of aliced.

use std::future::Future;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use futures_util::future::BoxFuture;
use tokio::io::{AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::{broadcast, mpsc, watch};

use crate::brain::Brain;
use crate::capture::Capture;
use crate::device::is_stationd_action;
use crate::eou;
use crate::journal::log;
use crate::proto::Directive;
use crate::wake;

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
const SEND_TIMEOUT: Duration = Duration::from_secs(3);
/// maind answers a frame within milliseconds.
const QUIET: Duration = Duration::from_millis(300);
/// How often `STATIOND_PULSE` is touched while the runtime hears the
/// microphone: S96stationd restarts a stationd whose pulse stops, and
/// S95nomaind rolls back to maind when restarts do not bring it back.
const PULSE_EVERY: Duration = Duration::from_secs(30);
const PULSE_WRITE: Duration = Duration::from_secs(5);
/// The audio around an own wake word that asr-golos must find it in: the
/// hit comes about as the word ends. Measured best on Golos farfield
/// (75/76 hits kept, none of 34 false ones) over [-2 s, +0.5 s] (71/76).
pub const CONFIRM_BEFORE: Duration = Duration::from_millis(1200);
const CONFIRM_AFTER: Duration = Duration::from_millis(300);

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
    /// The word asr-golos must find around the hit.
    pub confirm: Option<Confirm>,
    /// Whether that word was found, told while the phrase is heard: a
    /// false one is dropped before anything is answered.
    pub verdict: Option<BoxFuture<'static, bool>>,
    /// Started by the action button: while busy, it stops instead.
    pub button: bool,
}

/// The own wake word asr-golos must hear in `clip`, the audio around it.
pub struct Confirm {
    pub word: String,
    /// All the ring holds before the hit in its first block, then
    /// [`CONFIRM_AFTER`]; asr-golos hears [`CONFIRM_BEFORE`] of it.
    pub clip: mpsc::UnboundedReceiver<Arc<[i16]>>,
    pub verifier: Option<Arc<wake::Verifier>>,
    /// Held until confirmed, as when stationd sounds and its own answer
    /// may say the word: cutting it off is not undone.
    pub first: bool,
}

/// `platform.own`: the wake words stationd hears itself, and the action
/// button, in place of maind's spotter.
pub struct OwnWake {
    /// Each model with whether its word needs confirming.
    pub models: Vec<(wake::Model, bool)>,
    pub mute: Arc<crate::platform::MicMute>,
    pub button: mpsc::UnboundedReceiver<()>,
    /// The command model, run only while [`crate::voice::Sounding::heeding`],
    /// and where its words go.
    pub commands: Option<(wake::Model, mpsc::UnboundedSender<String>)>,
}

/// What started a spot.
enum Cause {
    Maind(String),
    Own(wake::Heard),
    Button,
}

/// What becomes of each wake word.
pub enum Listener {
    /// Heard and logged next to the Uniproxy request of the same word.
    Shadow {
        brain: Arc<Brain>,
        capture: Option<Arc<Capture>>,
    },
    /// Handed over to be answered; aliced is blocked while the microphone
    /// is heard. A playing player is turned down for the phrase; while
    /// stationd sounds, its own wake word needs confirming.
    Own(mpsc::UnboundedSender<Spot>, Arc<crate::voice::Sounding>),
    /// Only passed to the own spotters (`stationd --wake-shadow`).
    Watch,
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

/// maind's spots for the own spotters of `voice.wake_shadow`.
type Spotted = Option<std::sync::mpsc::Sender<(String, Instant)>>;

/// Follows both sockets for good; `wake` models only log how they agree
/// with maind's spotter. With `own`, maind's spots are left aside.
pub async fn run(listener: Listener, wake: Vec<wake::Model>, own: Option<OwnWake>) {
    run_at(MIC, REMOTING, listener, wake, own).await
}

async fn run_at(
    mic_addr: &str,
    remoting: &str,
    listener: Listener,
    wake: Vec<wake::Model>,
    own: Option<OwnWake>,
) {
    let mic = Arc::new(Mutex::new(Mic {
        ring: mic::Ring::default(),
        live: broadcast::channel(LIVE_BLOCKS).0,
    }));
    let spotted: Spotted =
        (!wake.is_empty()).then(|| wake::shadow(wake, lock(&mic).live.subscribe()));
    let listener = Arc::new(listener);
    let heard = Arc::new(watch::Sender::new(false));
    let maind_spots = own.is_none();
    if let Some(path) = std::env::var_os("STATIOND_PULSE") {
        tokio::spawn(keep_pulse(PathBuf::from(path), lock(&mic).live.subscribe()));
    }
    if let Some(own) = own {
        tokio::spawn(own_spots(own, mic.clone(), listener.clone()));
    }
    tokio::join!(
        keep_connected(mic_addr, |s| hear(s, mic.clone(), heard.clone())),
        keep_connected(remoting, |s| spot(
            s,
            mic.clone(),
            listener.clone(),
            heard.subscribe(),
            spotted.clone(),
            maind_spots,
        )),
    );
}

/// Sends UNBLOCK once, so that aliced answers again.
pub async fn unblock() -> std::io::Result<()> {
    send_at(REMOTING, &remoting::unblock()).await
}

/// Carries out each batch of `pushes` on maind's DirectiveSequencer, which
/// aliced would do on a Uniproxy push; stationd's own actions are skipped.
/// With `own`, stationd sets the volume and plays the streams itself instead.
pub async fn execute(
    pushes: broadcast::Receiver<Vec<Directive>>,
    own: Option<(Arc<crate::platform::Volume>, Arc<crate::platform::Player>)>,
) {
    execute_at(REMOTING, pushes, own).await
}

async fn execute_at(
    addr: &str,
    mut pushes: broadcast::Receiver<Vec<Directive>>,
    own: Option<(Arc<crate::platform::Volume>, Arc<crate::platform::Player>)>,
) {
    loop {
        let mut directives = match pushes.recv().await {
            Ok(directives) => directives,
            Err(broadcast::error::RecvError::Lagged(n)) => {
                log(format_args!("maind directives: {n} batches lost"));
                continue;
            }
            Err(broadcast::error::RecvError::Closed) => return,
        };
        directives.retain(|d| !is_stationd_action(d));
        if let Some((volume, player)) = &own {
            directives.retain(|d| {
                let (what, done) = match volume.carry_out(d) {
                    Some(done) => ("volume", done),
                    None => match player.carry_out(d) {
                        Some(done) => ("player", done),
                        None => return true,
                    },
                };
                match done {
                    Ok(()) => log(format_args!("{what}: {}", d.name)),
                    Err(err) => log(format_args!("{what}: {}: {err:#}", d.name)),
                }
                false
            });
        }
        if directives.is_empty() {
            continue;
        }
        let names: Vec<&str> = directives.iter().map(|d| d.name.as_str()).collect();
        match send_at(addr, &remoting::add_directives(&directives)).await {
            Ok(()) => log(format_args!("maind directives {}", names.join(", "))),
            Err(err) => log(format_args!("maind directives {}: {err}", names.join(", "))),
        }
    }
}

/// One frame on a connection of its own, left open until maind goes quiet.
/// Half-closed, maind drops about every other frame unread; closed with
/// its replies unread, the connection is reset and the frame lost with it.
async fn send_at(addr: &str, frame: &[u8]) -> std::io::Result<()> {
    let send = async {
        let mut stream = TcpStream::connect(addr).await?;
        stream.write_all(frame).await?;
        Ok::<_, std::io::Error>(stream)
    };
    let stream = tokio::time::timeout(SEND_TIMEOUT, send)
        .await
        .map_err(|_| std::io::Error::other(format!("{addr}: timed out")))??;
    tokio::spawn(drain(stream));
    Ok(())
}

/// Reads maind's replies until it has said nothing for [`QUIET`].
async fn drain(mut stream: TcpStream) {
    let mut buf = [0; 1024];
    let read = async {
        while let Ok(Ok(n)) = tokio::time::timeout(QUIET, stream.read(&mut buf)).await
            && n > 0
        {}
    };
    let _ = tokio::time::timeout(SEND_TIMEOUT, read).await;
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
    spotted: Spotted,
    take_spots: bool,
) -> std::io::Result<()> {
    let (mut rd, wr) = stream.into_split();
    let reading = async {
        while let Some(env) = frame::read(&mut rd).await? {
            let remoting::Event::Spotted(word) = remoting::parse(&env) else {
                continue;
            };
            if let Some(spotted) = &spotted {
                // Closed only if the wake thread could not start; that was logged.
                let _ = spotted.send((word.clone(), Instant::now()));
            }
            if take_spots {
                take(Cause::Maind(word), &mic, &listener);
            }
        }
        Ok(())
    };
    match *listener {
        Listener::Own(..) => tokio::select! {
            r = reading => r,
            r = hold_block(wr, heard) => r,
        },
        Listener::Shadow { .. } | Listener::Watch => reading.await,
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

/// Hands the own detector's words and the action button over as spots.
async fn own_spots(own: OwnWake, mic: Shared, listener: Arc<Listener>) {
    let OwnWake {
        models,
        mute,
        mut button,
        commands,
    } = own;
    if let (Some((model, words)), Listener::Own(_, sounding)) = (commands, &*listener) {
        let (mute, sounding) = (mute.clone(), sounding.clone());
        let live = lock(&mic).live.subscribe();
        let off = move || mute.muted() || sounding.heeding().is_none();
        let mut heard = wake::listen(vec![(model, false)], live, off);
        tokio::spawn(async move {
            while let Some(heard) = heard.recv().await {
                if words.send(heard.word).is_err() {
                    return;
                }
            }
        });
    }
    let live = lock(&mic).live.subscribe();
    let mut heard = wake::listen(models, live, move || mute.muted());
    loop {
        let cause = tokio::select! {
            Some(word) = heard.recv() => Cause::Own(word),
            Some(()) = button.recv() => Cause::Button,
            else => return,
        };
        take(cause, &mic, &listener);
    }
}

fn take(cause: Cause, mic: &Shared, listener: &Listener) {
    let at = Instant::now();
    if let Listener::Watch = listener {
        return;
    }
    let (pre_roll, before, live, after) = {
        let m = lock(mic);
        (
            m.ring.available(at),
            m.ring.tail(mic::KEEP),
            m.live.subscribe(),
            m.live.subscribe(),
        )
    };
    let mut eou = eou::Detector::new(&before);
    if let Listener::Own(_, sounding) = listener
        && sounding.playing.load(Ordering::Relaxed)
    {
        eou = eou.ducked();
    }
    if let Listener::Own(_, sounding) = listener
        && sounding.heeding() == Some(crate::voice::Heeding::Ring)
    {
        eou = eou.after_ring();
    }
    let ms = pre_roll.as_millis();
    let room = eou.room();
    let what = match &cause {
        Cause::Maind(word) => format!("spotted «{word}»"),
        Cause::Own(heard) => format!("heard «{}»", heard.word),
        Cause::Button => "action button".into(),
    };
    log(format_args!("{what}, pre-roll {ms} ms, room {room:.0} dB"));
    if pre_roll.is_zero() {
        return;
    }
    let confirm = match &cause {
        Cause::Own(heard) => Some(Confirm {
            word: heard.word.clone(),
            clip: clip(before.clone(), after),
            verifier: heard.verifier.clone(),
            first: heard.confirm || busy(listener),
        }),
        _ => None,
    };
    let (tap, audio) = mpsc::unbounded_channel();
    let phrase = utterance(before, eou, live, tap);
    match listener {
        Listener::Shadow { brain, capture } => {
            tokio::spawn(shadow::compare(brain.clone(), capture.clone(), at, phrase));
        }
        Listener::Watch => {}
        Listener::Own(spots, _) => {
            // Closed only when stationd is going down.
            let _ = spots.send(Spot {
                phrase: Box::pin(phrase),
                audio,
                confirm,
                verdict: None,
                button: matches!(cause, Cause::Button),
            });
        }
    }
}

/// stationd's answer, ring or player may say the wake word itself; the
/// echo canceller of maind or vqe-capture does not always take it out.
/// A phrase still being answered would be lost to a false word too.
fn busy(listener: &Listener) -> bool {
    matches!(listener, Listener::Own(_, sounding) if sounding.busy())
}

/// `before`, then [`CONFIRM_AFTER`] of `live`.
fn clip(
    before: Vec<i16>,
    mut live: broadcast::Receiver<Arc<[i16]>>,
) -> mpsc::UnboundedReceiver<Arc<[i16]>> {
    let (tx, clip) = mpsc::unbounded_channel();
    let _ = tx.send(before.into());
    tokio::spawn(async move {
        let mut left = eou::samples(CONFIRM_AFTER);
        while left > 0 {
            let Ok(Ok(block)) = tokio::time::timeout(STALL, live.recv()).await else {
                return;
            };
            left = left.saturating_sub(block.len());
            if tx.send(block).is_err() {
                return;
            }
        }
    });
    clip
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
    let result = async {
        while let Some(env) = frame::read(&mut stream).await? {
            let block = mic::samples(&env).map_err(std::io::Error::other)?;
            if let Some(block) = block {
                heard.send_if_modified(|h| !std::mem::replace(h, true));
                let paused = {
                    let mut m = lock(&mic);
                    let paused = m.ring.push(&block, Instant::now());
                    // No phrase being taken is no receiver; that is not an error.
                    let _ = m.live.send(block.into());
                    paused
                };
                if paused {
                    log(format_args!("maind {MIC}: stream paused, audio dropped"));
                }
            }
        }
        Ok(())
    }
    .await;
    lock(&mic).ring.clear();
    heard.send_if_modified(|h| std::mem::replace(h, false));
    result
}

/// Touches `path` every [`PULSE_EVERY`] in which the microphone's blocks
/// reached this task. It runs beside the wake spotter's tasks, not on the
/// socket that reads the stream: a stalled runtime stops it.
async fn keep_pulse(path: PathBuf, mut live: broadcast::Receiver<Arc<[i16]>>) {
    loop {
        tokio::time::sleep(PULSE_EVERY).await;
        let Some(heard) = heard_since(&mut live) else {
            return;
        };
        if !heard {
            continue;
        }
        match tokio::time::timeout(PULSE_WRITE, tokio::fs::write(&path, b"")).await {
            Ok(Ok(())) => {}
            Ok(Err(err)) => log(format_args!("pulse {}: {err}", path.display())),
            Err(_) => log(format_args!("pulse {}: timed out", path.display())),
        }
    }
}

/// Whether any block came since the last call, all of them taken; `None`
/// once the stream's sender is gone.
fn heard_since(live: &mut broadcast::Receiver<Arc<[i16]>>) -> Option<bool> {
    let mut heard = false;
    loop {
        match live.try_recv() {
            Ok(_) | Err(broadcast::error::TryRecvError::Lagged(_)) => heard = true,
            Err(broadcast::error::TryRecvError::Empty) => return Some(heard),
            Err(broadcast::error::TryRecvError::Closed) => return None,
        }
    }
}

fn lock(mic: &Shared) -> std::sync::MutexGuard<'_, Mic> {
    mic.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::speech::convert::ogg_to_pcm;

    #[test]
    fn the_pulse_needs_blocks_since_the_last_beat() {
        let (tx, mut live) = broadcast::channel::<Arc<[i16]>>(2);
        assert_eq!(heard_since(&mut live), Some(false));
        for _ in 0..5 {
            tx.send(Arc::from(&[0i16; 4][..])).unwrap();
        }
        assert_eq!(heard_since(&mut live), Some(true), "lagging is hearing too");
        assert_eq!(heard_since(&mut live), Some(false));
        drop(tx);
        assert_eq!(heard_since(&mut live), None);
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

    fn own_spot(sounding: Arc<crate::voice::Sounding>) -> Spot {
        let mic: Shared = Arc::new(Mutex::new(Mic {
            ring: mic::Ring::default(),
            live: broadcast::channel(LIVE_BLOCKS).0,
        }));
        lock(&mic).ring.push(&[0; 512], Instant::now());
        let (tx, mut rx) = mpsc::unbounded_channel();
        let word = wake::Heard {
            word: "алиса".into(),
            confirm: false,
            verifier: None,
        };
        take(Cause::Own(word), &mic, &Listener::Own(tx, sounding));
        rx.try_recv().unwrap()
    }

    #[tokio::test]
    async fn confirms_every_own_word_first_while_stationd_sounds() {
        let idle = own_spot(Arc::default()).confirm.unwrap();
        assert_eq!((idle.word.as_str(), idle.first), ("алиса", false));
        let playing = crate::voice::Sounding::default();
        playing.playing.store(true, Ordering::Relaxed);
        let mut busy = own_spot(Arc::new(playing)).confirm.unwrap();
        assert!(busy.first);
        let before = busy.clip.recv().await.unwrap();
        assert_eq!(before.len(), 512, "all the ring holds");
    }

    /// The command words heard over `live` blocks, with the player playing
    /// or not.
    async fn commands_heard(playing: bool) -> Vec<String> {
        let mic: Shared = Arc::new(Mutex::new(Mic {
            ring: mic::Ring::default(),
            live: broadcast::channel(LIVE_BLOCKS).0,
        }));
        let sounding = Arc::new(crate::voice::Sounding::default());
        sounding.playing.store(playing, Ordering::Relaxed);
        let (spots, _spotted) = mpsc::unbounded_channel();
        let (words, mut heard) = mpsc::unbounded_channel();
        let (_button, button) = mpsc::unbounded_channel();
        let own = OwnWake {
            models: Vec::new(),
            mute: Arc::default(),
            button,
            commands: Some((wake::Model::hears_all(), words)),
        };
        let listener = Arc::new(Listener::Own(spots, sounding));
        let task = tokio::spawn(own_spots(own, mic.clone(), listener));
        tokio::time::sleep(Duration::from_millis(50)).await;
        for _ in 0..20 {
            let _ = lock(&mic).live.send(Arc::from(vec![1000i16; 512]));
        }
        let mut got = Vec::new();
        while let Ok(Some(word)) =
            tokio::time::timeout(Duration::from_millis(300), heard.recv()).await
        {
            got.push(word);
        }
        task.abort();
        got
    }

    #[tokio::test]
    async fn hears_commands_only_while_stationd_plays() {
        assert_eq!(commands_heard(true).await, ["алиса"]);
        assert!(commands_heard(false).await.is_empty());
    }

    /// The spots `run_at` hands over when maind's spotter says «алиса»
    /// while the microphone streams; own ones are told by their `confirm`.
    async fn spots_with(own: bool) -> Vec<Spot> {
        use tokio::net::TcpListener;
        let mic = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let maind = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mic_addr = mic.local_addr().unwrap().to_string();
        let maind_addr = maind.local_addr().unwrap().to_string();
        let streaming = Arc::new(tokio::sync::Notify::new());
        let streamed = streaming.clone();
        let serve_mic = tokio::spawn(async move {
            let (mut s, _) = mic.accept().await.unwrap();
            for i in 0..u32::MAX {
                s.write_all(include_bytes!("fixtures/vqe_capture.bin"))
                    .await
                    .unwrap();
                if i == 30 {
                    streamed.notify_one();
                }
                tokio::time::sleep(Duration::from_millis(4)).await;
            }
        });
        let serve_maind = tokio::spawn(async move {
            let (mut s, _) = maind.accept().await.unwrap();
            streaming.notified().await;
            s.write_all(&remoting::spotted_alisa()).await.unwrap();
            std::future::pending::<()>().await;
        });
        let (tx, mut rx) = mpsc::unbounded_channel();
        let (_button, button) = mpsc::unbounded_channel();
        let own = own.then(|| OwnWake {
            models: vec![(wake::Model::hears_all(), true)],
            mute: Arc::default(),
            button,
            commands: None,
        });
        let running = tokio::spawn(async move {
            run_at(
                &mic_addr,
                &maind_addr,
                Listener::Own(tx, Arc::default()),
                Vec::new(),
                own,
            )
            .await
        });
        let mut spots = Vec::new();
        let _ = tokio::time::timeout(Duration::from_secs(2), async {
            while let Some(spot) = rx.recv().await {
                spots.push(spot);
            }
        })
        .await;
        for task in [running, serve_mic, serve_maind] {
            task.abort();
        }
        spots
    }

    #[tokio::test]
    async fn platform_own_hears_itself_not_maind() {
        let maind = spots_with(false).await;
        assert!(maind.iter().any(|s| s.confirm.is_none()));
        let own = spots_with(true).await;
        assert!(!own.is_empty());
        assert!(own.iter().all(|s| s.confirm.is_some()));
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
        let unblock = remoting::unblock();
        let (sent, accepted) = tokio::join!(send_at(&addr, &unblock), maind.accept());
        sent.unwrap();
        let mut got = Vec::new();
        accepted.unwrap().0.read_to_end(&mut got).await.unwrap();
        assert_eq!(got, remoting::unblock());
    }

    #[tokio::test]
    async fn executes_pushes_but_not_stationd_actions() {
        use crate::device::{ring_directive, sound_set_level_directive};
        let maind = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = maind.local_addr().unwrap().to_string();
        let (push, pushes) = broadcast::channel(4);
        push.send(vec![ring_directive(false, "")]).unwrap();
        push.send(vec![ring_directive(true, ""), sound_set_level_directive(4)])
            .unwrap();
        drop(push);
        let (_, accepted) = tokio::join!(execute_at(&addr, pushes, None), maind.accept());
        let mut got = Vec::new();
        accepted.unwrap().0.read_to_end(&mut got).await.unwrap();
        let env = <frame::Envelope as prost::Message>::decode(&got[4..]).unwrap();
        assert_eq!(env.kind, remoting::TYPE_REMOTING);
        let payload = String::from_utf8_lossy(&env.payload);
        assert!(payload.contains("sound_set_level"), "{payload}");
        assert!(!payload.contains(crate::device::RING_ACTION), "{payload}");
    }

    #[tokio::test]
    async fn a_sent_frame_stays_open_for_maind_replies() {
        let maind = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = maind.local_addr().unwrap().to_string();
        let (sent, accepted) = tokio::join!(send_at(&addr, b"frame"), maind.accept());
        sent.unwrap();
        let mut conn = accepted.unwrap().0;
        let mut got = [0; 5];
        conn.read_exact(&mut got).await.unwrap();
        assert_eq!(&got, b"frame");
        let mut more = [0; 1];
        let eof = tokio::time::timeout(Duration::from_millis(100), conn.read(&mut more)).await;
        assert!(eof.is_err(), "not half-closed: {eof:?}");
        // A reply to a closed socket resets it; the next write then fails.
        for _ in 0..3 {
            tokio::time::sleep(Duration::from_millis(30)).await;
            conn.write_all(b"reply").await.unwrap();
        }
        let mut rest = Vec::new();
        conn.read_to_end(&mut rest).await.unwrap();
        assert!(rest.is_empty());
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
