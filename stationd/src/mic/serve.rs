//! `stationd --capture [-P PRESET] [-c vqe_0|vqe_gain] [--agc] [-d DEV] [-p PORT] [-f FILE.wav|- [-o OUT.wav]]`:
//! the microphone chain for stationd when maind is not running. Reads ALSA
//! capture or a raw multi-channel WAV, runs it through the open Rust VQE chain
//! using any of the 63 stock device presets, and serves the result on
//! 127.0.0.1:PORT in maind's :9850 framing.
//!
//! With `-f` it waits for the first client, sends as fast as the clients
//! take it and exits at the end of the file; with `-o` it writes the
//! result as a WAV and serves nothing.

use std::io::{ErrorKind, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::time::Duration;

use anyhow::{Context, bail, ensure};

use super::aec::BLOCK;
use super::clips::{self, Ring};
use super::pcm::Pcm;
use super::{Chain, OUT_RATE, OutputChannel, Preset};
use crate::journal::log;
use crate::maind::mic;
use crate::speech::convert::wav;

const PORT: u16 = 9850;
/// maind sends blocks of 32 ms.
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

pub fn run(args: &[String]) -> anyhow::Result<()> {
    let (mut file, mut output, mut port) = (None, None, PORT);
    let (mut preset, mut channel, mut device, mut agc) = (None, None, None, false);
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
            "-p" => port = value.parse().context("-p")?,
            "-d" => device = Some(value.as_str()),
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
                "usage: stationd --capture [--list-presets] [-P PRESET] [-c vqe_0|vqe_gain] [--agc] [-d DEV] [-p PORT] [-f FILE.wav|- [-o OUT.wav]]"
            ),
        }
    }
    let Some(file) = file else {
        ensure!(output.is_none(), "-o needs -f");
        let preset = preset.unwrap_or_else(Preset::detect);
        let channel = channel.unwrap_or(preset.default_output);
        return live(port, preset, channel, agc, device);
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
    if let Some(output) = output {
        let mut pcm = Vec::new();
        process(
            preset,
            channel,
            agc,
            &mut |chunk| read_chunk(&mut input, chunk),
            &mut |frame| pcm.extend(frame),
        );
        return std::fs::write(output, wav(&pcm, OUT_RATE))
            .with_context(|| format!("write {output}"));
    }
    let mut clients = Clients::listen(port, true)?;
    log(format_args!(
        "capture: {file} ({} {}), waiting on 127.0.0.1:{port}",
        preset.name,
        channel.name()
    ));
    clients.wait()?;
    process(
        preset,
        channel,
        agc,
        &mut |chunk| read_chunk(&mut input, chunk),
        &mut |frame| clients.send(frame),
    );
    Ok(())
}

fn live(
    port: u16,
    preset: &'static Preset,
    channel: OutputChannel,
    agc: bool,
    device_override: Option<&str>,
) -> anyhow::Result<()> {
    let mut clients = Clients::listen(port, false)?;
    log(format_args!(
        "capture: {} ({} {}{}), listening on 127.0.0.1:{port}",
        Pcm::display_path(preset, device_override),
        preset.name,
        channel.name(),
        if agc { " +agc" } else { "" }
    ));
    let mut device = Device::new(preset, device_override);
    let mut ring = Ring::for_preset(clips::DIR, preset);
    process(
        preset,
        channel,
        agc,
        &mut |chunk| {
            device.read(chunk);
            ring.push(chunk);
            true
        },
        &mut |frame| clients.send(frame),
    );
    Ok(())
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
    device_override: Option<String>,
    pcm: Option<Pcm>,
    skip: usize,
}

impl Device {
    fn new(preset: &'static Preset, device_override: Option<&str>) -> Self {
        Self {
            preset,
            device_override: device_override.map(str::to_owned),
            pcm: None,
            skip: 0,
        }
    }

    /// Fills `chunk`, however long it takes. The chain keeps its state
    /// over a reopening: the microphones and the references share the frames.
    fn read(&mut self, chunk: &mut [u8]) {
        let frame_bytes = 2 * self.preset.channels();
        let dev = self.device_override.as_deref();
        loop {
            let Some(pcm) = &mut self.pcm else {
                match Pcm::open_preset(self.preset, dev, chunk.len() / frame_bytes) {
                    Ok(pcm) => {
                        self.pcm = Some(pcm);
                        self.skip = skipped_chunks(self.preset);
                    }
                    Err(err) => {
                        log(format_args!(
                            "capture: {}: {err}",
                            Pcm::display_path(self.preset, dev)
                        ));
                        std::thread::sleep(RETRY);
                    }
                }
                continue;
            };
            if let Err(err) = pcm.read(chunk) {
                log(format_args!(
                    "capture: {} stopped: {err}",
                    Pcm::display_path(self.preset, dev)
                ));
                self.pcm = None;
                std::thread::sleep(RETRY);
            } else if self.skip > 0 {
                self.skip -= 1;
            } else {
                return;
            }
        }
    }
}

struct Clients {
    listener: TcpListener,
    streams: Vec<TcpStream>,
    /// Reading a file there is no capture to stall: a slow client is
    /// waited for, not dropped.
    patient: bool,
}

impl Clients {
    fn listen(port: u16, patient: bool) -> anyhow::Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))
            .with_context(|| format!("listen on 127.0.0.1:{port}"))?;
        Ok(Self {
            listener,
            streams: Vec::new(),
            patient,
        })
    }

    fn wait(&mut self) -> anyhow::Result<()> {
        self.streams.push(self.listener.accept()?.0);
        Ok(())
    }

    /// Sends one block to everyone connected by now. A client that cannot
    /// take a whole frame at once is dropped: half a frame would break its
    /// stream.
    fn send(&mut self, samples: &[i16]) {
        let patient = self.patient;
        if self.listener.set_nonblocking(true).is_ok() {
            while let Ok((stream, _)) = self.listener.accept() {
                if stream.set_nonblocking(!patient).is_ok() {
                    self.streams.push(stream);
                }
            }
        }
        let frame = mic::block(samples);
        self.streams.retain_mut(|stream| {
            // What a client sends is its channel request: all get the same.
            let mut request = [0; 256];
            let open = patient
                || match stream.read(&mut request) {
                    Ok(0) => false,
                    Ok(_) => true,
                    Err(err) => {
                        matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted)
                    }
                };
            open && if patient {
                stream.write_all(&frame).is_ok()
            } else {
                matches!(stream.write(&frame), Ok(n) if n == frame.len())
            }
        });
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

    #[tokio::test]
    async fn a_file_is_served_in_mainds_frames() {
        let mut clients = Clients::listen(0, true).unwrap();
        let address = clients.listener.local_addr().unwrap();
        let file = wav8(40 * BLOCK * CUCUMBER_PRESET.factor());
        let server = std::thread::spawn(move || {
            let mut input: &[u8] = &file;
            let (ch, rate) = skip_wav_header(&mut input).unwrap();
            let preset = Preset::from_wav(ch, rate).unwrap();
            clients.wait().unwrap();
            process(
                preset,
                preset.default_output,
                false,
                &mut |chunk| read_chunk(&mut input, chunk),
                &mut |frame| clients.send(frame),
            );
        });
        let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
        let mut heard = 0;
        while let Some(env) = crate::maind::frame::read(&mut stream).await.unwrap() {
            let block = mic::samples(&env).unwrap().unwrap();
            assert_eq!(block.len(), FRAME);
            heard += block.len();
        }
        server.join().unwrap();
        // The first chunk fills the decimator, an odd block stays behind.
        assert_eq!(heard, 38 * BLOCK);
    }
}
