use std::io::ErrorKind;
use std::path::Path;

use anyhow::{Context, Result, anyhow};
use tinyasr::{DEFAULT_BEAM, DEFAULT_CONTEXT_SCORE, Models, Transcription};

const LANGUAGE: &str = "ru";
/// A third core gains nothing and is needed for the sound.
const THREADS: usize = 2;
/// The speaker's recordings peak near 0.01, too quiet for tinyasr's VAD.
const PEAK: f32 = 0.5;
const MAX_GAIN: f32 = 100.0;

pub struct Recognizer {
    models: Models,
    hotwords: Vec<String>,
}

impl Recognizer {
    /// Loads `ru.tzf`, `silero_vad.onnx` and, if there, `hotwords.txt`.
    pub fn load(dir: &Path) -> Result<Self> {
        let mut models = Models::load_file(dir.join("ru.tzf"), dir.join("silero_vad.onnx"))
            .map_err(|err| anyhow!("{}: {err}", dir.display()))?;
        models.set_threads(THREADS);
        let hotwords = match std::fs::read_to_string(dir.join("hotwords.txt")) {
            Ok(list) => phrases(&list),
            Err(err) if err.kind() == ErrorKind::NotFound => Vec::new(),
            Err(err) => return Err(err).context("hotwords.txt"),
        };
        Ok(Self { models, hotwords })
    }

    pub fn transcribe(&self, pcm: &[i16]) -> Result<String> {
        let mut speech =
            Transcription::new(&self.models, LANGUAGE, DEFAULT_BEAM).map_err(|err| anyhow!(err))?;
        let hotwords: Vec<&str> = self.hotwords.iter().map(String::as_str).collect();
        speech.set_context_phrases(&hotwords, DEFAULT_CONTEXT_SCORE);
        speech.push(&louder(pcm));
        speech.finish();
        let words: Vec<String> = speech.flatten().map(|word| word.text).collect();
        Ok(words.join(" "))
    }
}

/// One phrase per line, also capitalized: the model writes sentences.
fn phrases(list: &str) -> Vec<String> {
    list.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .flat_map(|line| {
            let mut rest = line.chars();
            let first = rest.next().into_iter().flat_map(char::to_uppercase);
            [line.to_owned(), first.chain(rest).collect()]
        })
        .collect()
}

fn louder(pcm: &[i16]) -> Vec<f32> {
    let peak = pcm.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0);
    let gain = (PEAK * 32768.0 / f32::from(peak.max(1))).min(MAX_GAIN);
    pcm.iter().map(|&s| f32::from(s) / 32768.0 * gain).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quiet_speech_is_raised_to_the_peak() {
        let out = louder(&[0, 328, -164]);
        assert!((out[1] - PEAK).abs() < 1e-3 && (out[2] + PEAK / 2.0).abs() < 1e-3);
    }

    #[test]
    fn silence_and_full_scale_stay_finite() {
        assert_eq!(louder(&[0, 0]), [0.0, 0.0]);
        assert_eq!(louder(&[1]), [MAX_GAIN / 32768.0]);
        assert_eq!(louder(&[i16::MIN]), [-PEAK]);
    }

    #[test]
    fn hotwords_come_in_both_cases_without_blank_lines() {
        assert_eq!(
            phrases("включи свет\r\n\n  яркость \n"),
            ["включи свет", "Включи свет", "яркость", "Яркость"]
        );
    }
}
