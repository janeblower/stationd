//! Speech played on the speaker itself: Ogg/Opus decoded to PCM and piped
//! into `aplay`. The `speakers` device is a dmix under maind's softvol, so
//! the speech mixes with maind's own playback and follows its volume.

use std::process::Stdio;

use tokio::io::AsyncWriteExt;
use tokio::process::{Child, ChildStdin, Command};

use crate::audio::{Decoder, OPUS_RATE};
use crate::speech::convert::pcm_bytes;

/// The speaker's own 32-bit `aplay`: stationd is static aarch64-musl and
/// cannot share alsa-lib's dmix with maind itself.
const APLAY: &str = "aplay";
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
}

impl Player {
    /// Starts `aplay` for 48 kHz mono speech.
    pub fn spawn() -> Result<Self, PlaybackError> {
        let rate = OPUS_RATE.to_string();
        let args = [
            "-q", "-D", "speakers", "-t", "raw", "-f", "S16_LE", "-r", &rate, "-c", "1", "-",
        ];
        Self::spawn_with(APLAY, &args)
    }

    fn spawn_with(program: &str, args: &[&str]) -> Result<Self, PlaybackError> {
        let mut child = Command::new(program)
            .args(args)
            .stdin(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| PlaybackError::Start(program.to_owned(), e))?;
        let decoder = Decoder::new().map_err(|e| PlaybackError::Decode(e.to_string()))?;
        Ok(Self {
            stdin: child.stdin.take(),
            child,
            pages: OggPackets::default(),
            decoder,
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
        let Some(stdin) = &mut self.stdin else {
            return Err(PlaybackError::Exited("input closed".into()));
        };
        let bytes: Vec<u8> = pcm_bytes(pcm).collect();
        if stdin.write_all(&bytes).await.is_err() {
            self.stdin = None;
            return Err(self.exit().await);
        }
        Ok(())
    }

    /// Waits until everything pushed has been played.
    pub async fn finish(mut self) -> Result<(), PlaybackError> {
        drop(self.stdin.take());
        match self.child.wait().await {
            Ok(status) if status.success() => Ok(()),
            Ok(status) => Err(PlaybackError::Exited(status.to_string())),
            Err(e) => Err(PlaybackError::Exited(e.to_string())),
        }
    }

    /// Cuts playback off at once.
    pub async fn stop(mut self) {
        let _ = self.child.kill().await;
    }

    async fn exit(&mut self) -> PlaybackError {
        let why = match self.child.wait().await {
            Ok(status) => status.to_string(),
            Err(e) => e.to_string(),
        };
        PlaybackError::Exited(why)
    }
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
    use crate::audio::encode_ogg_opus;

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
        let played = crate::audio::pcm_from_le_bytes(&std::fs::read(&out).unwrap());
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
