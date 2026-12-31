//! The end of what is said after the wake word, found by the energy of the
//! echo-cancelled microphone stream (`vqe_gain`, 16 kHz).
//!
//! After AGC, speech on `vqe_gain` sits 25–40 dB above the room, with the
//! radio playing too; pauses inside a command stay under 0.7 s. The
//! timings were checked on recordings from the speaker.

use std::collections::VecDeque;
use std::time::Duration;

use stationd_core::{End, MIC_RATE};
use stationd_helpers::dsp::{db, percentile};

const FRAME: usize = 320;
const FRAME_MS: usize = 20;
/// A frame is speech this far above the room.
const RISE_DB: f32 = 15.0;
/// The room is the quiet tenth of the audio before the wake word, which
/// holds the word itself.
const NOISE_PERCENTILE: f32 = 0.1;
/// The quietest room assumed: an all-zero pre-roll (e.g. right after mic
/// unmute or low-gain quantization) must not put the threshold at -105 dB
/// where +/-2 LSB ticks count as speech.
const MIN_ROOM_DB: f32 = -75.0;
/// The loudest room assumed while the player is turned down: the echo
/// of a loud radio before the word would set the threshold above the
/// voice after it. A quiet room is about -57 dB.
const DUCKED_ROOM_DB: f32 = -50.0;
/// Less speech than this is clicks and bumps, not a word.
const MIN_SPEECH: Duration = Duration::from_millis(200);
/// Silence that ends the phrase.
const HANGOVER: Duration = Duration::from_millis(700);
/// Nothing said this long after the wake word: nothing was asked.
const NO_SPEECH: Duration = Duration::from_secs(5);
const MAX_LEN: Duration = Duration::from_secs(15);
/// After a ring the room is measured again on the audio that follows:
/// the quiet tenth of the last [`ROOM_WINDOW`], once there is [`ROOM_MIN`].
const ROOM_WINDOW: Duration = Duration::from_millis(1500);
const ROOM_MIN: Duration = Duration::from_millis(500);

/// What sounded before the wake word, and is quieter after it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Setting {
    Quiet,
    /// The player is turned down for the phrase.
    Ducked,
    /// The phrase cut a ring short. The room before it was the ring under the
    /// echo canceller; after it the room comes back 10 dB louder, and its hum
    /// alone would pass for speech.
    AfterRing,
}

/// Follows the audio after the wake word frame by frame.
pub struct Detector {
    threshold: f32,
    pending: Vec<i16>,
    frames: usize,
    speech: usize,
    first: Option<usize>,
    /// The frame after the last loud one.
    last: usize,
    /// Recent levels, when the room is followed as it goes.
    room: Option<VecDeque<f32>>,
}

impl Detector {
    /// `before` is the audio up to the wake word; its quiet part sets the
    /// level of the room.
    pub fn new(before: &[i16], setting: Setting) -> Self {
        let levels: Vec<f32> = before
            .as_chunks::<FRAME>()
            .0
            .iter()
            .map(|f| level(f))
            .collect();
        let mut room = percentile(&levels, NOISE_PERCENTILE).max(MIN_ROOM_DB);
        if setting != Setting::Quiet {
            room = room.min(DUCKED_ROOM_DB);
        }
        Self {
            threshold: room + RISE_DB,
            pending: Vec::new(),
            frames: 0,
            speech: 0,
            first: None,
            last: 0,
            room: (setting == Setting::AfterRing).then(VecDeque::new),
        }
    }

    /// The level of the room, in dB.
    pub fn room(&self) -> f32 {
        self.threshold - RISE_DB
    }

    /// Takes the next audio; `Some` once the phrase is over.
    pub fn push(&mut self, block: &[i16]) -> Option<End> {
        self.pending.extend_from_slice(block);
        let mut used = 0;
        let mut end = None;
        while end.is_none() && self.pending.len() - used >= FRAME {
            let level = level(&self.pending[used..used + FRAME]);
            end = self.step(level);
            used += FRAME;
        }
        self.pending.drain(..used);
        end
    }

    /// Audio taken so far.
    pub fn listened(&self) -> Duration {
        ms(self.frames)
    }

    /// From the first loud frame to the last.
    pub fn speech(&self) -> Duration {
        ms(self.first.map_or(0, |first| self.last - first))
    }

    fn step(&mut self, level: f32) -> Option<End> {
        let mut threshold = self.threshold;
        if let Some(room) = &mut self.room {
            room.push_back(level);
            if room.len() > frames(ROOM_WINDOW) {
                room.pop_front();
            }
            if room.len() >= frames(ROOM_MIN) {
                let quiet = percentile(room.make_contiguous(), NOISE_PERCENTILE);
                threshold = threshold.max(quiet + RISE_DB);
            }
        }
        if level > threshold {
            self.speech += 1;
            self.first.get_or_insert(self.frames);
            self.last = self.frames + 1;
        }
        self.frames += 1;
        let spoken = self.speech >= frames(MIN_SPEECH);
        if spoken && self.frames - self.last >= frames(HANGOVER) {
            Some(End::Silence)
        } else if !spoken && self.frames >= frames(NO_SPEECH) {
            Some(End::NoSpeech)
        } else if self.frames >= frames(MAX_LEN) {
            Some(End::TooLong)
        } else {
            None
        }
    }
}

/// Samples in `span` of the stream.
pub fn samples(span: Duration) -> usize {
    span.as_millis() as usize * MIC_RATE as usize / 1000
}

fn frames(span: Duration) -> usize {
    span.as_millis() as usize / FRAME_MS
}

fn ms(frames: usize) -> Duration {
    Duration::from_millis((frames * FRAME_MS) as u64)
}

fn level(frame: &[i16]) -> f32 {
    let power = frame
        .iter()
        .map(|&s| (f32::from(s) / 32_768.0).powi(2))
        .sum::<f32>()
        / frame.len() as f32;
    db(power)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::recording;

    /// Runs a recording whose first 2 s precede the wake word.
    fn run(ogg: &[u8]) -> (Option<End>, Detector) {
        let pcm = recording(ogg);
        let (before, after) = pcm.split_at(samples(Duration::from_secs(2)));
        let mut eou = Detector::new(before, Setting::Quiet);
        let end = after.chunks(512).find_map(|block| eou.push(block));
        (end, eou)
    }

    /// The phrase ends within 150 ms of where speech was marked to end.
    fn ends_near(eou: &Detector, speech_end_ms: u64) {
        let got = eou.listened().as_millis();
        let want = u128::from(speech_end_ms) + HANGOVER.as_millis();
        assert!(
            got.abs_diff(want) <= 150,
            "ended after {got} ms, want {want}"
        );
    }

    #[test]
    fn ends_a_command_after_the_wake_word() {
        // «Алиса, …» in a quiet room; the command ends 1.25 s after the word.
        let (end, eou) = run(include_bytes!("eou/fixtures/quiet_command.ogg"));
        assert_eq!(end, Some(End::Silence));
        ends_near(&eou, 1250);
    }

    #[test]
    fn ends_a_command_over_the_radio() {
        // The command ends 1.4 s in; the radio plays on.
        let (end, eou) = run(include_bytes!("eou/fixtures/radio_command.ogg"));
        assert_eq!(end, Some(End::Silence));
        ends_near(&eou, 1400);
    }

    /// `ms` of noise around `db`, a frame in five 9 dB up: a room's hum.
    fn hum(db_level: f32, ms: u64) -> Vec<i16> {
        let amp = 32_768.0 * 10f32.powf(db_level / 20.0) * 2f32.sqrt();
        (0..samples(Duration::from_millis(ms)))
            .map(|i| {
                let up = if (i / FRAME).is_multiple_of(5) {
                    2.8
                } else {
                    1.0
                };
                (amp * up * (i as f32 * 0.37).sin()) as i16
            })
            .collect()
    }

    #[test]
    fn the_room_after_a_ring_is_no_speech() {
        let before = hum(-55.0, 2000);
        let after = hum(-43.0, 8000);
        let end = |eou: &mut Detector| after.chunks(512).find_map(|b| eou.push(b));
        let mut fixed = Detector::new(&before, Setting::Quiet);
        assert_ne!(
            end(&mut fixed),
            Some(End::NoSpeech),
            "the hum passes for speech"
        );
        let mut followed = Detector::new(&before, Setting::AfterRing);
        assert_eq!(end(&mut followed), Some(End::NoSpeech));

        let mut said = hum(-43.0, 300);
        said.extend(hum(-20.0, 900));
        said.extend(hum(-43.0, 2000));
        let mut followed = Detector::new(&before, Setting::AfterRing);
        let end = said.chunks(512).find_map(|b| followed.push(b));
        assert_eq!(end, Some(End::Silence));
        ends_near(&followed, 1200);
    }

    #[test]
    fn hears_a_command_after_a_loud_radio_is_ducked() {
        // The radio before the word 30 dB louder, as at a high volume; the
        // command after it as recorded.
        let pcm = recording(include_bytes!("eou/fixtures/radio_command.ogg"));
        let (before, after) = pcm.split_at(samples(Duration::from_secs(2)));
        let loud: Vec<i16> = before
            .iter()
            .map(|&s| (f32::from(s) * 31.6).clamp(-32_768.0, 32_767.0) as i16)
            .collect();
        let run = |mut eou: Detector| (after.chunks(512).find_map(|b| eou.push(b)), eou);
        let (end, _) = run(Detector::new(&loud, Setting::Quiet));
        assert_eq!(end, Some(End::NoSpeech), "the threshold the radio set");
        let (end, eou) = run(Detector::new(&loud, Setting::Ducked));
        assert_eq!(end, Some(End::Silence));
        ends_near(&eou, 1400);
        let (_, quiet) = run(Detector::new(before, Setting::Ducked));
        assert_eq!(
            quiet.listened(),
            run(Detector::new(before, Setting::Quiet)).1.listened()
        );
    }

    #[test]
    fn gives_up_on_silence() {
        let (end, eou) = run(include_bytes!("eou/fixtures/silence.ogg"));
        assert_eq!(end, Some(End::NoSpeech));
        assert_eq!(eou.listened(), NO_SPEECH);
    }

    #[test]
    fn cuts_endless_noise() {
        let quiet = [0; 32_000];
        let loud: Vec<i16> = (0..samples(Duration::from_secs(20)))
            .map(|i| if i % 2 == 0 { 8_000 } else { -8_000 })
            .collect();
        let mut eou = Detector::new(&quiet, Setting::Quiet);
        let end = loud.chunks(512).find_map(|block| eou.push(block));
        assert_eq!(end, Some(End::TooLong));
        assert_eq!(eou.listened(), MAX_LEN);
    }

    #[test]
    fn a_short_word_is_enough() {
        let quiet = [0; 32_000];
        let mut eou = Detector::new(&quiet, Setting::Quiet);
        assert_eq!(eou.push(&[8_000; 4_800]), None);
        assert_eq!(eou.push(&quiet[..samples(HANGOVER)]), Some(End::Silence));
        assert_eq!(eou.speech(), Duration::from_millis(300));
    }

    #[test]
    fn all_zero_preroll_rejects_quantization_ticks() {
        let quiet = [0; 32_000];
        let mut eou = Detector::new(&quiet, Setting::Quiet);
        assert_eq!(eou.room(), MIN_ROOM_DB);
        let ticks: Vec<i16> = (0..samples(Duration::from_secs(6)))
            .map(|i| if i % 64 == 0 { 2 } else { 0 })
            .collect();
        let end = ticks.chunks(512).find_map(|b| eou.push(b));
        assert_eq!(end, Some(End::NoSpeech));
    }
}
