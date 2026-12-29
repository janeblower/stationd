//! The speaker's microphones: ALSA capture through the open Rust VQE chain.
//!
//! `stationd --capture [-P PRESET] [-c vqe_0|vqe_gain] [--agc] -f IN.wav|- -o OUT.wav`
//! runs a raw multi-channel recording through the same chain, with any of the
//! 63 stock device presets.

use std::io::Read;
use std::time::Duration;

use anyhow::{Context, bail, ensure};

use super::aec::BLOCK;
use super::clips::{self, Ring};
use super::pcm::Pcm;
use super::{Chain, OUT_RATE, OutputChannel, Preset};
use crate::journal::log;
use crate::listen::Mic;
use crate::speech::convert::wav;

/// Blocks of 32 ms.
const FRAME: usize = 2 * BLOCK;
const RETRY: Duration = Duration::from_secs(1);

fn chunk_bytes(preset: &Preset) -> usize {
    BLOCK * preset.factor() * preset.channels() * 2
}

/// The device opens with a click at full scale on every microphone: two
/// seconds are neither heard nor learned from.
fn skipped_chunks(preset: &Preset) -> usize {
    2 * preset.in_rate as usize / (BLOCK * preset.factor())
}

/// Feeds `mic` from the speaker's microphones for good, on a thread of its
/// own.
pub fn start(mic: Mic) {
    let run = move || {
        let preset = Preset::detect();
        log(format_args!(
            "capture: {} ({} {})",
            Pcm::display_path(preset),
            preset.name,
            preset.default_output.name()
        ));
        let mut device = Device::new(preset);
        let mut ring = Ring::for_preset(clips::DIR, preset);
        process(
            preset,
            preset.default_output,
            false,
            &mut |chunk| {
                device.read(chunk);
                ring.push(chunk);
                true
            },
            &mut |block| mic.push(block),
        );
    };
    if let Err(err) = std::thread::Builder::new().name("mic".into()).spawn(run) {
        log(format_args!("capture: {err}"));
    }
}

pub fn run(args: &[String]) -> anyhow::Result<()> {
    let (mut file, mut output) = (None, None);
    let (mut preset, mut channel, mut agc) = (None, None, false);
    let mut args = args.iter();
    while let Some(flag) = args.next() {
        match flag.as_str() {
            "--list-presets" => {
                for p in Preset::all() {
                    println!(
                        "{:<36} {}m+{}s ({}ch @ {} Hz) hpf={}Hz gain={}x default={}",
                        p.name,
                        p.mics,
                        p.speakers.len(),
                        p.channels(),
                        p.in_rate,
                        p.hpf_hz,
                        p.omni_gain,
                        p.default_output.name()
                    );
                }
                return Ok(());
            }
            "--agc" => {
                agc = true;
                continue;
            }
            _ => {}
        }
        let value = args
            .next()
            .with_context(|| format!("{flag} needs a value"))?;
        match flag.as_str() {
            "-f" => file = Some(value),
            "-o" => output = Some(value),
            "-c" => {
                channel = Some(
                    OutputChannel::parse(value)
                        .with_context(|| format!("unknown channel {value:?} (vqe_0|vqe_gain)"))?,
                )
            }
            "-P" => {
                preset = Some(Preset::by_name(value).with_context(|| {
                    format!("unknown preset {value:?} (run --capture --list-presets)")
                })?)
            }
            _ => bail!(
                "usage: stationd --capture [--list-presets] [-P PRESET] [-c vqe_0|vqe_gain] [--agc] -f FILE.wav|- -o OUT.wav"
            ),
        }
    }
    let (Some(file), Some(output)) = (file, output) else {
        bail!("needs -f and -o");
    };
    let mut input: Box<dyn Read> = if file == "-" {
        Box::new(std::io::stdin().lock())
    } else {
        Box::new(std::fs::File::open(file).with_context(|| format!("open {file}"))?)
    };
    let (wav_ch, wav_rate) = skip_wav_header(&mut input).with_context(|| file.clone())?;
    let preset = match preset {
        Some(p) => {
            ensure!(
                p.channels() == usize::from(wav_ch) && p.in_rate == wav_rate,
                "WAV is {wav_ch} ch @ {wav_rate} Hz, preset {} expects {} ch @ {} Hz",
                p.name,
                p.channels(),
                p.in_rate
            );
            p
        }
        None => Preset::from_wav(wav_ch, wav_rate).with_context(|| {
            format!("no preset matches {wav_ch} ch @ {wav_rate} Hz (pass -P PRESET)")
        })?,
    };
    let channel = channel.unwrap_or(preset.default_output);
    let mut pcm = Vec::new();
    process(
        preset,
        channel,
        agc,
        &mut |chunk| read_chunk(&mut input, chunk),
        &mut |block| pcm.extend(block),
    );
    std::fs::write(output, wav(&pcm, OUT_RATE)).with_context(|| format!("write {output}"))
}

/// Runs the chain over the chunks `read` fills until it returns false.
fn process(
    preset: &'static Preset,
    channel: OutputChannel,
    agc: bool,
    read: &mut dyn FnMut(&mut [u8]) -> bool,
    send: &mut dyn FnMut(&[i16]),
) {
    let mut chain = Chain::for_preset(preset)
        .with_output_channel(channel)
        .with_agc(agc);
    let mut chunk = vec![0; chunk_bytes(preset)];
    let mut out = Vec::new();
    while read(&mut chunk) {
        let pcm: Vec<i16> = chunk
            .as_chunks::<2>()
            .0
            .iter()
            .map(|b| i16::from_le_bytes(*b))
            .collect();
        chain.push(&pcm, &mut out);
        while out.len() >= FRAME {
            send(&out[..FRAME]);
            out.drain(..FRAME);
        }
    }
}

fn read_chunk(input: &mut dyn Read, chunk: &mut [u8]) -> bool {
    input.read_exact(chunk).is_ok()
}

/// Leaves `input` at the S16_LE PCM samples and returns `(channels, rate)`.
fn skip_wav_header(input: &mut dyn Read) -> anyhow::Result<(u16, u32)> {
    let mut riff = [0; 12];
    input.read_exact(&mut riff)?;
    ensure!(&riff[..4] == b"RIFF" && &riff[8..] == b"WAVE", "not a WAV");
    let mut format = None;
    loop {
        let mut head = [0; 8];
        input.read_exact(&mut head).context("no data chunk")?;
        let len = u32::from_le_bytes([head[4], head[5], head[6], head[7]]);
        if &head[..4] == b"data" {
            let Some((1, chans, rate, 16)) = format else {
                bail!("need S16 PCM WAV");
            };
            ensure!(
                Preset::from_wav(chans, rate).is_some(),
                "unsupported WAV layout ({chans} ch @ {rate} Hz)"
            );
            return Ok((chans, rate));
        }
        let mut body = vec![0; (len + (len & 1)) as usize];
        input.read_exact(&mut body).context("truncated WAV")?;
        if &head[..4] == b"fmt " && body.len() >= 16 {
            let u16_at = |i: usize| u16::from_le_bytes([body[i], body[i + 1]]);
            let rate = u32::from_le_bytes([body[4], body[5], body[6], body[7]]);
            format = Some((u16_at(0), u16_at(2), rate, u16_at(14)));
        }
    }
}

/// The device, opened again whenever it fails.
struct Device {
    preset: &'static Preset,
    pcm: Option<Pcm>,
    skip: usize,
    /// The failure last logged: a device that stays away is not news.
    failed: Option<String>,
}

impl Device {
    fn new(preset: &'static Preset) -> Self {
        Self {
            preset,
            pcm: None,
            skip: 0,
            failed: None,
        }
    }

    /// Fills `chunk`, however long it takes. The chain keeps its state
    /// over a reopening: the microphones and the references share the frames.
    fn read(&mut self, chunk: &mut [u8]) {
        let frame_bytes = 2 * self.preset.channels();
        loop {
            let read = match &mut self.pcm {
                Some(pcm) => pcm.read(chunk),
                None => match Pcm::open_preset(self.preset, chunk.len() / frame_bytes) {
                    Ok(pcm) => {
                        self.pcm = Some(pcm);
                        self.skip = skipped_chunks(self.preset);
                        continue;
                    }
                    Err(err) => Err(err),
                },
            };
            match read {
                Err(err) => {
                    self.pcm = None;
                    self.fail(err.to_string());
                    std::thread::sleep(RETRY);
                }
                Ok(()) if self.skip > 0 => self.skip -= 1,
                Ok(()) => {
                    self.failed = None;
                    return;
                }
            }
        }
    }

    fn fail(&mut self, err: String) {
        if self.failed.as_ref() != Some(&err) {
            let path = Pcm::display_path(self.preset);
            log(format_args!("capture: {path}: {err}"));
            self.failed = Some(err);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mic::{CHANNELS, CUCUMBER_PRESET};

    fn wav8(frames: usize) -> Vec<u8> {
        let mut file = clips::header((frames * CHANNELS * 2) as u32);
        file.extend((0..frames * CHANNELS).flat_map(|n| ((n % 8 * 100) as i16).to_le_bytes()));
        file
    }

    #[test]
    fn takes_only_wav_of_the_devices_layout() {
        let file = wav8(4);
        let mut input: &[u8] = &file;
        assert_eq!(skip_wav_header(&mut input).unwrap(), (8, 96_000));
        assert_eq!(input.len(), 4 * 16);

        let mono = wav(&[0; 16], OUT_RATE);
        assert!(skip_wav_header(&mut mono.as_slice()).is_err());
        assert!(skip_wav_header(&mut &b"RIFF0000WAVE"[..]).is_err());
    }

    #[test]
    fn a_file_goes_through_the_chain_in_blocks() {
        let file = wav8(40 * BLOCK * CUCUMBER_PRESET.factor());
        let mut input: &[u8] = &file;
        let (ch, rate) = skip_wav_header(&mut input).unwrap();
        let preset = Preset::from_wav(ch, rate).unwrap();
        let mut heard = 0;
        process(
            preset,
            preset.default_output,
            false,
            &mut |chunk| read_chunk(&mut input, chunk),
            &mut |block| {
                assert_eq!(block.len(), FRAME);
                heard += block.len();
            },
        );
        // The first chunk fills the decimator, an odd block stays behind.
        assert_eq!(heard, 38 * BLOCK);
    }
}
