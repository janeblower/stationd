//! What stationd hears in recordings: `hear MODEL FILE.wav...`, with MODEL the
//! folder of a stock wake word and mono recordings at 16 kHz.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use stationd_core::{MIC_RATE, Mic, Sounding};
use stationd_helpers::audio::wav;
use stationd_wake::{Check, Heard, start};
use tokio::sync::{mpsc, watch};

const BLOCK: usize = 512;
/// Half of a block's sound, so twice as fast as said.
const PACE: Duration = Duration::from_millis(16);
/// Lets the last phrase of a file end.
const REST: usize = 6 * MIC_RATE as usize;

#[tokio::main]
async fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let model = args.next().context("usage: hear MODEL FILE.wav...")?;
    let mic = Mic::new();
    let (_words, words) = watch::channel(vec![model]);
    let (_sounding, sounding) = watch::channel(Sounding::default());
    let (_off, off) = watch::channel(false);
    let (_button, button) = mpsc::unbounded_channel();
    let check: Check = Arc::new(|_| Box::pin(async { Err("no recognizer here".into()) }));
    let dir = Path::new(".");
    let (mut heard, _) = start(dir, words, mic.clone(), sounding, off, button, check);
    for file in args {
        let (rate, mut pcm) = wav::read(&std::fs::read(&file).context(file.clone())?)?;
        ensure!(rate == MIC_RATE, "{file}: {rate} Hz, not {MIC_RATE}");
        pcm.resize(pcm.len() + REST, 0);
        let mut pace = tokio::time::interval(PACE);
        for (i, block) in pcm.chunks(BLOCK).enumerate() {
            pace.tick().await;
            mic.push(block);
            while let Ok(Heard::Spot(spot)) = heard.try_recv() {
                let at = (i * BLOCK) as f32 / MIC_RATE as f32;
                let word = spot.word.unwrap_or_default();
                println!("{file}: «{word}» at {at:.2} s");
                tokio::spawn(async move {
                    if let Ok(Ok(phrase)) = spot.phrase.await {
                        println!("  {:?} after {:?}", phrase.end, phrase.listened);
                    }
                });
            }
        }
    }
    Ok(())
}
