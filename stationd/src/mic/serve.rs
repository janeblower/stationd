//! `stationd --capture [-p PORT] [-f FILE.wav|- [-o OUT.wav]]`: the
//! microphone for stationd when maind is not running. Reads LOOPBACK-A, or
//! a WAV of its layout, runs it through the own chain and serves the result
//! on 127.0.0.1:PORT in maind's :9850 framing.
//!
//! With `-f` it waits for the first client, sends as fast as the clients
//! take it and exits at the end of the file; with `-o` it writes the
//! result as a WAV and serves nothing.

use std::io::{ErrorKind, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use anyhow::{Context, bail, ensure};

use super::aec::BLOCK;
use super::clips::{self, Ring};
use super::{CHANNELS, Chain, FACTOR, IN_RATE, OUT_RATE};
use crate::journal::log;
use crate::maind::mic;
use crate::speech::convert::wav;

/// The speaker's own 32-bit `arecord`: stationd is static aarch64-musl and
/// cannot load the 32-bit libasound.
const ARECORD: &str = "arecord";
const DEVICE: &str = "hw:0,2";
const PORT: u16 = 9850;
/// Bytes of one block of the canceller, 16 ms.
const CHUNK: usize = BLOCK * FACTOR * CHANNELS * 2;
/// The device opens with a click at full scale on every microphone: two
/// seconds are neither heard nor learned from.
const SKIPPED: usize = 2 * IN_RATE as usize / (BLOCK * FACTOR);
/// maind sends blocks of 32 ms.
const FRAME: usize = 2 * BLOCK;
const RETRY: Duration = Duration::from_secs(1);

pub fn run(args: &[String]) -> anyhow::Result<()> {
    let (mut file, mut output, mut port) = (None, None, PORT);
    let mut args = args.iter();
    while let Some(flag) = args.next() {
        let value = args
            .next()
            .with_context(|| format!("{flag} needs a value"))?;
        match flag.as_str() {
            "-f" => file = Some(value),
            "-o" => output = Some(value),
            "-p" => port = value.parse().context("-p")?,
            _ => bail!("usage: stationd --capture [-p PORT] [-f FILE.wav|- [-o OUT.wav]]"),
        }
    }
    let Some(file) = file else {
        ensure!(output.is_none(), "-o needs -f");
        return live(port);
    };
    let mut input: Box<dyn Read> = if file == "-" {
        Box::new(std::io::stdin().lock())
    } else {
        Box::new(std::fs::File::open(file).with_context(|| format!("open {file}"))?)
    };
    skip_wav_header(&mut input).with_context(|| file.clone())?;
    if let Some(output) = output {
        let mut pcm = Vec::new();
        process(&mut |chunk| read_chunk(&mut input, chunk), &mut |frame| {
            pcm.extend(frame)
        });
        return std::fs::write(output, wav(&pcm, OUT_RATE))
            .with_context(|| format!("write {output}"));
    }
    let mut clients = Clients::listen(port, true)?;
    log(format_args!("capture: {file}, waiting on 127.0.0.1:{port}"));
    clients.wait()?;
    process(&mut |chunk| read_chunk(&mut input, chunk), &mut |frame| {
        clients.send(frame)
    });
    Ok(())
}

fn live(port: u16) -> anyhow::Result<()> {
    let mut clients = Clients::listen(port, false)?;
    log(format_args!(
        "capture: {DEVICE}, listening on 127.0.0.1:{port}"
    ));
    let mut device = Device::default();
    let mut ring = Ring::new(clips::DIR);
    process(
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
fn process(read: &mut dyn FnMut(&mut [u8]) -> bool, send: &mut dyn FnMut(&[i16])) {
    let mut chain = Chain::new();
    let mut chunk = vec![0; CHUNK];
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

/// Leaves `input` at the samples, which must be LOOPBACK-A's.
fn skip_wav_header(input: &mut dyn Read) -> anyhow::Result<()> {
    let mut riff = [0; 12];
    input.read_exact(&mut riff)?;
    ensure!(&riff[..4] == b"RIFF" && &riff[8..] == b"WAVE", "not a WAV");
    let mut format = None;
    loop {
        let mut head = [0; 8];
        input.read_exact(&mut head).context("no data chunk")?;
        let len = u32::from_le_bytes([head[4], head[5], head[6], head[7]]);
        if &head[..4] == b"data" {
            let expected = Some((1, CHANNELS as u16, IN_RATE, 16));
            ensure!(
                format == expected,
                "need S16, {CHANNELS} channels, {IN_RATE} Hz"
            );
            return Ok(());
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

/// `arecord` on the device, started again whenever it stops.
#[derive(Default)]
struct Device {
    arecord: Option<Child>,
    skip: usize,
}

impl Device {
    /// Fills `chunk`, however long it takes. The chain keeps its state
    /// over a restart: the microphones and the references share the frames.
    fn read(&mut self, chunk: &mut [u8]) {
        loop {
            let Some(child) = &mut self.arecord else {
                match Self::start() {
                    Ok(child) => {
                        self.arecord = Some(child);
                        self.skip = SKIPPED;
                    }
                    Err(err) => {
                        log(format_args!("capture: {ARECORD}: {err}"));
                        std::thread::sleep(RETRY);
                    }
                }
                continue;
            };
            let read = child.stdout.as_mut().map(|out| out.read_exact(chunk));
            if !matches!(read, Some(Ok(()))) {
                let _ = child.kill();
                let status = child.wait();
                log(format_args!("capture: {ARECORD} stopped: {status:?}"));
                self.arecord = None;
                std::thread::sleep(RETRY);
            } else if self.skip > 0 {
                self.skip -= 1;
            } else {
                return;
            }
        }
    }

    fn start() -> std::io::Result<Child> {
        let rate = IN_RATE.to_string();
        let channels = CHANNELS.to_string();
        Command::new(ARECORD)
            .args(["-q", "-D", DEVICE, "-c", &channels, "-r", &rate])
            .args(["-f", "S16_LE", "-t", "raw"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        if let Some(child) = &mut self.arecord {
            let _ = child.kill();
            let _ = child.wait();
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

    fn wav8(frames: usize) -> Vec<u8> {
        let mut file = clips::header((frames * CHANNELS * 2) as u32);
        file.extend((0..frames * CHANNELS).flat_map(|n| ((n % 8 * 100) as i16).to_le_bytes()));
        file
    }

    #[test]
    fn takes_only_wav_of_the_devices_layout() {
        let file = wav8(4);
        let mut input: &[u8] = &file;
        skip_wav_header(&mut input).unwrap();
        assert_eq!(input.len(), 4 * 16);

        let mono = wav(&[0; 16], OUT_RATE);
        assert!(skip_wav_header(&mut mono.as_slice()).is_err());
        assert!(skip_wav_header(&mut &b"RIFF0000WAVE"[..]).is_err());
    }

    #[tokio::test]
    async fn a_file_is_served_in_mainds_frames() {
        let mut clients = Clients::listen(0, true).unwrap();
        let address = clients.listener.local_addr().unwrap();
        let file = wav8(40 * BLOCK * FACTOR);
        let server = std::thread::spawn(move || {
            let mut input: &[u8] = &file;
            skip_wav_header(&mut input).unwrap();
            clients.wait().unwrap();
            process(&mut |chunk| read_chunk(&mut input, chunk), &mut |frame| {
                clients.send(frame)
            });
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
