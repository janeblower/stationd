//! The end of what is said after the wake word, found by the energy of the
//! echo-cancelled microphone stream (`vqe_gain`, 16 kHz).
//!
//! After AGC, speech on `vqe_gain` sits 25–40 dB above the room, with the
//! radio playing too; pauses inside a command stay under 0.7 s. The
//! timings were checked on recordings from the speaker.

use std::time::Duration;

use crate::voice_features::{db, percentile};

const RATE: usize = 16_000;
const FRAME: usize = 320;
const FRAME_MS: usize = 20;
/// A frame is speech this far above the room.
const RISE_DB: f32 = 15.0;
/// The room is the quiet tenth of the audio before the wake word, which
/// holds the word itself.
const NOISE_PERCENTILE: f32 = 0.1;
/// The loudest room assumed while maind's player is turned down: the echo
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    /// Speech, then [`HANGOVER`] of silence.
    Spoken,
    /// No speech within [`NO_SPEECH`].
    Silent,
    /// Still loud at [`MAX_LEN`]: talk around, or the radio.
    Cut,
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
}

impl Detector {
    /// `before` is the audio up to the wake word; its quiet part sets the
    /// level of the room.
    pub fn new(before: &[i16]) -> Self {
        let levels: Vec<f32> = before
            .as_chunks::<FRAME>()
            .0
            .iter()
            .map(|f| level(f))
            .collect();
        Self {
            threshold: percentile(&levels, NOISE_PERCENTILE) + RISE_DB,
            pending: Vec::new(),
            frames: 0,
            speech: 0,
            first: None,
            last: 0,
        }
    }

    /// For a phrase said while maind's player is turned down, which leaves
    /// the room quieter than it was before the word.
    pub fn ducked(self) -> Self {
        Self {
            threshold: self.threshold.min(DUCKED_ROOM_DB + RISE_DB),
            ..self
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
            end = self.step(level(&self.pending[used..used + FRAME]));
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
        if level > self.threshold {
            self.speech += 1;
            self.first.get_or_insert(self.frames);
            self.last = self.frames + 1;
        }
        self.frames += 1;
        let spoken = self.speech >= frames(MIN_SPEECH);
        if spoken && self.frames - self.last >= frames(HANGOVER) {
            Some(End::Spoken)
        } else if !spoken && self.frames >= frames(NO_SPEECH) {
            Some(End::Silent)
        } else if self.frames >= frames(MAX_LEN) {
            Some(End::Cut)
        } else {
            None
        }
    }
}

/// Samples in `span` of the stream.
pub fn samples(span: Duration) -> usize {
    span.as_millis() as usize * RATE / 1000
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
    use crate::speech::convert::ogg_to_pcm;

    /// Runs a recording whose first 2 s precede the wake word.
    fn run(ogg: &[u8]) -> (Option<End>, Detector) {
        let pcm = ogg_to_pcm(ogg, RATE as u32).unwrap();
        let (before, after) = pcm.split_at(samples(Duration::from_secs(2)));
        let mut eou = Detector::new(before);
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
        assert_eq!(end, Some(End::Spoken));
        ends_near(&eou, 1250);
    }

    #[test]
    fn ends_a_command_over_the_radio() {
        // The command ends 1.4 s in; the radio plays on.
        let (end, eou) = run(include_bytes!("eou/fixtures/radio_command.ogg"));
        assert_eq!(end, Some(End::Spoken));
        ends_near(&eou, 1400);
    }

    #[test]
    fn hears_a_command_after_a_loud_radio_is_ducked() {
        // The radio before the word 30 dB louder, as at a high volume; the
        // command after it as recorded.
        let pcm = ogg_to_pcm(
            include_bytes!("eou/fixtures/radio_command.ogg"),
            RATE as u32,
        )
        .unwrap();
        let (before, after) = pcm.split_at(samples(Duration::from_secs(2)));
        let loud: Vec<i16> = before
            .iter()
            .map(|&s| (f32::from(s) * 31.6).clamp(-32_768.0, 32_767.0) as i16)
            .collect();
        let run = |mut eou: Detector| (after.chunks(512).find_map(|b| eou.push(b)), eou);
        let (end, _) = run(Detector::new(&loud));
        assert_eq!(end, Some(End::Silent), "the threshold the radio set");
        let (end, eou) = run(Detector::new(&loud).ducked());
        assert_eq!(end, Some(End::Spoken));
        ends_near(&eou, 1400);
        let (_, quiet) = run(Detector::new(before).ducked());
        assert_eq!(quiet.listened(), run(Detector::new(before)).1.listened());
    }

    #[test]
    fn gives_up_on_silence() {
        let (end, eou) = run(include_bytes!("eou/fixtures/silence.ogg"));
        assert_eq!(end, Some(End::Silent));
        assert_eq!(eou.listened(), NO_SPEECH);
    }

    #[test]
    fn cuts_endless_noise() {
        let quiet = [0; 32_000];
        let loud: Vec<i16> = (0..samples(Duration::from_secs(20)))
            .map(|i| if i % 2 == 0 { 8_000 } else { -8_000 })
            .collect();
        let mut eou = Detector::new(&quiet);
        let end = loud.chunks(512).find_map(|block| eou.push(block));
        assert_eq!(end, Some(End::Cut));
        assert_eq!(eou.listened(), MAX_LEN);
    }

    #[test]
    fn a_short_word_is_enough() {
        let quiet = [0; 32_000];
        let mut eou = Detector::new(&quiet);
        assert_eq!(eou.push(&[8_000; 4_800]), None);
        assert_eq!(eou.push(&quiet[..samples(HANGOVER)]), Some(End::Spoken));
        assert_eq!(eou.speech(), Duration::from_millis(300));
    }
}
