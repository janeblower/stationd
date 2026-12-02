//! `stationd CONFIG.json`
//!
//! Local Uniproxy replacement: answers aliced's voice requests with the
//! STT → LLM → TTS cascade described in the config.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, bail};
use futures_util::{Sink, SinkExt, StreamExt};
use stationd::brain::Brain;
use stationd::config::Config;
use stationd::fallback::{Attempt, Success};
use stationd::providers::http_client;
use stationd::session::{Effect, Outbound, Reply, Session, UuidIds, VoiceRequest};
use stationd::wire::{audio_frame, decode_client, encode_server};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::{Error as WsError, Message};

/// Shown as the recognized text when speech recognition itself failed.
const UNHEARD: &str = "…";

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let [_, config_path] = args.as_slice() else {
        bail!("usage: stationd CONFIG.json");
    };
    rustls::crypto::ring::default_provider()
        .install_default()
        .map_err(|_| anyhow::anyhow!("crypto provider already installed"))?;
    let config = Config::load(Path::new(config_path))?;
    let keys = config.load_keys()?;
    let listen = config.listen.clone();
    let brain = Arc::new(Brain::new(config, keys, http_client()?));
    let listener = TcpListener::bind(&listen)
        .await
        .with_context(|| format!("bind {listen}"))?;
    log(format_args!("listening on {listen}"));
    tokio::spawn(prepare_error_reply(brain.clone()));
    loop {
        let (stream, peer) = listener.accept().await.context("accept")?;
        let brain = brain.clone();
        tokio::spawn(async move {
            match serve(stream, brain).await {
                Ok(()) => log(format_args!("{peer}: closed")),
                Err(err) => log(format_args!("{peer}: {err:#}")),
            }
        });
    }
}

async fn prepare_error_reply(brain: Arc<Brain>) {
    if let Err(err) = brain.error_reply().await {
        log(format_args!("error phrase not ready yet: {err}"));
    }
}

/// Progress of one voice request, reported back to its connection.
enum Progress {
    Heard { id: String, text: String },
    Answered { id: String, reply: Reply },
    Done { id: String },
}

async fn serve(stream: TcpStream, brain: Arc<Brain>) -> anyhow::Result<()> {
    let ws = tokio_tungstenite::accept_async(stream)
        .await
        .context("handshake")?;
    let (mut tx, mut rx) = ws.split();
    let mut session = Session::new(UuidIds);
    let (progress_tx, mut progress_rx) = mpsc::unbounded_channel();
    let mut tasks: HashMap<String, JoinHandle<()>> = HashMap::new();
    let result = loop {
        tokio::select! {
            msg = rx.next() => {
                let Some(msg) = msg else { break Ok(()) };
                let effects = match msg.context("read") {
                    Ok(Message::Binary(data)) => frame_effects(&mut session, &data),
                    Ok(Message::Close(_)) => break Ok(()),
                    Ok(_) => Vec::new(),
                    Err(err) => break Err(err),
                };
                for effect in effects {
                    match effect {
                        Effect::Send(out) => send(&mut tx, out).await?,
                        Effect::Answer(req) => {
                            let id = req.message_id.clone();
                            let job = handle(brain.clone(), req, progress_tx.clone());
                            tasks.insert(id, tokio::spawn(job));
                        }
                        Effect::Cancel { message_id } => {
                            if let Some(task) = tasks.remove(&message_id) {
                                task.abort();
                                log(format_args!("{message_id}: cancelled"));
                            }
                        }
                    }
                }
            }
            Some(progress) = progress_rx.recv() => {
                let out = match progress {
                    Progress::Heard { id, text } => session.recognized(&id, &text),
                    Progress::Answered { id, reply } => session.reply(&id, reply),
                    Progress::Done { id } => {
                        tasks.remove(&id);
                        Vec::new()
                    }
                };
                for o in out {
                    send(&mut tx, o).await?;
                }
            }
        }
    };
    tasks.values().for_each(JoinHandle::abort);
    result
}

fn frame_effects(session: &mut Session<UuidIds>, data: &[u8]) -> Vec<Effect> {
    match decode_client(data) {
        Ok(frame) => session.on_frame(frame, now_micros()),
        Err(err) => {
            log(format_args!(
                "undecodable frame ({} bytes): {err}",
                data.len()
            ));
            Vec::new()
        }
    }
}

/// Runs the cascade for one request. When nothing can be said, aliced times
/// out and plays its own error sound.
async fn handle(brain: Arc<Brain>, req: VoiceRequest, progress: mpsc::UnboundedSender<Progress>) {
    let id = req.message_id;
    let report = |p| {
        let _ = progress.send(p);
    };
    let started = Instant::now();
    let heard = brain.transcribe(&req.audio).await;
    let text = match &heard {
        Ok(ok) => {
            log_stage(&id, "stt", started, ok, &ok.value);
            ok.value.clone()
        }
        Err(err) => {
            log(format_args!("{id}: stt failed: {err}"));
            UNHEARD.to_owned()
        }
    };
    report(Progress::Heard {
        id: id.clone(),
        text: text.clone(),
    });
    if text.is_empty() {
        report(Progress::Done { id });
        return;
    }
    let reply = match heard {
        Ok(_) => answer(&brain, &id, &text).await,
        Err(_) => None,
    };
    let reply = match reply {
        Some(reply) => Some(reply),
        None => brain
            .error_reply()
            .await
            .inspect_err(|err| log(format_args!("{id}: error phrase failed: {err}")))
            .ok(),
    };
    if let Some(reply) = reply {
        report(Progress::Answered {
            id: id.clone(),
            reply,
        });
    }
    log(format_args!(
        "{id}: done in {} ms",
        started.elapsed().as_millis()
    ));
    report(Progress::Done { id });
}

async fn answer(brain: &Brain, id: &str, text: &str) -> Option<Reply> {
    let started = Instant::now();
    let thought = brain
        .think(text)
        .await
        .inspect_err(|err| log(format_args!("{id}: llm failed: {err}")))
        .ok()?;
    log_stage(id, "llm", started, &thought, &thought.value);
    let started = Instant::now();
    let voiced = brain
        .voice(&thought.value)
        .await
        .inspect_err(|err| log(format_args!("{id}: tts failed: {err}")))
        .ok()?;
    let size = format!("{} bytes", voiced.value.len());
    log_stage(id, "tts", started, &voiced, &size);
    Some(Reply {
        text: thought.value,
        audio: voiced.value,
    })
}

fn log_stage<T>(id: &str, stage: &str, started: Instant, ok: &Success<T>, what: &str) {
    let skipped: Vec<String> = ok
        .failures
        .iter()
        .map(|Attempt { route, error }| format!("{route}: {error}"))
        .collect();
    log(format_args!(
        "{id}: {stage} {} ms via {}{}: {what}",
        started.elapsed().as_millis(),
        ok.route,
        if skipped.is_empty() {
            String::new()
        } else {
            format!(" after [{}]", skipped.join("; "))
        },
    ));
}

async fn send<S>(tx: &mut S, out: Outbound) -> anyhow::Result<()>
where
    S: Sink<Message, Error = WsError> + Unpin,
{
    let bytes = match out {
        Outbound::Proto(msg) => encode_server(&msg),
        Outbound::Audio { stream, data } => audio_frame(stream, &data),
    };
    tx.send(Message::Binary(bytes.into()))
        .await
        .context("write")
}

fn log(msg: std::fmt::Arguments<'_>) {
    let now = jiff::Timestamp::now().strftime("%H:%M:%S%.3f");
    eprintln!("{now} {msg}");
}

fn now_micros() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_micros() as u64)
        .unwrap_or_default()
}
