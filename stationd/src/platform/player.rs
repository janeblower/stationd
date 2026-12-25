//! The speaker's player without `maind --mediad`: `audio_play` streams an
//! HLS station or a file over HTTP, symphonia decodes it, and the speaker's
//! `aplay` plays it on `default` as mediad did, so maind's Master volume and
//! stationd's duck apply to it unchanged.

use std::io::{self, Read, Write};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use prost_types::value::Kind;
use reqwest::{StatusCode, Url, header};
use symphonia::core::codecs::audio::AudioDecoderOptions;
use symphonia::core::errors::Error as DecodeError;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, TrackType};
use symphonia::core::io::{MediaSourceStream, ReadOnlySource};
use symphonia::core::meta::MetadataOptions;
use symphonia::core::units::Time;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::audio::Resampler;
use crate::device::{played_directive, stream_field};
use crate::journal::log;
use crate::proto::Directive;
use crate::schedule::Schedule;
use crate::yandex::music::{Aes128Ctr, AesCtrReader, DspChain};

/// mediad's caps on `default`.
const RATE: u32 = 48_000;
const CHANNELS: usize = 2;
const DEVICE: &str = "default";
/// googlevideo slows a whole-file GET to a trickle but serves ranges fast.
const RANGE: u64 = 1 << 20;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// Pieces of audio fetched ahead of the decoder: a few HLS segments.
const AHEAD: usize = 4;
/// Undecodable packets in a row that end a stream.
const BAD_PACKETS: u32 = 50;

/// How [`Player::rewind`] adjusts the stream position.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RewindMode {
    Forward,
    Backward,
    Absolute,
}

#[derive(Clone)]
struct TrackState {
    directive: Directive,
    started: Option<Instant>,
    offset_ms: u64,
}

impl TrackState {
    fn position_ms(&self) -> u64 {
        match self.started {
            Some(since) => self
                .offset_ms
                .saturating_add(since.elapsed().as_millis() as u64),
            None => self.offset_ms,
        }
    }
}

/// Plays one stream at a time.
pub struct Player {
    client: reqwest::Client,
    schedule: Arc<Schedule>,
    now: Mutex<Option<Playing>>,
    last: Mutex<Option<TrackState>>,
    eq_gains: Arc<Mutex<([f64; 5], f64)>>,
    eq_gen: Arc<AtomicU64>,
    speed_x100: Arc<AtomicU64>,
}

/// A stream being played; dropping it stops it at once.
struct Playing {
    stop: Arc<AtomicBool>,
    aplay: Arc<Mutex<Option<Child>>>,
    fetch: JoinHandle<()>,
}

impl Drop for Playing {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.fetch.abort();
        if let Some(child) = lock(&self.aplay).as_mut() {
            crate::playback::terminate(Some(child.id()));
            if !cfg!(target_os = "linux") {
                let _ = child.kill();
            }
        }
    }
}

impl Player {
    /// The stream's end is told to `schedule` as a `stationd_played`.
    pub fn new(schedule: Arc<Schedule>) -> anyhow::Result<Self> {
        Ok(Self {
            client: http_client()?,
            schedule,
            now: Mutex::default(),
            last: Mutex::default(),
            eq_gains: Arc::new(Mutex::new(([0.0; 5], 0.0))),
            eq_gen: Arc::new(AtomicU64::new(0)),
            speed_x100: Arc::new(AtomicU64::new(100)),
        })
    }

    /// Sets playback speed (`0.5..=2.0`, default `1.0`), taking effect live.
    pub fn set_speed(&self, speed: f64) {
        let clamped = (speed.clamp(0.5, 2.0) * 100.0).round() as u64;
        self.speed_x100.store(clamped, Ordering::Relaxed);
    }

    /// Returns the current playback speed (`0.5..=2.0`).
    pub fn speed(&self) -> f64 {
        self.speed_x100.load(Ordering::Relaxed) as f64 / 100.0
    }

    /// Sets the 5-band equalizer gains (dB, ±12) and preamp (dB), taking
    /// effect immediately even on an active stream.
    pub fn set_equalizer(&self, bands: [f64; 5], preamp_db: f64) {
        *lock(&self.eq_gains) = (bands, preamp_db);
        self.eq_gen.fetch_add(1, Ordering::Release);
    }

    /// Returns the current 5-band equalizer gains and preamp.
    pub fn equalizer(&self) -> ([f64; 5], f64) {
        *lock(&self.eq_gains)
    }

    /// Resumes the last paused stream from its saved offset, if any.
    pub fn resume(&self) -> anyhow::Result<bool> {
        let Some((directive, offset_ms)) = lock(&self.last)
            .as_ref()
            .map(|t| (t.directive.clone(), t.position_ms()))
        else {
            return Ok(false);
        };
        self.play_at(&directive, Some(offset_ms))?;
        Ok(true)
    }

    /// Seeks the active or paused stream (`Forward`, `Backward`, or `Absolute` in ms).
    pub fn rewind(&self, mode: RewindMode, amount_ms: u64) -> anyhow::Result<bool> {
        let Some((directive, cur_ms)) = lock(&self.last)
            .as_ref()
            .map(|t| (t.directive.clone(), t.position_ms()))
        else {
            return Ok(false);
        };
        let target_ms = match mode {
            RewindMode::Forward => cur_ms.saturating_add(amount_ms),
            RewindMode::Backward => cur_ms.saturating_sub(amount_ms),
            RewindMode::Absolute => amount_ms,
        };
        self.play_at(&directive, Some(target_ms))?;
        Ok(true)
    }

    /// Carries out a player directive; `None` for any other.
    pub fn carry_out(&self, d: &Directive) -> Option<anyhow::Result<()>> {
        match d.name.as_str() {
            "audio_play" => Some(self.play_at(d, None)),
            "player_pause" => {
                if let Some(track) = lock(&self.last).as_mut() {
                    track.offset_ms = track.position_ms();
                    track.started = None;
                }
                lock(&self.now).take();
                Some(Ok(()))
            }
            "audio_stop" => {
                lock(&self.now).take();
                lock(&self.last).take();
                Some(Ok(()))
            }
            "player_continue" | "audio_player_continue_directive" => {
                Some(self.resume().map(|_| ()))
            }
            "clear_queue" => Some(Ok(())),
            _ => None,
        }
    }

    fn play_at(&self, d: &Directive, override_offset_ms: Option<u64>) -> anyhow::Result<()> {
        let text = |key| match stream_field(d, key) {
            Some(Kind::StringValue(s)) => Some(s.clone()),
            _ => None,
        };
        let url: Url = text("url").context("no stream url")?.parse()?;
        let id = text("id").unwrap_or_default();
        let offset_ms = override_offset_ms.unwrap_or_else(|| match stream_field(d, "offset_ms") {
            Some(Kind::NumberValue(n)) => n.max(0.0) as u64,
            _ => 0,
        });
        if let Some(Kind::NumberValue(sp)) = stream_field(d, "playback_speed")
            && *sp > 0.0
        {
            self.set_speed(*sp);
        }
        let encryption_key = encryption_key_from_directive(d);
        let norm_db = normalization_from_directive(d);
        let eq_gains = self.eq_gains.clone();
        let eq_gen = self.eq_gen.clone();
        let speed_x100 = self.speed_x100.clone();
        let mut applied_gen = eq_gen.load(Ordering::Acquire);
        let (eq_bands, preamp_db) = *lock(&eq_gains);
        let mut dsp = DspChain::new(RATE, eq_bands, norm_db + preamp_db, 0);
        let mut now = lock(&self.now);
        now.take();
        *lock(&self.last) = Some(TrackState {
            directive: d.clone(),
            started: Some(Instant::now()),
            offset_ms,
        });
        let (tx, rx) = mpsc::channel(AHEAD);
        let client = self.client.clone();
        let hls = text("format").as_deref() == Some("HLS");
        let fetch = tokio::spawn(async move {
            let fetched = if hls {
                crate::platform::hls::audio(client, url, tx).await
            } else {
                ranges(client, url, tx).await
            };
            if let Err(err) = fetched {
                log(format_args!("player: {err:#}"));
            }
        });
        let stop = Arc::new(AtomicBool::new(false));
        let aplay = Arc::new(Mutex::new(None));
        let (stopped, out, schedule) = (stop.clone(), aplay.clone(), self.schedule.clone());
        let rt = tokio::runtime::Handle::try_current().ok();
        std::thread::spawn(move || {
            let mut output = Output::default();
            let mut write_fn = |stereo: &[i16]| {
                let cur_gen = eq_gen.load(Ordering::Acquire);
                if cur_gen != applied_gen {
                    applied_gen = cur_gen;
                    let (bands, preamp) = *lock(&eq_gains);
                    dsp.set_eq(RATE, bands, norm_db + preamp);
                }
                let mut processed = stereo.to_vec();
                dsp.process_stereo(&mut processed);
                output.write(&processed, &out)
            };
            let played = match encryption_key.as_deref().map(Aes128Ctr::from_hex_key) {
                Some(Ok(ctr)) => {
                    let source = ReadOnlySource::new(AesCtrReader::new(Pipe::new(rx), ctr));
                    decode(source, offset_ms, &stopped, &speed_x100, &mut write_fn)
                }
                Some(Err(err)) => Err(err),
                None => {
                    let source = ReadOnlySource::new(Pipe::new(rx));
                    decode(source, offset_ms, &stopped, &speed_x100, &mut write_fn)
                }
            };
            let started = output.stdin.is_some();
            let played = played.and_then(|()| output.finish(&out));
            let failed = failure_sound(hls, started, stopped.load(Ordering::Relaxed));
            if let (Some(sound), Some(rt)) = (failed, rt) {
                log(format_args!("player: {id} did not start"));
                rt.spawn(crate::playback::play_stock(sound));
            }
            if let Err(err) = played {
                if stopped.load(Ordering::Relaxed) {
                    return;
                }
                log(format_args!("player: {err:#}"));
            }
            if !stopped.load(Ordering::Relaxed) {
                log(format_args!("player: {id} ended"));
                if let Err(err) = schedule.send(vec![played_directive(&id)]) {
                    log(format_args!("player: {err:#}"));
                }
            }
        });
        *now = Some(Playing { stop, aplay, fetch });
        Ok(())
    }
}

/// Extracts an optional hex AES-128-CTR key from `stream` (`encryption_key`,
/// `decryption_key`, `key`, or `encryption.key`).
fn encryption_key_from_directive(d: &Directive) -> Option<String> {
    for key in ["encryption_key", "decryption_key", "key"] {
        if let Some(Kind::StringValue(s)) = stream_field(d, key)
            && !s.is_empty()
        {
            return Some(s.clone());
        }
    }
    if let Some(Kind::StructValue(enc)) = stream_field(d, "encryption")
        && let Some(Kind::StringValue(s)) = enc.fields.get("key").and_then(|v| v.kind.as_ref())
        && !s.is_empty()
    {
        return Some(s.clone());
    }
    None
}

/// Extracts ReplayGain normalization dB from `stream.normalization` if present.
fn normalization_from_directive(d: &Directive) -> f64 {
    let Some(Kind::StructValue(norm)) = stream_field(d, "normalization") else {
        return 0.0;
    };
    let num = |k: &str| match norm.fields.get(k)?.kind.as_ref()? {
        Kind::NumberValue(n) => Some(*n),
        _ => None,
    };
    match (num("integrated_loudness"), num("true_peak")) {
        (Some(lufs), peak) => DspChain::normalization_db(lufs, peak.unwrap_or(0.0)),
        _ => 0.0,
    }
}

/// mediad's words for a stream that never played, unless it was stopped.
fn failure_sound(hls: bool, started: bool, stopped: bool) -> Option<&'static str> {
    use crate::playback::{PLAYBACK_ERROR, RADIO_ERROR};
    (!started && !stopped).then_some(if hls { RADIO_ERROR } else { PLAYBACK_ERROR })
}

/// hostingradio.ru binds a station's session to the headers its playlist
/// was asked with; a `Referer` from the redirect to it breaks that.
/// SHOUTcast v1 answers `ICY 200 OK`, which only passes as HTTP/0.9: its
/// headers then lead the body, and the decoder skips them as junk.
fn http_client() -> reqwest::Result<reqwest::Client> {
    reqwest::Client::builder()
        .user_agent(crate::providers::USER_AGENT)
        .referer(false)
        .http09_responses()
        .build()
}

/// Decodes `source` from `offset_ms` into `play` as 48 kHz stereo, until
/// the source ends or `stop` is set.
fn decode(
    source: ReadOnlySource<impl Read + Send + Sync + 'static>,
    offset_ms: u64,
    stop: &AtomicBool,
    speed_x100: &AtomicU64,
    play: &mut dyn FnMut(&[i16]) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    let mss = MediaSourceStream::new(Box::new(source), Default::default());
    let mut format = symphonia::default::get_probe().probe(
        &Hint::new(),
        mss,
        FormatOptions::default(),
        MetadataOptions::default(),
    )?;
    let track = format
        .default_track(TrackType::Audio)
        .context("no audio track")?;
    let (track_id, time_base) = (track.id, track.time_base);
    let params = track
        .codec_params
        .as_ref()
        .and_then(|p| p.audio())
        .context("no audio codec")?;
    let mut decoder = symphonia::default::get_codecs()
        .make_audio_decoder(params, &AudioDecoderOptions::default())?;
    // Skipping packets needs no seekable source; the file still downloads.
    let start = Time::try_from_secs_f64(offset_ms as f64 / 1000.0).unwrap_or_default();
    let mut stereo = Stereo::default();
    let (mut pcm, mut bad) = (Vec::new(), 0);
    while !stop.load(Ordering::Relaxed) {
        let packet = match format.next_packet() {
            Ok(Some(packet)) => packet,
            // A fetch cut short ends the stream as well.
            Ok(None) => break,
            Err(DecodeError::IoError(err)) if err.kind() == io::ErrorKind::UnexpectedEof => break,
            Err(err) => return Err(err.into()),
        };
        let early = time_base
            .and_then(|tb| tb.calc_time(packet.pts))
            .is_some_and(|t| t < start);
        if packet.track_id != track_id || early {
            continue;
        }
        let buf = match decoder.decode(&packet) {
            Ok(buf) => buf,
            Err(DecodeError::DecodeError(err)) if bad < BAD_PACKETS => {
                bad += 1;
                log(format_args!("player: {err}"));
                continue;
            }
            Err(err) => return Err(err.into()),
        };
        bad = 0;
        let (rate, channels) = (buf.spec().rate(), buf.spec().channels().count());
        buf.copy_to_vec_interleaved::<i16>(&mut pcm);
        let eff_rate =
            (u64::from(rate) * speed_x100.load(Ordering::Relaxed).clamp(50, 200) / 100) as u32;
        play(&stereo.convert(&pcm, eff_rate.max(4_000), channels))?;
    }
    Ok(())
}

/// Decoded audio taken to 48 kHz stereo.
#[derive(Default)]
struct Stereo {
    resampled: Option<(u32, [Resampler; CHANNELS])>,
}

impl Stereo {
    /// `pcm` interleaved over `channels` at `rate`, as interleaved 48 kHz
    /// stereo; mono goes to both sides, channels past two are dropped.
    fn convert(&mut self, pcm: &[i16], rate: u32, channels: usize) -> Vec<i16> {
        let channels = channels.max(1);
        if self.resampled.as_ref().is_none_or(|(r, _)| *r != rate) {
            self.resampled = Some((rate, std::array::from_fn(|_| Resampler::new(rate, RATE))));
        }
        let Some((_, resamplers)) = &mut self.resampled else {
            return Vec::new();
        };
        let sides: Vec<Vec<i16>> = resamplers
            .iter_mut()
            .enumerate()
            .map(|(side, r)| {
                let side = side.min(channels - 1);
                let plane: Vec<i16> = pcm.iter().skip(side).step_by(channels).copied().collect();
                r.push(&plane)
            })
            .collect();
        let frames = sides.iter().map(Vec::len).min().unwrap_or(0);
        (0..frames)
            .flat_map(|i| sides.iter().map(move |s| s[i]))
            .collect()
    }
}

/// `aplay`, started at the first audio and held in `out` so that it can be
/// killed.
#[derive(Default)]
struct Output {
    stdin: Option<std::process::ChildStdin>,
}

impl Output {
    fn write(&mut self, stereo: &[i16], out: &Mutex<Option<Child>>) -> anyhow::Result<()> {
        if stereo.is_empty() {
            return Ok(());
        }
        if self.stdin.is_none() {
            let (rate, channels) = (RATE.to_string(), CHANNELS.to_string());
            let args = [
                "-q", "-D", DEVICE, "-t", "raw", "-f", "S16_LE", "-r", &rate, "-c", &channels, "-",
            ];
            let mut child = Command::new(crate::playback::APLAY)
                .args(args)
                .stdin(Stdio::piped())
                .spawn()
                .context("cannot start aplay")?;
            self.stdin = child.stdin.take();
            *lock(out) = Some(child);
        }
        let bytes: Vec<u8> = stereo.iter().flat_map(|s| s.to_le_bytes()).collect();
        let stdin = self.stdin.as_mut().context("aplay input closed")?;
        stdin.write_all(&bytes).context("aplay exited")
    }

    /// Lets `aplay` play out what it holds.
    fn finish(mut self, out: &Mutex<Option<Child>>) -> anyhow::Result<()> {
        drop(self.stdin.take());
        let child = lock(out).take();
        if let Some(mut child) = child {
            let status = child.wait()?;
            if !status.success() {
                bail!("aplay: {status}");
            }
        }
        Ok(())
    }
}

/// The fetched bytes for the decoder's thread, in order; the end of the
/// channel is the end of the stream.
struct Pipe {
    rx: mpsc::Receiver<Vec<u8>>,
    piece: Vec<u8>,
    at: usize,
}

impl Pipe {
    fn new(rx: mpsc::Receiver<Vec<u8>>) -> Self {
        Self {
            rx,
            piece: Vec::new(),
            at: 0,
        }
    }
}

impl Read for Pipe {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        while self.at == self.piece.len() {
            match self.rx.blocking_recv() {
                Some(piece) => (self.piece, self.at) = (piece, 0),
                None => return Ok(0),
            }
        }
        let n = buf.len().min(self.piece.len() - self.at);
        buf[..n].copy_from_slice(&self.piece[self.at..self.at + n]);
        self.at += n;
        Ok(n)
    }
}

/// A file fetched in [`RANGE`]s, as they arrive; an Icecast station that
/// serves ranges of a made-up length in one request instead, or each range
/// would start over from the live edge.
async fn ranges(
    client: reqwest::Client,
    url: Url,
    tx: mpsc::Sender<Vec<u8>>,
) -> anyhow::Result<()> {
    let mut at = 0;
    loop {
        let range = format!("bytes={at}-{}", at + RANGE - 1);
        let mut answer = tokio::time::timeout(
            REQUEST_TIMEOUT,
            client.get(url.clone()).header(header::RANGE, range).send(),
        )
        .await
        .context("request timed out")??
        .error_for_status()?;
        let live = answer
            .headers()
            .keys()
            .any(|k| k.as_str().starts_with("icy-"));
        if live && answer.status() == StatusCode::PARTIAL_CONTENT {
            answer = tokio::time::timeout(REQUEST_TIMEOUT, client.get(url.clone()).send())
                .await
                .context("live request timed out")??
                .error_for_status()?;
        }
        let total = match answer.status() {
            StatusCode::PARTIAL_CONTENT => total_length(answer.headers()),
            // The whole file, ranges or not.
            _ => None,
        };
        let from = at;
        while let Some(bytes) = tokio::time::timeout(REQUEST_TIMEOUT, answer.chunk())
            .await
            .context("body chunk timed out")??
        {
            at += bytes.len() as u64;
            if tx.send(bytes.into()).await.is_err() {
                return Ok(());
            }
        }
        match total {
            Some(total) if at < total && at > from => {}
            Some(total) if at < total => bail!("{url}: nothing past byte {at} of {total}"),
            _ => return Ok(()),
        }
    }
}

/// The length after the slash of `Content-Range: bytes 0-1023/4096`.
fn total_length(headers: &header::HeaderMap) -> Option<u64> {
    let range = headers.get(header::CONTENT_RANGE)?.to_str().ok()?;
    range.rsplit_once('/')?.1.trim().parse().ok()
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::path;
    use wiremock::{Mock, MockServer, Request, ResponseTemplate};

    #[test]
    fn stops_and_pauses_but_leaves_other_directives() {
        use crate::device::{audio_stop_directive, player_pause_directives, sound_mute_directive};
        let _ = rustls::crypto::ring::default_provider().install_default();
        let schedule = Schedule::load(None, jiff::tz::TimeZone::UTC).unwrap();
        let player = Player::new(Arc::new(schedule)).unwrap();
        let mut ds = player_pause_directives();
        ds.push(audio_stop_directive());
        for d in &ds {
            assert!(player.carry_out(d).unwrap().is_ok(), "{}", d.name);
        }
        assert!(player.carry_out(&sound_mute_directive(true)).is_none());
    }

    #[test]
    fn a_stream_that_never_played_is_told() {
        use crate::playback::{PLAYBACK_ERROR, RADIO_ERROR};
        assert_eq!(failure_sound(true, false, false), Some(RADIO_ERROR));
        assert_eq!(failure_sound(false, false, false), Some(PLAYBACK_ERROR));
        assert_eq!(failure_sound(true, true, false), None, "it played");
        assert_eq!(
            failure_sound(true, false, true),
            None,
            "stopped before it began"
        );
    }

    #[test]
    fn resampling_a_loud_track_saturates_instead_of_wrapping() {
        let square: Vec<i16> = (0..4_410)
            .map(|i| if i / 50 % 2 == 0 { i16::MAX } else { i16::MIN })
            .collect();
        let mut stereo = Stereo::default();
        let out = stereo.convert(&square, 44_100, 1);
        assert!(out.len() > 8_000);
        assert!(
            out.contains(&i16::MAX) && out.contains(&i16::MIN),
            "the overshoot is clipped"
        );
        // The overshoot next to each edge would wrap to the other sign.
        for (j, &s) in out
            .iter()
            .step_by(CHANNELS)
            .enumerate()
            .take(4_000)
            .skip(100)
        {
            let at = j * 44_100 / 48_000;
            let near = &square[at - 3..=at + 3];
            if near.iter().all(|&x| x == near[0]) {
                assert_eq!(s.signum(), near[0].signum(), "sample {j}: {s}");
            }
        }
    }

    #[test]
    fn mono_goes_to_both_sides() {
        let out = Stereo::default().convert(&[1, 2, 3], RATE, 1);
        assert_eq!(out, [1, 1, 2, 2, 3, 3]);
        let out = Stereo::default().convert(&[1, 2, 9, 3, 4, 9], RATE, 3);
        assert_eq!(out, [1, 2, 3, 4]);
    }

    fn client() -> reqwest::Client {
        let _ = rustls::crypto::ring::default_provider().install_default();
        http_client().unwrap()
    }

    async fn drain(mut rx: mpsc::Receiver<Vec<u8>>) -> Vec<u8> {
        let mut all = Vec::new();
        while let Some(piece) = rx.recv().await {
            all.extend(piece);
        }
        all
    }

    #[tokio::test]
    async fn a_file_comes_in_ranges() {
        let file: Vec<u8> = (0..(RANGE * 2 + 10)).map(|i| i as u8).collect();
        let served = file.clone();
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
        let url = format!("{}/track.m4a", server.uri()).parse().unwrap();
        let (tx, rx) = mpsc::channel(AHEAD);
        let (fetched, got) = tokio::join!(ranges(client(), url, tx), drain(rx));
        fetched.unwrap();
        assert_eq!(got, file);
    }

    #[tokio::test]
    async fn an_icecast_station_is_one_request() {
        let server = MockServer::start().await;
        Mock::given(path("/live"))
            .and(wiremock::matchers::header_exists("range"))
            .respond_with(
                ResponseTemplate::new(206)
                    .insert_header("icy-br", "128")
                    .insert_header("content-range", "bytes 0-2/1073741823")
                    .set_body_bytes(b"abc".to_vec()),
            )
            .mount(&server)
            .await;
        Mock::given(path("/live"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("icy-br", "128")
                    .set_body_bytes(b"the whole stream".to_vec()),
            )
            .mount(&server)
            .await;
        let url = format!("{}/live", server.uri()).parse().unwrap();
        let (tx, rx) = mpsc::channel(AHEAD);
        let (fetched, got) = tokio::join!(ranges(client(), url, tx), drain(rx));
        fetched.unwrap();
        assert_eq!(got, b"the whole stream");
    }

    #[tokio::test]
    async fn a_shoutcast_v1_answer_is_played() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/;", listener.local_addr().unwrap())
            .parse()
            .unwrap();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0; 1024];
            let _ = socket.read(&mut request).await;
            let answer = b"ICY 200 OK\r\nicy-br:128\r\n\r\nmp3";
            socket.write_all(answer).await.unwrap();
        });
        let (tx, rx) = mpsc::channel(AHEAD);
        let (fetched, got) = tokio::join!(ranges(client(), url, tx), drain(rx));
        fetched.unwrap();
        assert!(got.ends_with(b"\r\n\r\nmp3"), "{got:?}");
    }

    /// `STATIOND_PLAYER_SAMPLE=<file> cargo test -- --ignored decodes_a_sample`:
    /// an HLS segment (.ts, .aac) or a file (.m4a, .mp3) fetched by hand,
    /// from `STATIOND_PLAYER_OFFSET_MS` if set.
    #[test]
    #[ignore]
    fn decodes_a_sample() {
        let path = std::env::var("STATIOND_PLAYER_SAMPLE").unwrap();
        let bytes = crate::platform::hls::audio_of(std::fs::read(&path).unwrap()).unwrap();
        let offset_ms =
            std::env::var("STATIOND_PLAYER_OFFSET_MS").map_or(0, |v| v.parse().unwrap());
        let (mut frames, mut peak) = (0, 0);
        decode(
            ReadOnlySource::new(io::Cursor::new(bytes)),
            offset_ms,
            &AtomicBool::new(false),
            &AtomicU64::new(100),
            &mut |stereo| {
                frames += stereo.len() / CHANNELS;
                peak = stereo.iter().fold(peak, |p, s| p.max(s.unsigned_abs()));
                Ok(())
            },
        )
        .unwrap();
        eprintln!(
            "{path}: {:.2} s, peak {peak}",
            frames as f64 / f64::from(RATE)
        );
        assert!(frames > 0 && peak > 1000);
    }

    /// `STATIOND_PLAYER_URL=<url> cargo test -- --ignored streams_a_url`:
    /// 20 s (or `STATIOND_PLAYER_SECONDS`) of a station or a file, fetched
    /// and decoded as the player does.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn streams_a_url() {
        let url: Url = std::env::var("STATIOND_PLAYER_URL")
            .unwrap()
            .parse()
            .unwrap();
        let seconds = std::env::var("STATIOND_PLAYER_SECONDS").map_or(20, |s| s.parse().unwrap());
        let enough = seconds * RATE as usize;
        let (tx, rx) = mpsc::channel(AHEAD);
        let fetch = if url.path().ends_with(".m3u8") {
            tokio::spawn(crate::platform::hls::audio(client(), url, tx))
        } else {
            tokio::spawn(ranges(client(), url, tx))
        };
        let decoded = tokio::task::spawn_blocking(move || {
            let (stop, mut frames) = (AtomicBool::new(false), 0);
            decode(
                ReadOnlySource::new(Pipe::new(rx)),
                0,
                &stop,
                &AtomicU64::new(100),
                &mut |stereo| {
                    frames += stereo.len() / CHANNELS;
                    stop.store(frames > enough, Ordering::Relaxed);
                    Ok(())
                },
            )
            .map(|()| frames)
        });
        let frames = match decoded.await.unwrap() {
            Ok(frames) => frames,
            Err(err) => panic!("{err:#}; fetch: {:?}", fetch.await),
        };
        fetch.abort();
        assert!(frames > enough, "{frames}");
    }
}
