//! Offline recognizer on the speaker's CPU for the phrases asr-golos could
//! not make out: tinyasr behind the Vosk WebSocket protocol.

mod recognizer;
mod server;

use std::net::{Ipv4Addr, TcpListener};
use std::path::Path;
use std::time::Instant;

use anyhow::{Context, Result, bail};
use recognizer::Recognizer;

const WAV_HEADER: usize = 44;

/// musl's own allocator grows with every phrase.
#[cfg(target_env = "musl")]
#[global_allocator]
static ALLOCATOR: dlmalloc::GlobalDlmalloc = dlmalloc::GlobalDlmalloc;

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.as_slice() {
        [dir, flag, files @ ..] if flag == "-f" && !files.is_empty() => {
            run_files(&Recognizer::load(Path::new(dir))?, files)
        }
        [dir, port] => listen(
            &Recognizer::load(Path::new(dir))?,
            port.parse().context("bad port")?,
        ),
        _ => bail!("usage: asr-tiny MODEL_DIR PORT | MODEL_DIR -f FILE.wav..."),
    }
}

fn run_files(recognizer: &Recognizer, files: &[String]) -> Result<()> {
    for file in files {
        let wav = std::fs::read(file).with_context(|| file.clone())?;
        let pcm = server::samples(wav.get(WAV_HEADER..).context("no WAV header")?);
        let start = Instant::now();
        let text = recognizer.transcribe(&pcm)?;
        println!("{file}\t{} ms\t{text}", start.elapsed().as_millis());
    }
    Ok(())
}

fn listen(recognizer: &Recognizer, port: u16) -> Result<()> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))?;
    eprintln!("asr-tiny: listening on 127.0.0.1:{port}");
    for stream in listener.incoming() {
        let served = stream
            .map_err(Into::into)
            .and_then(|s| server::serve(s, |pcm| recognizer.transcribe(pcm)));
        if let Err(err) = served {
            eprintln!("asr-tiny: {err:#}");
        }
    }
    Ok(())
}
