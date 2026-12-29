//! Music, radio and noise.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, anyhow};
use reqwest::{Client, Url};
use stationd_core::{By, Noise, Now, PlayerEvent, Profile, Rewind, Source, Stream, What};
use stationd_helpers::gate::Gate;
use stationd_helpers::journal::log;
use stationd_helpers::{http, lock};
use tokio::runtime::Handle;
use tokio::sync::{broadcast, mpsc, watch};
use tokio::task::{AbortHandle, spawn_blocking};

use crate::aplay::Device;
use crate::decode::Decoder;
use crate::fetch::Pipe;
use crate::shape::{CHANNELS, RATE, Settings, Shaper};
use crate::{fetch, hls, noise};

/// Pieces of a file fetched ahead of the decoder: a few HLS segments.
const FETCHED_AHEAD: usize = 4;
/// Decoded packets ahead of `aplay`, 20–40 ms each.
const DECODED_AHEAD: usize = 4;
const NOISE_PIECE_MS: u64 = 100;

const NOTHING_PLAYS: &str = "Сейчас ничего не играет";

/// Music, radio, noise: one stream at a time, through the softvol.
pub struct Player {
    device: Device,
    gate: Gate,
    client: Client,
    /// A button's thread is not the runtime's.
    rt: Handle,
    settings: watch::Sender<Settings>,
    shared: Arc<Shared>,
}

struct Shared {
    track: Mutex<Option<Track>>,
    events: broadcast::Sender<PlayerEvent>,
}

/// The stream last begun, until it ends or is stopped.
struct Track {
    stream: Stream,
    by: By,
    at: Arc<Position>,
    /// `None` while paused.
    running: Option<Running>,
}

/// Where a stream is, as its own task sees it.
#[derive(Default)]
struct Position {
    ms: AtomicU64,
    /// It has no start to count from: it can only be joined anew.
    endless: AtomicBool,
    /// Its `Started` was told.
    started: AtomicBool,
}

/// Dropped, it stops the sound at once.
struct Running(AbortHandle);

impl Drop for Running {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl Player {
    /// # Panics
    /// Outside a tokio runtime.
    pub fn new(p: &'static Profile, gate: Gate) -> Arc<Self> {
        Self::on(Device::new(&p.speaker.play, RATE, CHANNELS), gate)
    }

    fn on(device: Device, gate: Gate) -> Arc<Self> {
        let settings = Settings {
            bands: [0.0; 5],
            speed: 1.0,
        };
        Arc::new(Self {
            device,
            gate,
            client: http::streaming().build().unwrap_or_default(),
            rt: Handle::current(),
            settings: watch::channel(settings).0,
            shared: Arc::new(Shared {
                track: Mutex::default(),
                events: broadcast::channel(64).0,
            }),
        })
    }

    /// Only a bad address fails here; a stream that does not open is a
    /// `Failed` event.
    pub fn play(&self, s: Stream, by: By) -> Result<(), String> {
        if let Source::Url { url, .. } = &s.source
            && !Url::parse(url).is_ok_and(|url| matches!(url.scheme(), "http" | "https"))
        {
            return Err("Неверный адрес потока".into());
        }
        self.speed(s.speed);
        let mut track = lock(&self.shared.track);
        if let Some(old) = track.take().filter(|old| old.stream.id != s.id) {
            self.shared.tell(&old, What::Stopped);
        }
        let at_ms = s.offset_ms;
        *track = Some(self.begin(s, by, at_ms, false));
        Ok(())
    }

    pub fn pause(&self) {
        if let Some(track) = lock(&self.shared.track).as_mut()
            && track.running.take().is_some()
        {
            self.shared.tell(track, What::Paused);
        }
    }

    /// Goes on where the stream was, a live one at its edge. Fails when
    /// nothing is paused.
    pub fn resume(&self) -> Result<(), String> {
        let mut track = lock(&self.shared.track);
        let paused = track.take().ok_or("Нечего продолжать")?;
        *track = Some(if paused.running.is_some() {
            paused
        } else {
            let at_ms = paused.at.resume_ms();
            self.begin(paused.stream, paused.by, at_ms, false)
        });
        Ok(())
    }

    pub fn stop(&self) {
        if let Some(track) = lock(&self.shared.track).take() {
            self.shared.tell(&track, What::Stopped);
        }
    }

    /// Fails when the stream has no positions. A paused one plays on.
    pub fn rewind(&self, r: Rewind) -> Result<(), String> {
        let mut track = lock(&self.shared.track);
        let old = track.as_ref().ok_or(NOTHING_PLAYS)?;
        if !old.seekable() {
            return Err("Эту запись нельзя перемотать".into());
        }
        let at = old.at.ms.load(Ordering::Relaxed);
        let to = match r {
            Rewind::Forward(ms) => at.saturating_add(ms),
            Rewind::Back(ms) => at.saturating_sub(ms),
            Rewind::To(ms) => ms,
        };
        let started = old.running.is_some() && old.at.started.load(Ordering::Relaxed);
        if let Some(old) = track.take() {
            *track = Some(self.begin(old.stream, old.by, to, started));
        }
        Ok(())
    }

    /// Of this stream; the next one brings its own.
    pub fn speed(&self, speed: f64) {
        self.settings.send_modify(|s| s.speed = speed);
    }

    /// dB of the bands, of this stream and the next ones.
    pub fn equalizer(&self, bands: [f64; 5]) {
        self.settings.send_modify(|s| s.bands = bands);
    }

    pub fn now(&self) -> Option<Now> {
        let track = lock(&self.shared.track);
        let track = track.as_ref()?;
        Some(Now {
            id: track.stream.id.clone(),
            title: track.stream.title.clone(),
            subtitle: track.stream.subtitle.clone(),
            by: track.by,
            playing: track.running.is_some(),
            position_ms: track.at.ms.load(Ordering::Relaxed),
            duration_ms: track.stream.duration_ms,
            seekable: track.seekable(),
        })
    }

    /// Everything but `NextAsked` and `PreviousAsked`. `Started` is the first
    /// sound after a play or a resume, not after a seek.
    pub fn events(&self) -> broadcast::Receiver<PlayerEvent> {
        self.shared.events.subscribe()
    }

    /// `started`: a seek in a stream that sounds is no new start.
    fn begin(&self, stream: Stream, by: By, at_ms: u64, started: bool) -> Track {
        let at = Arc::new(Position {
            ms: AtomicU64::new(at_ms),
            started: AtomicBool::new(started),
            ..Position::default()
        });
        let client = match by {
            By::Cloud => self.gate.media().clone(),
            _ => self.client.clone(),
        };
        let take = Take {
            shared: self.shared.clone(),
            device: self.device.clone(),
            client,
            source: stream.source.clone(),
            shaper: Shaper::new(stream.gain_db, self.settings.subscribe()),
            at: at.clone(),
        };
        let running = Running(self.rt.spawn(take.run()).abort_handle());
        Track {
            stream,
            by,
            at,
            running: Some(running),
        }
    }
}

impl Track {
    fn seekable(&self) -> bool {
        matches!(self.stream.source, Source::Url { .. }) && !self.at.endless.load(Ordering::Relaxed)
    }
}

impl Position {
    fn resume_ms(&self) -> u64 {
        if self.endless.load(Ordering::Relaxed) {
            0
        } else {
            self.ms.load(Ordering::Relaxed)
        }
    }
}

impl Shared {
    fn tell(&self, track: &Track, what: What) {
        log(format_args!("player: {} {what:?}", track.stream.id));
        let _ = self.events.send(PlayerEvent {
            id: track.stream.id.clone(),
            by: track.by,
            what,
        });
    }

    /// Tells it of the track at `at`, unless it was paused or replaced while
    /// its task went on.
    fn tell_of(&self, at: &Arc<Position>, what: What) {
        let mut track = lock(&self.track);
        let runs = |t: &&Track| t.running.is_some() && Arc::ptr_eq(&t.at, at);
        let Some(running) = track.as_ref().filter(runs) else {
            return;
        };
        let over = matches!(what, What::Ended | What::Failed(_));
        self.tell(running, what);
        if over {
            *track = None;
        }
    }
}

/// Stereo at [`RATE`] and where it is in the stream, if the stream tells.
type Shaped = (Vec<i16>, Option<u64>);

/// A stream from one place in it to its end.
struct Take {
    shared: Arc<Shared>,
    device: Device,
    client: Client,
    source: Source,
    shaper: Shaper,
    at: Arc<Position>,
}

impl Take {
    async fn run(self) {
        let (shared, at) = (self.shared.clone(), self.at.clone());
        let what = match self.play().await {
            Ok(()) => What::Ended,
            Err(err) => What::Failed(format!("{err:#}")),
        };
        shared.tell_of(&at, what);
    }

    async fn play(self) -> Result<()> {
        let (tx, pieces) = mpsc::channel(DECODED_AHEAD);
        let sounded = sound(&self.shared, &self.device, &self.at, pieces);
        let made = make(self.client, self.source, self.shaper, &self.at, tx);
        let (sounded, made) = tokio::join!(sounded, made);
        match (sounded?, made) {
            (true, Ok(())) => Ok(()),
            // A stream lost on the way has played.
            (true, Err(err)) => {
                log(format_args!("player: {err:#}"));
                Ok(())
            }
            (false, made) => Err(made.err().unwrap_or_else(|| anyhow!("no sound in it"))),
        }
    }
}

/// Sends the shaped sound of the source to `tx` until it ends or nobody
/// listens.
async fn make(
    client: Client,
    source: Source,
    shaper: Shaper,
    at: &Position,
    tx: mpsc::Sender<Shaped>,
) -> Result<()> {
    let (url, hls) = match source {
        Source::Url { url, hls } => (url.parse()?, hls),
        Source::Noise(kind) => {
            let made = spawn_blocking(move || make_noise(kind, shaper, &tx));
            return made.await.context("noise");
        }
    };
    let start = at.ms.load(Ordering::Relaxed);
    let (bytes, rx) = mpsc::channel(FETCHED_AHEAD);
    let decoded = spawn_blocking(move || decode(Pipe::new(rx), start, shaper, &tx));
    let fetched = if hls {
        hls::audio(client, url, bytes, &at.endless).await
    } else {
        fetch::file(client, url, bytes, &at.endless).await
    };
    // Why the bytes ended says more than what the decoder made of it.
    let decoded = decoded.await.context("decoder")?;
    fetched.and(decoded)
}

/// Plays the pieces; false if there was none.
async fn sound(
    shared: &Shared,
    device: &Device,
    at: &Arc<Position>,
    mut pieces: mpsc::Receiver<Shaped>,
) -> Result<bool> {
    let Some(first) = pieces.recv().await else {
        return Ok(false);
    };
    let mut aplay = device.open()?;
    let mut next = Some(first);
    while let Some((stereo, ms)) = next {
        aplay.write(&stereo).await?;
        if !at.started.swap(true, Ordering::Relaxed) {
            shared.tell_of(at, What::Started);
        }
        if let Some(ms) = ms {
            at.ms.store(ms, Ordering::Relaxed);
        }
        next = pieces.recv().await;
    }
    aplay.finish().await?;
    Ok(true)
}

/// Decodes `source` from `start` on until it ends or nobody listens.
fn decode(source: Pipe, start: u64, mut shaper: Shaper, tx: &mpsc::Sender<Shaped>) -> Result<()> {
    let mut decoder = Decoder::new(source)?;
    while let Some(piece) = decoder.next(start)? {
        let stereo = shaper.run(&piece.pcm, piece.rate, piece.channels);
        if !stereo.is_empty() && tx.blocking_send((stereo, piece.at_ms)).is_err() {
            break;
        }
    }
    Ok(())
}

fn make_noise(kind: Noise, mut shaper: Shaper, tx: &mpsc::Sender<Shaped>) {
    let mut noise = noise::Generator::new(kind);
    let piece = (u64::from(noise::RATE) * NOISE_PIECE_MS / 1000) as usize;
    for ms in (0..).step_by(NOISE_PIECE_MS as usize) {
        let stereo = shaper.run(&noise.chunk(piece), noise::RATE, 1);
        if tx.blocking_send((stereo, Some(ms))).is_err() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use wiremock::matchers::path;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;
    use crate::decode::tests::mp3;

    type Heard = Arc<Mutex<Vec<i16>>>;

    fn player() -> (Arc<Player>, broadcast::Receiver<PlayerEvent>, Heard) {
        let heard = Heard::default();
        let device = Device {
            heard: Some(heard.clone()),
            ..Device::new("", RATE, CHANNELS)
        };
        let player = Player::on(device, Gate::new());
        let events = player.events();
        (player, events, heard)
    }

    fn noise(id: &str) -> Stream {
        Stream::new(id, Source::Noise(Noise::Rain), "Дождь")
    }

    fn url(id: &str, url: String) -> Stream {
        Stream::new(id, Source::Url { url, hls: false }, "")
    }

    async fn next(events: &mut broadcast::Receiver<PlayerEvent>) -> (String, What) {
        let event = tokio::time::timeout(Duration::from_secs(10), events.recv());
        let event = event.await.expect("an event in time").unwrap();
        (event.id, event.what)
    }

    async fn served(file: Vec<u8>) -> MockServer {
        let server = MockServer::start().await;
        Mock::given(path("/a.mp3"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(file))
            .mount(&server)
            .await;
        server
    }

    #[tokio::test]
    async fn noise_plays_until_it_is_stopped() {
        let (player, mut events, heard) = player();
        player.play(noise("rain"), By::Skill).unwrap();
        assert_eq!(next(&mut events).await, ("rain".into(), What::Started));
        while player.now().unwrap().position_ms < 1_000 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        let now = player.now().unwrap();
        assert!(now.playing && !now.seekable && now.title == "Дождь");
        assert!(player.rewind(Rewind::To(0)).is_err());
        player.stop();
        assert_eq!(next(&mut events).await, ("rain".into(), What::Stopped));
        assert!(player.now().is_none() && player.resume().is_err());
        let heard = lock(&heard);
        assert!(heard.len() > 2 * 43_000, "{}", heard.len());
        let loud = heard.iter().map(|s| s.unsigned_abs()).max().unwrap();
        assert!((500..20_000).contains(&loud), "{loud}");
    }

    #[tokio::test]
    async fn a_file_plays_to_its_end_from_where_it_is_told() {
        let (player, mut events, heard) = player();
        let server = served(mp3(4)).await;
        let stream = Stream {
            offset_ms: 1_000,
            ..url("a", format!("{}/a.mp3", server.uri()))
        };
        player.play(stream, By::Cloud).unwrap();
        assert_eq!(next(&mut events).await, ("a".into(), What::Started));
        assert_eq!(next(&mut events).await, ("a".into(), What::Ended));
        assert!(player.now().is_none());
        let seconds = lock(&heard).len() as f64 / f64::from(RATE) / CHANNELS as f64;
        assert!((seconds - 3.0).abs() < 0.1, "{seconds}");
    }

    #[tokio::test]
    async fn a_stream_that_does_not_open_fails_once() {
        let (player, mut events, _) = player();
        let server = served(b"<html>".to_vec()).await;
        assert!(player.play(url("a", "nonsense".into()), By::Skill).is_err());
        assert!(player.now().is_none());
        for (page, why) in [("a.mp3", ""), ("gone", "HTTP 404")] {
            let stream = url(page, format!("{}/{page}", server.uri()));
            player.play(stream, By::Skill).unwrap();
            let (id, what) = next(&mut events).await;
            assert_eq!(id, page);
            assert!(
                matches!(&what, What::Failed(err) if err.starts_with(why)),
                "{what:?}"
            );
            assert!(player.now().is_none());
        }
        assert!(events.try_recv().is_err());
    }

    #[tokio::test]
    async fn pauses_seeks_and_another_stream_tell_what_happened() {
        let (player, mut events, _) = player();
        player.play(noise("a"), By::Skill).unwrap();
        assert_eq!(next(&mut events).await.1, What::Started);
        player.pause();
        player.pause();
        assert_eq!(next(&mut events).await.1, What::Paused);
        assert!(!player.now().unwrap().playing);
        let paused = lock(&player.shared.track).as_ref().map(|t| t.at.clone());
        player.shared.tell_of(&paused.unwrap(), What::Ended);
        assert!(player.now().is_some(), "too late to end it");
        player.resume().unwrap();
        player.resume().unwrap();
        assert_eq!(next(&mut events).await.1, What::Started);
        player.play(noise("a"), By::Skill).unwrap();
        assert_eq!(next(&mut events).await.1, What::Started, "the same id");
        player.play(noise("b"), By::Skill).unwrap();
        assert_eq!(next(&mut events).await, ("a".into(), What::Stopped));
        assert_eq!(next(&mut events).await, ("b".into(), What::Started));
        assert!(events.try_recv().is_err());
    }

    #[tokio::test]
    async fn a_seek_keeps_the_speed_and_a_new_stream_brings_its_own() {
        let (player, _events, _) = player();
        let stream = url("a", "http://127.0.0.1:1/a".into());
        player.play(stream.clone(), By::Skill).unwrap();
        player.speed(2.0);
        player.rewind(Rewind::To(5_000)).unwrap();
        player.rewind(Rewind::Forward(1_000)).unwrap();
        player.rewind(Rewind::Back(2_000)).unwrap();
        assert_eq!(player.now().unwrap().position_ms, 4_000);
        assert_eq!(player.settings.borrow().speed, 2.0);
        player.pause();
        player.resume().unwrap();
        assert_eq!(player.now().unwrap().position_ms, 4_000);
        player.play(stream, By::Skill).unwrap();
        assert_eq!(player.settings.borrow().speed, 1.0);
    }

    #[tokio::test]
    async fn a_live_stream_resumes_at_its_edge_and_does_not_seek() {
        let (player, _events, _) = player();
        let stream = url("a", "http://127.0.0.1:1/a".into());
        player.play(stream, By::Skill).unwrap();
        if let Some(track) = lock(&player.shared.track).as_ref() {
            track.at.ms.store(600_000, Ordering::Relaxed);
            track.at.endless.store(true, Ordering::Relaxed);
        }
        assert!(!player.now().unwrap().seekable);
        assert!(player.rewind(Rewind::Forward(1_000)).is_err());
        player.pause();
        player.resume().unwrap();
        assert_eq!(player.now().unwrap().position_ms, 0);
    }

    /// `STATIOND_PLAYER_URL=<url> cargo test -- --ignored streams_a_url`:
    /// 20 s of a station or a file, as the player hears it.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a network"]
    async fn streams_a_url() {
        let (player, mut events, heard) = player();
        let url = std::env::var("STATIOND_PLAYER_URL").unwrap();
        let hls = url.contains(".m3u8");
        let stream = Stream::new("a", Source::Url { url, hls }, "");
        player.play(stream, By::Skill).unwrap();
        assert_eq!(next(&mut events).await.1, What::Started);
        let enough = 20 * RATE as usize * CHANNELS;
        while lock(&heard).len() < enough && events.try_recv().is_err() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let heard = lock(&heard);
        let peak = heard.iter().map(|s| s.unsigned_abs()).max();
        assert!(heard.len() >= enough && peak > Some(1_000), "{peak:?}");
    }
}
