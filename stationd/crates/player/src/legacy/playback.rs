//! Speech played on the speaker itself: Ogg/Opus decoded to PCM and piped
//! into `aplay`. The `speakers` device is a dmix under maind's softvol, so
//! the speech mixes with maind's own playback and follows its volume. With
//! a gain, the speech goes past that softvol (see [`crate::legacy::duck`]).

use std::io::Cursor;
use std::path::Path;
use std::process::Stdio;
use std::sync::OnceLock;

use tokio::io::AsyncWriteExt;
use tokio::process::{Child, ChildStdin, Command};

use stationd_core::legacy::profile;
use stationd_helpers::audio::{Decoder, OPUS_RATE, Resampler, resample};
use stationd_helpers::legacy::convert::pcm_bytes;

/// The speaker's own 32-bit `aplay`: stationd is static aarch64-musl and
/// cannot share alsa-lib's dmix with maind itself.
pub(crate) const APLAY: &str = "aplay";
/// `pcm.mixer` in Station Midi's /etc/asound.conf (default in unit tests).
#[cfg(test)]
const MIXER_RATE: u32 = 96_000;
#[cfg(test)]
const MIXER_CHANNELS: usize = 4;
/// aliced's sound for «listening» (`playStartVoiceInputEarcon`).
const EARCON: &str = "/system/vendor/quasar/sounds/common/spotter_start.mp3";
/// The speaker's timer sound, also its alarm sound without the cloud; an
/// MP3 despite the name.
const RING: &str = "/system/vendor/quasar/sounds/common/timer.wav";
/// aliced's sound for the wake word without a phrase (`playCancelEarcon`).
pub const CANCEL: &str = "/system/vendor/quasar/sounds/common/spotter_cancel.mp3";
/// maind's sound for a volume change.
pub const VOLUME: &str = "/system/vendor/quasar/sounds/common/volume_sound.mp3";
/// mediad's words for a station, and for a track, that would not play;
/// both MP3.
pub const RADIO_ERROR: &str = "/system/vendor/quasar/sounds/ru-RU/radio_error.wav";
pub const PLAYBACK_ERROR: &str = "/system/vendor/quasar/sounds/ru-RU/playback_error.mp3";
/// Stock Station Lite system & notification sounds (`.opus`).
pub const NOTIFICATION: &str = "/system/vendor/quasar/sounds/common/notification_sound.opus";
pub const BT_ON_JINGLE: &str =
    "/system/vendor/quasar/sounds/common/bluetooth_turning_on_jingle.opus";
pub const BT_OFF_JINGLE: &str =
    "/system/vendor/quasar/sounds/common/bluetooth_turning_off_jingle.opus";
pub const BT_ON: &str = "/system/vendor/quasar/sounds/ru-RU/bluetooth_turning_on.opus";
pub const BT_OFF: &str = "/system/vendor/quasar/sounds/ru-RU/bluetooth_turning_off.opus";
pub const NO_INTERNET: &str = "/system/vendor/quasar/sounds/ru-RU/no_internet.opus";
pub const BACKEND_UNAVAILABLE: &str = "/system/vendor/quasar/sounds/ru-RU/backend_unavailable.opus";
/// Speech between two looks at the gain: a volume change mid-answer is
/// heard within about this much.
const GAIN_EVERY: usize = OPUS_RATE as usize / 4;
const OGG_HEADER: usize = 27;
const LACING_END: u8 = 255;

#[derive(Debug, thiserror::Error)]
pub enum PlaybackError {
    #[error("cannot start {0}: {1}")]
    Start(String, std::io::Error),
    #[error("player exited: {0}")]
    Exited(String),
    #[error("speech is not Ogg/Opus: {0}")]
    Decode(String),
}

/// One running player. Dropping it kills the player process.
pub struct Player {
    child: Child,
    stdin: Option<ChildStdin>,
    pages: OggPackets,
    decoder: Decoder,
    direct: Option<Direct>,
}

impl Drop for Player {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            terminate(self.child.id());
        }
    }
}

/// Stops an `aplay` with SIGTERM, which it handles by closing the device.
/// Killed outright, it leaves the dmix's shared memory locked and every
/// later `aplay` waits forever; with maind gone nothing else unlocks it.
#[cfg(target_os = "linux")]
pub(crate) fn terminate(pid: Option<u32>) {
    let Some(pid) = pid.and_then(|p| i32::try_from(p).ok()) else {
        return;
    };
    // SAFETY: kill(2) only sends a signal; the pid is our own child's.
    unsafe {
        libc::kill(pid, libc::SIGTERM);
    }
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn terminate(_: Option<u32>) {}

/// The gain speech is played at, asked again as it plays.
pub type Gain = Box<dyn FnMut() -> f32 + Send>;

/// Speech taken to the dmix's own format, past maind's softvol.
struct Direct {
    gain: Gain,
    last: f32,
    up: Resampler,
    channels: usize,
}

impl Player {
    /// Starts `aplay` for 48 kHz mono speech: through maind's volume, or
    /// with `gain` instead of it.
    pub fn spawn(gain: Option<Gain>) -> Result<Self, PlaybackError> {
        let spec = profile::active();
        let Some(gain) = gain else {
            let rate = OPUS_RATE.to_string();
            let args = [
                "-q",
                "-D",
                spec.playback_device,
                "-t",
                "raw",
                "-f",
                "S16_LE",
                "-r",
                &rate,
                "-c",
                "1",
                "-",
            ];
            return Self::spawn_with(APLAY, &args);
        };
        let (rate, channels) = (
            spec.direct_rate.to_string(),
            spec.direct_channels.to_string(),
        );
        let args = [
            "-q",
            "-D",
            spec.direct_device,
            "-t",
            "raw",
            "-f",
            "S16_LE",
            "-r",
            &rate,
            "-c",
            &channels,
            "-",
        ];
        Ok(
            Self::spawn_with(APLAY, &args)?.direct_for(
                gain,
                spec.direct_rate,
                spec.direct_channels,
            ),
        )
    }

    #[cfg(all(test, unix))]
    fn direct(self, gain: Gain) -> Self {
        self.direct_for(gain, MIXER_RATE, MIXER_CHANNELS)
    }

    fn direct_for(mut self, gain: Gain, rate: u32, channels: usize) -> Self {
        let up = Resampler::new(OPUS_RATE, rate);
        self.direct = Some(Direct {
            gain,
            last: 0.0,
            up,
            channels,
        });
        self
    }

    fn spawn_with(program: &str, args: &[&str]) -> Result<Self, PlaybackError> {
        let mut child = Command::new(program)
            .args(args)
            .stdin(Stdio::piped())
            // Off the speaker there is no SIGTERM to send: see [`terminate`].
            .kill_on_drop(!cfg!(target_os = "linux"))
            .spawn()
            .map_err(|e| PlaybackError::Start(program.to_owned(), e))?;
        let decoder = Decoder::new().map_err(|e| PlaybackError::Decode(e.to_string()))?;
        Ok(Self {
            stdin: child.stdin.take(),
            child,
            pages: OggPackets::default(),
            decoder,
            direct: None,
        })
    }

    /// Plays the next piece of an Ogg/Opus stream; pieces may split pages
    /// anywhere, and a new stream may follow the last one. Returns once the
    /// player has taken the audio, roughly in real time.
    pub async fn push(&mut self, ogg: &[u8]) -> Result<(), PlaybackError> {
        let mut pcm = Vec::new();
        for packet in self.pages.push(ogg)? {
            if packet.starts_with(b"OpusHead") || packet.starts_with(b"OpusTags") {
                continue;
            }
            let frame = self
                .decoder
                .decode(&packet)
                .map_err(|e| PlaybackError::Decode(e.to_string()))?;
            pcm.extend(frame);
        }
        self.pcm(&pcm).await
    }

    /// Plays 48 kHz mono samples.
    pub async fn pcm(&mut self, pcm: &[i16]) -> Result<(), PlaybackError> {
        if self.direct.is_none() {
            let bytes: Vec<u8> = pcm_bytes(pcm).collect();
            return self.write(&bytes).await;
        }
        for chunk in pcm.chunks(GAIN_EVERY) {
            let Some(direct) = &mut self.direct else {
                break;
            };
            direct.last = (direct.gain)();
            let bytes = frames(direct.last, &direct.up.push(chunk), direct.channels);
            self.write(&bytes).await?;
        }
        Ok(())
    }

    async fn write(&mut self, bytes: &[u8]) -> Result<(), PlaybackError> {
        let Some(stdin) = &mut self.stdin else {
            return Err(PlaybackError::Exited("input closed".into()));
        };
        if stdin.write_all(bytes).await.is_err() {
            self.stdin = None;
            return Err(self.exit().await);
        }
        Ok(())
    }

    /// Waits until everything pushed has been played.
    pub async fn finish(mut self) -> Result<(), PlaybackError> {
        if let Some(Direct {
            last, up, channels, ..
        }) = self.direct.take()
        {
            self.write(&frames(last, &up.finish(), channels)).await?;
        }
        drop(self.stdin.take());
        match self.child.wait().await {
            Ok(status) if status.success() => Ok(()),
            Ok(status) => Err(PlaybackError::Exited(status.to_string())),
            Err(e) => Err(PlaybackError::Exited(e.to_string())),
        }
    }

    /// Cuts playback off at once.
    pub async fn stop(mut self) {
        terminate(self.child.id());
        if !cfg!(target_os = "linux") {
            let _ = self.child.start_kill();
        }
        let _ = self.child.wait().await;
    }

    async fn exit(&mut self) -> PlaybackError {
        let why = match self.child.wait().await {
            Ok(status) => status.to_string(),
            Err(e) => e.to_string(),
        };
        PlaybackError::Exited(why)
    }
}

/// `pcm` at `gain` on each of the dmix's channels.
fn frames(gain: f32, pcm: &[i16], channels: usize) -> Vec<u8> {
    pcm.iter()
        .flat_map(|&s| {
            let s = (f32::from(s) * gain) as i16;
            std::iter::repeat_n(s.to_le_bytes(), channels).flatten()
        })
        .collect()
}

/// aliced's «listening» sound as 48 kHz mono, read once; `None` off the
/// speaker.
pub fn earcon() -> Option<&'static [i16]> {
    static EARCON_PCM: OnceLock<Option<Vec<i16>>> = OnceLock::new();
    EARCON_PCM
        .get_or_init(|| read_stock_audio(EARCON))
        .as_deref()
}

/// The timer and alarm sound as 48 kHz mono, read once; `None` off the
/// speaker.
pub fn ring_sound() -> Option<&'static [i16]> {
    static RING_PCM: OnceLock<Option<Vec<i16>>> = OnceLock::new();
    RING_PCM.get_or_init(|| read_stock_audio(RING)).as_deref()
}

/// One of the speaker's stock sounds (Ogg/Opus, MP3, or WAV) as 48 kHz mono;
/// falls back to the `.opus` sibling used on Station Lite.
pub fn stock_sound(path: &str) -> Option<Vec<i16>> {
    let sound = read_stock_audio(path);
    if sound.is_none() {
        stationd_helpers::journal::log(format_args!("no sound in {path}"));
    }
    sound
}

fn read_stock_audio(path: &str) -> Option<Vec<i16>> {
    let mut candidates = vec![Path::new(path).to_path_buf()];
    let opus = Path::new(path).with_extension("opus");
    if opus != Path::new(path) {
        candidates.push(opus);
    }
    if path == RADIO_ERROR {
        candidates.push(Path::new(PLAYBACK_ERROR).with_extension("opus"));
    }
    for candidate in candidates {
        if let Ok(bytes) = std::fs::read(&candidate)
            && let Some(pcm) = decode_stock_audio(&bytes)
        {
            return Some(pcm);
        }
    }
    None
}

/// Decodes an Ogg/Opus, WAV, or MP3 stock sound to 48 kHz mono PCM.
pub fn decode_stock_audio(data: &[u8]) -> Option<Vec<i16>> {
    if data.starts_with(b"OggS") {
        return ogg_opus_mono(data);
    }
    if data.starts_with(b"RIFF")
        && let Ok(wav) = stationd_helpers::legacy::convert::parse_wav(data)
    {
        return Some(resample(&wav.pcm, wav.rate, OPUS_RATE));
    }
    mp3_mono(data)
}

fn ogg_opus_mono(data: &[u8]) -> Option<Vec<i16>> {
    let mut reader = ogg::PacketReader::new(Cursor::new(data));
    let mut channels: usize = 1;
    let mut pre_skip: usize = 0;
    let mut raw_dec: *mut unsafe_libopus::OpusDecoder = std::ptr::null_mut();
    let mut mono = Vec::new();
    let max_per_ch = OPUS_RATE as usize * 120 / 1000;
    let mut buf = Vec::new();

    while let Ok(Some(pkt)) = reader.read_packet() {
        let p = &pkt.data;
        if p.starts_with(b"OpusHead") {
            if p.len() < 19 {
                break;
            }
            channels = usize::from(p[9]);
            if channels != 1 && channels != 2 {
                break;
            }
            pre_skip = usize::from(u16::from_le_bytes([p[10], p[11]]));
            let mut err = 0;
            // SAFETY: valid rate (48000) and channels (1 or 2); `err` outlives call.
            raw_dec = unsafe {
                unsafe_libopus::opus_decoder_create(OPUS_RATE as i32, channels as i32, &mut err)
            };
            if raw_dec.is_null() {
                break;
            }
            buf.resize(max_per_ch * channels, 0i16);
            continue;
        }
        if p.starts_with(b"OpusTags") || raw_dec.is_null() {
            continue;
        }
        let Ok(len) = i32::try_from(p.len()) else {
            continue;
        };
        // SAFETY: `raw_dec` is a valid OpusDecoder and `buf` holds `max_per_ch * channels` samples.
        let n = unsafe {
            unsafe_libopus::opus_decode(
                raw_dec,
                p.as_ptr(),
                len,
                buf.as_mut_ptr(),
                max_per_ch as i32,
                0,
            )
        };
        if n <= 0 {
            continue;
        }
        let frames = n as usize;
        if channels == 1 {
            mono.extend_from_slice(&buf[..frames]);
        } else {
            for frame in buf[..frames * 2].as_chunks::<2>().0 {
                mono.push(((i32::from(frame[0]) + i32::from(frame[1])) / 2) as i16);
            }
        }
    }
    if !raw_dec.is_null() {
        // SAFETY: created by opus_decoder_create and destroyed once here.
        unsafe { unsafe_libopus::opus_decoder_destroy(raw_dec) };
    }
    if mono.is_empty() {
        return None;
    }
    let drop_n = pre_skip.min(mono.len());
    mono.drain(..drop_n);
    (!mono.is_empty()).then_some(mono)
}

/// Plays one of the speaker's sounds through maind's volume.
pub async fn play_stock(path: &str) {
    let Some(sound) = stock_sound(path) else {
        return;
    };
    let sound = lead_in(&sound);
    let played = match Player::spawn(None) {
        Ok(mut player) => match player.pcm(&sound).await {
            Ok(()) => player.finish().await,
            Err(err) => Err(err),
        },
        Err(err) => Err(err),
    };
    if let Err(err) = played {
        stationd_helpers::journal::log(format_args!("{path}: {err}"));
    }
}

/// Without maind nothing keeps the dmix running, and a short sound that
/// starts it comes out faint: the 80 ms volume blip was barely heard.
/// Silence ahead lets the stream start before the sound.
pub fn lead_in(sound: &[i16]) -> Vec<i16> {
    const LEAD_IN: usize = OPUS_RATE as usize * 15 / 100;
    let mut out = vec![0; LEAD_IN];
    out.extend_from_slice(sound);
    out
}

fn mp3_mono(mp3: &[u8]) -> Option<Vec<i16>> {
    let decoded = nanomp3::decode_all::<i16>(mp3);
    let channels = usize::from(decoded.channels?.num());
    let mono: Vec<i16> = decoded
        .samples
        .chunks(channels)
        .map(|c| (c.iter().map(|&s| i32::from(s)).sum::<i32>() / c.len() as i32) as i16)
        .collect();
    Some(resample(&mono, decoded.sample_rate, OPUS_RATE))
}

/// Ogg pages split into packets as their bytes arrive in pieces of any size.
/// Checksums are not checked: the stream is stationd's own.
#[derive(Default)]
struct OggPackets {
    pending: Vec<u8>,
    packet: Vec<u8>,
}

impl OggPackets {
    fn push(&mut self, bytes: &[u8]) -> Result<Vec<Vec<u8>>, PlaybackError> {
        self.pending.extend_from_slice(bytes);
        let mut packets = Vec::new();
        let mut at = 0;
        while let Some(page) = self.pending.get(at..).filter(|p| p.len() >= OGG_HEADER) {
            if !page.starts_with(b"OggS") {
                return Err(PlaybackError::Decode("lost Ogg page sync".into()));
            }
            let segments = usize::from(page[OGG_HEADER - 1]);
            let Some(lacing) = page.get(OGG_HEADER..OGG_HEADER + segments) else {
                break;
            };
            let start = OGG_HEADER + segments;
            let size = start + lacing.iter().map(|&l| usize::from(l)).sum::<usize>();
            if page.len() < size {
                break;
            }
            let mut body = &page[start..size];
            for &len in lacing {
                let (segment, rest) = body.split_at(usize::from(len));
                self.packet.extend_from_slice(segment);
                body = rest;
                if len < LACING_END {
                    packets.push(std::mem::take(&mut self.packet));
                }
            }
            at += size;
        }
        self.pending.drain(..at);
        Ok(packets)
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;
    use stationd_helpers::audio::encode_ogg_opus;

    fn tone() -> Vec<u8> {
        let pcm: Vec<i16> = (0..48_000)
            .map(|i| ((f64::from(i) * 0.05).sin() * 8_000.0) as i16)
            .collect();
        let mut ogg = encode_ogg_opus(&pcm, OPUS_RATE, 1).unwrap();
        ogg.extend(encode_ogg_opus(&pcm[..9_600], OPUS_RATE, 2).unwrap());
        ogg
    }

    #[test]
    fn pieces_split_into_the_packets_of_the_whole_stream() {
        let ogg = tone();
        let mut reader = ogg::PacketReader::new(Cursor::new(&ogg));
        let mut whole = Vec::new();
        while let Some(p) = reader.read_packet().unwrap() {
            whole.push(p.data);
        }
        for piece in [1, 7, 100, 4_096, ogg.len()] {
            let mut pages = OggPackets::default();
            let mut packets = Vec::new();
            for chunk in ogg.chunks(piece) {
                packets.extend(pages.push(chunk).unwrap());
            }
            assert_eq!(packets, whole, "pieces of {piece}");
            assert!(pages.pending.is_empty() && pages.packet.is_empty());
        }
        assert!(OggPackets::default().push(&[0; 64]).is_err());
    }

    #[tokio::test]
    async fn a_missing_player_is_reported() {
        let err = Player::spawn_with("stationd-no-such-player", &[])
            .err()
            .unwrap();
        assert!(
            err.to_string()
                .starts_with("cannot start stationd-no-such-player")
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_player_gets_the_decoded_speech() {
        let dir = std::env::temp_dir().join(format!("stationd-play-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let out = dir.join("pcm");
        let script = format!("cat > '{}'", out.display());
        let mut player = Player::spawn_with("sh", &["-c", &script]).unwrap();
        let ogg = tone();
        for chunk in ogg.chunks(500) {
            player.push(chunk).await.unwrap();
        }
        player.finish().await.unwrap();
        let played = stationd_helpers::audio::pcm_from_le_bytes(&std::fs::read(&out).unwrap());
        std::fs::remove_dir_all(&dir).unwrap();
        let mut decoder = Decoder::new().unwrap();
        let mut reader = ogg::PacketReader::new(Cursor::new(&ogg));
        let mut expected = Vec::new();
        while let Some(p) = reader.read_packet().unwrap() {
            if !p.data.starts_with(b"Opus") {
                expected.extend(decoder.decode(&p.data).unwrap());
            }
        }
        assert_eq!(played, expected);
        assert!(played.iter().any(|s| s.unsigned_abs() > 2_000));
    }

    #[test]
    fn direct_speech_is_scaled_to_the_mixer_format() {
        let mut up = Resampler::new(OPUS_RATE, MIXER_RATE);
        let mut bytes = frames(0.5, &up.push(&[8_000; 4_800]), MIXER_CHANNELS);
        bytes.extend(frames(0.5, &up.push(&[8_000; 4_800]), MIXER_CHANNELS));
        bytes.extend(frames(0.5, &up.finish(), MIXER_CHANNELS));
        let played = stationd_helpers::audio::pcm_from_le_bytes(&bytes);
        assert_eq!(played.len(), 9_600 * 2 * MIXER_CHANNELS);
        let frame = &played[9_600 * MIXER_CHANNELS..][..MIXER_CHANNELS];
        assert!(frame.iter().all(|&s| s == frame[0]), "{frame:?}");
        assert!((i32::from(frame[0]) - 4_000).abs() < 50, "{frame:?}");
    }

    /// Killed outright, aplay left the dmix locked for every later aplay.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_dropped_player_lets_aplay_close_the_device() {
        use std::time::Duration;

        let dir = std::env::temp_dir().join(format!("stationd-term-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mark = dir.join("closed");
        let script = format!(
            "trap 'touch {}; exit 0' TERM; while :; do sleep 0.05; done",
            mark.display()
        );
        let player = Player::spawn_with("sh", &["-c", &script]).unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        drop(player);
        for _ in 0..100 {
            if mark.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(mark.exists(), "aplay got SIGTERM");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn direct_speech_follows_a_gain_changed_while_it_plays() {
        let dir = std::env::temp_dir().join(format!("stationd-gain-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let out = dir.join("pcm");
        let script = format!("cat > '{}'", out.display());
        let mut asked = 0;
        let gain: Gain = Box::new(move || {
            asked += 1;
            if asked == 1 { 0.5 } else { 0.25 }
        });
        let mut player = Player::spawn_with("sh", &["-c", &script])
            .unwrap()
            .direct(gain);
        player.pcm(&[8_000; 2 * GAIN_EVERY]).await.unwrap();
        player.finish().await.unwrap();
        let played = stationd_helpers::audio::pcm_from_le_bytes(&std::fs::read(&out).unwrap());
        std::fs::remove_dir_all(&dir).unwrap();
        let at = |s: usize| i32::from(played[s * 2 * MIXER_CHANNELS]);
        assert!(
            (at(GAIN_EVERY / 2) - 4_000).abs() < 50,
            "{}",
            at(GAIN_EVERY / 2)
        );
        assert!((at(GAIN_EVERY * 3 / 2) - 2_000).abs() < 50);
    }

    #[test]
    fn only_mp3_makes_an_earcon() {
        assert_eq!(mp3_mono(b"not an mp3"), None);
    }

    #[test]
    fn decodes_ogg_opus_stock_sound_and_falls_back_to_opus_extension() {
        let ogg = tone();
        let pcm = decode_stock_audio(&ogg).unwrap();
        assert!(pcm.len() > 40_000);
        assert!(pcm.iter().any(|s| s.unsigned_abs() > 2_000));

        let dir = std::env::temp_dir().join(format!("stationd-opus-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let opus_path = dir.join("spotter_start.opus");
        std::fs::write(&opus_path, &ogg).unwrap();
        let mp3_path = dir.join("spotter_start.mp3");
        let loaded = stock_sound(mp3_path.to_str().unwrap()).unwrap();
        assert_eq!(loaded.len(), pcm.len());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn stop_ends_the_player_and_exit_is_an_error() {
        let player = Player::spawn_with("sleep", &["30"]).unwrap();
        let started = std::time::Instant::now();
        player.stop().await;
        assert!(started.elapsed() < std::time::Duration::from_secs(5));

        let mut player = Player::spawn_with("sh", &["-c", "exit 3"]).unwrap();
        let mut result = Ok(());
        for _ in 0..100 {
            result = player.pcm(&[0; 48_000]).await;
            if result.is_err() {
                break;
            }
        }
        assert!(
            matches!(result, Err(PlaybackError::Exited(_))),
            "{result:?}"
        );
        assert!(player.finish().await.is_err());
    }
}
