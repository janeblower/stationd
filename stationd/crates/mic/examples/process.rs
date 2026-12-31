//! Runs a raw recording of all channels through the microphone chain:
//! `process [-P PRESET] -f IN.wav -o OUT.wav`.

use anyhow::{Context, Result, bail, ensure};
use stationd_core::MIC_RATE;
use stationd_helpers::audio::wav;

#[path = "../src/aec.rs"]
mod aec;
#[path = "../src/chain.rs"]
mod chain;
#[path = "../src/chebyshev.rs"]
mod chebyshev;
#[path = "../src/health.rs"]
mod health;
#[path = "../src/high_pass.rs"]
mod high_pass;
#[path = "../src/presets.rs"]
mod presets;

use chain::Chain;
use presets::Preset;

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (mut input, mut output, mut preset) = (None, None, Preset::fallback());
    for pair in args.chunks(2) {
        match pair {
            [flag, file] if flag == "-f" => input = Some(file),
            [flag, file] if flag == "-o" => output = Some(file),
            [flag, name] if flag == "-P" => {
                preset = Preset::named(name).with_context(|| format!("no preset {name:?}"))?;
            }
            _ => bail!("usage: process [-P PRESET] -f IN.wav -o OUT.wav"),
        }
    }
    let input = input.context("needs -f")?;
    let output = output.context("needs -o")?;

    let file = std::fs::read(input).with_context(|| input.clone())?;
    let (channels, rate, pcm) = samples(&file).with_context(|| input.clone())?;
    let wanted = (preset.channels(), preset.rate);
    ensure!(
        (channels, rate) == wanted,
        "the file has {channels} channels at {rate} Hz, the preset needs {wanted:?}"
    );
    let mut chain = Chain::new(preset);
    let mut out = Vec::new();
    for chunk in pcm.chunks(chain.frames() * channels) {
        chain.push(chunk, &mut out, None);
    }
    std::fs::write(output, wav::write(&out, MIC_RATE)).with_context(|| output.clone())
}

/// The channels, the rate and the interleaved samples of a 16-bit WAV file;
/// the reader of `helpers` mixes the channels.
fn samples(file: &[u8]) -> Result<(usize, u32, Vec<i16>)> {
    ensure!(
        file.len() > 12 && &file[..4] == b"RIFF" && &file[8..12] == b"WAVE",
        "not a WAV"
    );
    let mut rest = &file[12..];
    let mut format = None;
    while let Some((head, body)) = rest.split_first_chunk::<8>() {
        let size = u32::from_le_bytes([head[4], head[5], head[6], head[7]]) as usize;
        let chunk = &body[..size.min(body.len())];
        match (&head[..4], format) {
            (b"fmt ", _) if chunk.len() >= 16 => {
                let u16_at = |i: usize| u16::from_le_bytes([chunk[i], chunk[i + 1]]);
                let rate = u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]);
                ensure!((u16_at(0), u16_at(14)) == (1, 16), "not 16-bit PCM");
                format = Some((usize::from(u16_at(2)), rate));
            }
            (b"data", Some((channels, rate))) => {
                let pairs = chunk.as_chunks::<2>().0;
                let pcm = pairs.iter().map(|b| i16::from_le_bytes(*b)).collect();
                return Ok((channels, rate, pcm));
            }
            _ => {}
        }
        rest = &body[(size + size % 2).min(body.len())..];
    }
    bail!("no audio in the file")
}
