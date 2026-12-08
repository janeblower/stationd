//! `stationd CONFIG.json`
//! `stationd --mcp-tools URL KEY_FILE`: lists an MCP server's tools, with
//! the key file's token as a bearer token (`-` for none), and exits.
//! `stationd --voice-features FILE.ogg...`: prints each utterance's
//! measurements and how long they took.
//!
//! Local Uniproxy replacement: answers aliced's voice requests with the
//! STT → LLM → TTS cascade described in the config.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, bail};
use futures_util::{Sink, SinkExt, StreamExt};
use stationd::brain::{Brain, Phrase, RULE_ROUTE};
use stationd::capture::{Capture, Utterance};
use stationd::config::{self, Config};
use stationd::fallback::{Attempt, ChainError, Success};
use stationd::journal::log;
use stationd::local_asr::{self, Heard, LocalAsr};
use stationd::proto::Directive;
use stationd::providers::{Transcript, http_client};
use stationd::schedule::Schedule;
use stationd::session::{Effect, Outbound, Reply, Session, UuidIds, VoiceRequest};
use stationd::ui;
use stationd::voice_features::{self, Style};
use stationd::wire::{audio_frame, decode_client, encode_server};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, broadcast, mpsc};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::{Error as WsError, Message};

/// Shown as the recognized text when speech recognition itself failed.
const UNHEARD: &str = "…";
const LOCAL_ROUTE: &str = "local asr";
const BALANCE_CHECK_INTERVAL: Duration = Duration::from_secs(600);
const CONNECTION_CHECK_INTERVAL: Duration = Duration::from_secs(60);
/// Shorter than reqwest's 90 s idle limit, so the pooled connection to the
/// model provider is never dropped for being idle.
const WARM_UP_INTERVAL: Duration = Duration::from_secs(45);
const SCHEDULE_TICK: Duration = Duration::from_secs(1);
const SCHEDULE_FILE: &str = "schedule.json";
/// How soon a «громче» past the night cap is taken back.
const NIGHT_CHECK_INTERVAL: Duration = Duration::from_secs(3);
/// Filler audio the voice refused, as when rate-limited, is tried again then.
const FILLER_CHECK_INTERVAL: Duration = Duration::from_secs(600);

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    rustls::crypto::ring::default_provider()
        .install_default()
        .map_err(|_| anyhow::anyhow!("crypto provider already installed"))?;
    if let [_, flag, url, key_file] = args.as_slice()
        && flag == "--mcp-tools"
    {
        return list_mcp_tools(url, key_file).await;
    }
    if let [_, flag, files @ ..] = args.as_slice()
        && flag == "--voice-features"
    {
        return measure(files);
    }
    if let [_, flag, config_path, phrases @ ..] = args.as_slice()
        && flag == "--ask"
    {
        return ask(Path::new(config_path), phrases).await;
    }
    let [_, config_path] = args.as_slice() else {
        bail!(
            "usage: stationd CONFIG.json | stationd --mcp-tools URL KEY_FILE |              stationd --ask CONFIG.json PHRASE..."
        );
    };
    stationd::journal::to_file_from_env().context("STATIOND_LOG")?;
    let config = Config::load(Path::new(config_path))?;
    stationd::alice::apply_firewall(config.alice());
    let keys = config.load_keys()?;
    let listen = config.listen.clone();
    let ui_settings = config.ui.clone();
    let local = config.local_asr.clone().map(|settings| {
        let words = std::fs::read_to_string(&settings.command_words).unwrap_or_else(|err| {
            log(format_args!(
                "command words {}: {err}",
                settings.command_words
            ));
            String::new()
        });
        Local {
            asr: LocalAsr::follow(&settings.log),
            commands: Arc::new(local_asr::command_words(&words)),
            settings: Arc::new(settings),
        }
    });
    let capture = config
        .capture
        .as_ref()
        .map(|settings| Capture::new(settings, &config.dir));
    let schedule_path = Path::new(config_path).with_file_name(SCHEDULE_FILE);
    let tz = jiff::tz::TimeZone::get(&config.timezone).context("timezone")?;
    let schedule = Arc::new(Schedule::load(Some(schedule_path), tz)?);
    let sounds = TcpListener::bind("127.0.0.1:0")
        .await
        .context("bind the sleep sound server")?;
    let sound_port = sounds.local_addr().context("sleep sound server")?.port();
    let brain = Arc::new(
        Brain::new(config, keys, http_client()?)
            .with_schedule(schedule.clone())
            .with_sounds(sound_port),
    );
    let listener = TcpListener::bind(&listen)
        .await
        .with_context(|| format!("bind {listen}"))?;
    log(format_args!("listening on {listen}"));
    tokio::spawn(prepare_phrases(brain.clone()));
    tokio::spawn(keep_fillers(brain.clone()));
    tokio::spawn(watch_balances(brain.clone()));
    tokio::spawn(watch_connections(brain.clone()));
    tokio::spawn(keep_warm(brain.clone()));
    tokio::spawn(fire_schedule(schedule.clone()));
    tokio::spawn(stationd::skills::sounds::serve(sounds));
    tokio::spawn(keep_night(brain.clone(), schedule.clone()));
    tokio::spawn(stationd::sysload::watch());
    let restart = Arc::new(Notify::new());
    if let Some(settings) = ui_settings {
        let path = PathBuf::from(config_path);
        if let Err(err) = start_ui(settings, path, brain.clone(), restart.clone()).await {
            log(format_args!("ui off: {err:#}"));
        }
    }
    tokio::select! {
        result = accept(listener, brain, schedule, local, capture) => result,
        () = restart.notified() => Err(reexec()),
    }
}

async fn accept(
    listener: TcpListener,
    brain: Arc<Brain>,
    schedule: Arc<Schedule>,
    local: Option<Local>,
    capture: Option<Arc<Capture>>,
) -> anyhow::Result<()> {
    loop {
        let (stream, peer) = listener.accept().await.context("accept")?;
        let brain = brain.clone();
        let local = local.clone();
        let capture = capture.clone();
        let pushes = schedule.subscribe();
        tokio::spawn(async move {
            match serve(stream, brain, pushes, local, capture).await {
                Ok(()) => log(format_args!("{peer}: closed")),
                Err(err) => log(format_args!("{peer}: {err:#}")),
            }
        });
    }
}

/// A broken UI setup is logged, not fatal: the voice assistant matters more.
async fn start_ui(
    settings: config::Ui,
    config_path: PathBuf,
    brain: Arc<Brain>,
    restart: Arc<Notify>,
) -> anyhow::Result<()> {
    let password = std::fs::read_to_string(&settings.password_file)
        .with_context(|| format!("read {}", settings.password_file))?;
    let password = password.trim();
    if password.is_empty() {
        bail!("{} is empty", settings.password_file);
    }
    let dir = config_path.parent().unwrap_or(Path::new("."));
    let tls = ui::tls::load(&settings.tls, dir, &settings.listen).context("tls")?;
    let listener = TcpListener::bind(&settings.listen)
        .await
        .with_context(|| format!("bind {}", settings.listen))?;
    let mut server = ui::Server::new(config_path.clone(), password, brain);
    match &tls {
        Some(tls) => {
            log(format_args!("ui on https://{}", settings.listen));
            log(format_args!("ui certificate SHA-256 {}", tls.fingerprint));
            server.fingerprint = Some(tls.fingerprint.clone());
        }
        None => log(format_args!("ui on http://{}", settings.listen)),
    }
    let acceptor = tls.map(|t| t.acceptor);
    tokio::spawn(ui::serve(listener, Arc::new(server), restart, acceptor));
    Ok(())
}

/// Applies a saved config by starting over in place; returns only on failure,
/// and then the supervisor restarts the daemon instead.
#[cfg(unix)]
fn reexec() -> anyhow::Error {
    use std::os::unix::process::CommandExt;
    let mut args = std::env::args_os();
    let Some(program) = args.next() else {
        return anyhow::anyhow!("restart: no argv[0]");
    };
    let err = std::process::Command::new(program).args(args).exec();
    anyhow::Error::new(err).context("restart")
}

#[cfg(not(unix))]
fn reexec() -> anyhow::Error {
    anyhow::anyhow!("config saved; start stationd again to apply it")
}

async fn prepare_phrases(brain: Arc<Brain>) {
    for phrase in [Phrase::Error, Phrase::NoBalance] {
        if let Err(err) = brain.phrase(phrase).await {
            log(format_args!("{phrase:?} phrase not ready yet: {err}"));
        }
    }
}

async fn keep_fillers(brain: Arc<Brain>) {
    loop {
        match brain.prepare_fillers().await {
            Ok(0) => {}
            Ok(made) => log(format_args!("fillers: {made} phrases made")),
            Err(err) => log(format_args!("fillers: {err}")),
        }
        tokio::select! {
            () = tokio::time::sleep(FILLER_CHECK_INTERVAL) => {}
            () = brain.fillers_wanted() => {}
        }
    }
}

async fn fire_schedule(schedule: Arc<Schedule>) {
    let mut every = tokio::time::interval(SCHEDULE_TICK);
    loop {
        every.tick().await;
        match schedule.fire_due(jiff::Timestamp::now()) {
            Ok(fired) => {
                for e in fired {
                    log(format_args!("{:?} {} due: {}", e.kind, e.id, e.text));
                }
            }
            Err(err) => log(format_args!("schedule: {err:#}")),
        }
    }
}

async fn keep_night(brain: Arc<Brain>, schedule: Arc<Schedule>) {
    let mut every = tokio::time::interval(NIGHT_CHECK_INTERVAL);
    let mut failing = false;
    loop {
        every.tick().await;
        let Some(night) = brain.night() else {
            continue;
        };
        let data = Path::new(stationd::device::QUASAR_DATA);
        match night.enforce(&schedule, data, jiff::Timestamp::now()) {
            Ok(Some(level)) => log(format_args!(
                "night mode: volume {level} lowered to {}",
                night.max_level
            )),
            Ok(None) => failing = false,
            Err(err) if !failing => {
                failing = true;
                log(format_args!("night mode: {err:#}"));
            }
            Err(_) => {}
        }
    }
}

async fn keep_warm(brain: Arc<Brain>) {
    let mut every = tokio::time::interval(WARM_UP_INTERVAL);
    let mut failing = std::collections::BTreeSet::new();
    loop {
        every.tick().await;
        for (provider, result) in brain.warm_up().await {
            match result {
                Err(err) if failing.insert(provider.clone()) => {
                    log(format_args!("warm-up {provider} failed: {err}"))
                }
                Ok(()) if failing.remove(&provider) => {
                    log(format_args!("warm-up {provider} works again"))
                }
                _ => {}
            }
        }
    }
}

async fn watch_balances(brain: Arc<Brain>) {
    let mut every = tokio::time::interval(BALANCE_CHECK_INTERVAL);
    loop {
        every.tick().await;
        for (provider, result) in brain.refresh_balances().await {
            match result {
                Ok(left) => log(format_args!("balance {provider}: {left:.4}")),
                Err(err) => log(format_args!("balance {provider}: check failed: {err}")),
            }
        }
    }
}

/// Reads the server's tool list only; the token never leaves the process
/// except to that server.
async fn list_mcp_tools(url: &str, key_file: &str) -> anyhow::Result<()> {
    use stationd::skills::{mcp, web};
    let conn = config::HttpConnection {
        base_url: url.to_owned(),
        auth: (key_file != "-").then(|| config::HttpAuth {
            header: "Authorization".into(),
            scheme: Some("Bearer".into()),
        }),
        allowed_hosts: Vec::new(),
        health_path: None,
        allow_private: true,
    };
    let client = Arc::new(mcp::Client::once(
        "check",
        web::Api::new(conn, key_file.into()),
    ));
    let tools = tokio::time::timeout(Duration::from_secs(15), client.refresh())
        .await
        .context("timed out")??;
    for t in &tools {
        println!("{} ({}): {}", t.remote, t.name, t.description);
    }
    println!("{} tools", tools.len());
    Ok(())
}

/// Routes and answers each phrase as a voice request would be, printing
/// the text only: no speaker, so the device's tools are not offered.
async fn ask(config_path: &Path, phrases: &[String]) -> anyhow::Result<()> {
    let config = Config::load(config_path)?;
    let keys = config.load_keys()?;
    let brain = Brain::new(config, keys, http_client()?);
    brain.warm_up().await;
    for phrase in phrases {
        let started = Instant::now();
        let decision = brain.route(phrase).await;
        if let Some(d) = &decision {
            let sure = d.confidence.map(|c| format!(" {c:.2}")).unwrap_or_default();
            println!(
                "[{phrase}] route {} by {}{sure} in {} ms{}",
                d.route,
                d.by,
                d.took.as_millis(),
                d.tokens
                    .map(|t| format!(", tokens {} in, {} out", t.prompt, t.completion))
                    .unwrap_or_default()
            );
        }
        let (tx, mut rx) = mpsc::unbounded_channel();
        let thought = brain
            .think_as(phrase, decision.as_ref(), &Style::default(), &tx)
            .await;
        drop(tx);
        while let Some(sentence) = rx.recv().await {
            println!("  > {sentence}");
        }
        match thought {
            Ok(t) => {
                for tool in &t.value.tools {
                    println!("  tool {tool}");
                }
                if let Some(u) = t.value.tokens {
                    let cached = u
                        .cached
                        .map(|c| format!(", {c} cached"))
                        .unwrap_or_default();
                    println!("  tokens {} in, {} out{cached}", u.prompt, u.completion);
                }
                let ms = started.elapsed().as_millis();
                println!("  {} in {ms} ms", t.route);
            }
            Err(err) => println!("  failed: {err}"),
        }
    }
    Ok(())
}

async fn watch_connections(brain: Arc<Brain>) {
    let mut every = tokio::time::interval(CONNECTION_CHECK_INTERVAL);
    loop {
        every.tick().await;
        brain.check_connections().await;
    }
}

/// Progress of one voice request, reported back to its connection.
enum Progress {
    Heard { id: String, text: String },
    Answered { id: String, reply: Reply },
    Speaking { id: String, text: String },
    Audio { id: String, audio: Vec<u8> },
    Spoken { id: String },
    Done { id: String },
}

/// A request left without a spoken answer; `speaking` tells whether its card
/// and speech stream were already sent.
struct Unanswered {
    error: ChainError,
    speaking: bool,
}

fn measure(files: &[String]) -> anyhow::Result<()> {
    for file in files {
        let ogg = std::fs::read(file).with_context(|| format!("read {file}"))?;
        let started = Instant::now();
        let pcm = stationd::speech::convert::ogg_to_pcm(&ogg, voice_features::RATE)?;
        let decoded = started.elapsed();
        let features = voice_features::analyze(&pcm);
        println!(
            "{file}: {} (decode {} ms, analysis {} ms)",
            serde_json::to_string(&features)?,
            decoded.as_millis(),
            (started.elapsed() - decoded).as_millis()
        );
    }
    Ok(())
}

/// The speaker's offline recognizer, tried before cloud recognition.
#[derive(Clone)]
struct Local {
    asr: Arc<LocalAsr>,
    settings: Arc<config::LocalAsr>,
    commands: Arc<HashSet<String>>,
}

async fn serve(
    stream: TcpStream,
    brain: Arc<Brain>,
    mut pushes: broadcast::Receiver<Vec<Directive>>,
    local: Option<Local>,
    capture: Option<Arc<Capture>>,
) -> anyhow::Result<()> {
    let alice = brain.alice_on();
    let keep_credentials = |req: &tokio_tungstenite::tungstenite::handshake::server::Request,
                            resp| {
        if alice {
            stationd::alice::remember_headers(req.headers());
        }
        Ok(resp)
    };
    let ws = tokio_tungstenite::accept_hdr_async(stream, keep_credentials)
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
                    Ok(Message::Binary(data)) => {
                        if alice {
                            stationd::alice::observe(&data);
                        }
                        frame_effects(&mut session, &data)
                    }
                    Ok(Message::Close(_)) => break Ok(()),
                    Ok(_) => Vec::new(),
                    Err(err) => break Err(err),
                };
                for effect in effects {
                    match effect {
                        Effect::Send(out) => send(&mut tx, out).await?,
                        Effect::Answer(req) => {
                            let id = req.message_id.clone();
                            let job = handle(
                                brain.clone(),
                                local.clone(),
                                capture.clone(),
                                req,
                                progress_tx.clone(),
                            );
                            tasks.insert(id, tokio::spawn(job));
                        }
                        Effect::Say { message_id, text } => {
                            let job = say(brain.clone(), message_id.clone(), text, progress_tx.clone());
                            tasks.insert(message_id, tokio::spawn(job));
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
            Ok(directives) = pushes.recv() => {
                let names: Vec<&str> = directives.iter().map(|d| d.name.as_str()).collect();
                log(format_args!("push {}", names.join(", ")));
                send(&mut tx, session.push(directives)).await?;
            }
            Some(progress) = progress_rx.recv() => {
                let out = match progress {
                    Progress::Heard { id, text } => session.recognized(&id, &text),
                    Progress::Answered { id, reply } => session.reply(&id, reply),
                    Progress::Speaking { id, text } => session.begin_reply(&id, &text),
                    Progress::Audio { id, audio } => session.reply_audio(&id, audio),
                    Progress::Spoken { id } => session.end_reply(&id),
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

/// Runs the cascade for one request. A failed request gets a recorded phrase.
async fn handle(
    brain: Arc<Brain>,
    local: Option<Local>,
    capture: Option<Arc<Capture>>,
    req: VoiceRequest,
    progress: mpsc::UnboundedSender<Progress>,
) {
    let id = req.message_id;
    match &req.player {
        Some(p) => log(format_args!(
            "{id}: player {} {} at {} ms",
            p.state, p.stream_id, p.offset_ms
        )),
        None => log(format_args!("{id}: player not reported")),
    }
    brain.set_player(req.player);
    let report = |p| {
        let _ = progress.send(p);
    };
    let started = Instant::now();
    let request_id = req.request_id.as_deref();
    let (verdict, (heard, local_heard)) = tokio::join!(
        brain.assess(&id, request_id, &req.audio),
        hear(&brain, local.as_ref(), &id, &req.audio)
    );
    let verdict = verdict.unwrap_or_default();
    let (text, trusted) = match &heard {
        Ok(ok) => {
            log_stage(&id, "stt", started.elapsed(), ok, &ok.value.text);
            if let Some(t) = ok.value.usage {
                log(format_args!(
                    "{id}: stt tokens {} in, {} out",
                    t.prompt, t.completion
                ));
            }
            (ok.value.text.clone(), ok.route.starts_with(LOCAL_ROUTE))
        }
        Err(err) => {
            log(format_args!("{id}: stt failed: {err}"));
            (UNHEARD.to_owned(), false)
        }
    };
    if let Some(capture) = &capture {
        let ok = heard.as_ref().ok();
        capture.keep(
            req.audio.clone(),
            Utterance {
                message_id: id.clone(),
                request_id: req.request_id.clone(),
                at: jiff::Timestamp::now().to_string(),
                text: ok.map(|s| s.value.text.clone()),
                route: ok.map(|s| s.route.clone()),
                local_text: local_heard.as_ref().map(|h| h.text.clone()),
                local_score: local_heard.and_then(|h| h.score),
                local_used: trusted,
            },
        );
    }
    // The speaker's own recognizer was confident: a command, not a false trigger.
    let dropped = verdict.drop.filter(|_| !trusted);
    if let Some(why) = dropped {
        log(format_args!("{id}: dropped silently ({why}): {text}"));
    }
    report(Progress::Heard {
        id: id.clone(),
        text: if dropped.is_some() {
            String::new()
        } else {
            text.clone()
        },
    });
    if text.is_empty() || dropped.is_some() {
        report(Progress::Done { id });
        return;
    }
    if heard.is_ok() && !trusted && verdict.noisy && voice_features::unsure(&text) {
        reask(&brain, &id, &text, &report).await;
        report(Progress::Done { id });
        return;
    }
    let style = verdict.style();
    let failure = match heard {
        Ok(_) => answer(&brain, &id, &text, &style, started, &report).await,
        Err(error) => Some(Unanswered {
            error,
            speaking: false,
        }),
    };
    if let Some(failure) = failure {
        apologize(&brain, &id, failure, &report).await;
    }
    log(format_args!(
        "{id}: done in {} ms",
        started.elapsed().as_millis()
    ));
    report(Progress::Done { id });
}

/// Asks the user to repeat a phrase that noise may have garbled.
async fn reask(brain: &Brain, id: &str, text: &str, report: &impl Fn(Progress)) {
    log(format_args!(
        "{id}: noisy and unsure of [{text}], asking again"
    ));
    match brain.voice(voice_features::REASK).await {
        Ok(voiced) => report(Progress::Answered {
            id: id.to_owned(),
            reply: Reply {
                text: voice_features::REASK.to_owned(),
                audio: voiced.value,
            },
        }),
        Err(err) => log(format_args!("{id}: tts failed: {err}")),
    }
}

/// Speaks `text` as the answer to a pushed say action's request.
async fn say(
    brain: Arc<Brain>,
    id: String,
    text: String,
    progress: mpsc::UnboundedSender<Progress>,
) {
    log(format_args!("{id}: saying {text}"));
    match brain.voice(&text).await {
        Ok(voiced) => {
            let reply = Reply {
                text,
                audio: voiced.value,
            };
            let _ = progress.send(Progress::Answered {
                id: id.clone(),
                reply,
            });
        }
        Err(err) => log(format_args!("{id}: tts failed: {err}")),
    }
    let _ = progress.send(Progress::Done { id });
}

/// The offline recognizer's phrase when it is there and confident enough,
/// otherwise cloud recognition of `audio`; with the offline phrase, if any.
async fn hear(
    brain: &Brain,
    local: Option<&Local>,
    id: &str,
    audio: &[u8],
) -> (Result<Success<Transcript>, ChainError>, Option<Heard>) {
    let mut heard = None;
    if let Some(Local {
        asr,
        settings,
        commands,
    }) = local
    {
        let wait = Duration::from_millis(settings.wait_ms);
        match asr.take(id, wait).await {
            Some(h) if local_asr::accepts(&h, settings, commands) => {
                let score = h.score.map_or("?".into(), |s| format!("{s:.3}"));
                let ok = Success {
                    value: h.text.clone().into(),
                    route: format!("{LOCAL_ROUTE}, score {score}"),
                    failures: Vec::new(),
                };
                return (Ok(ok), Some(h));
            }
            Some(h) => {
                log(format_args!(
                    "{id}: local phrase [{}] score {:?} not used",
                    h.text, h.score
                ));
                heard = Some(h);
            }
            None => log(format_args!("{id}: no local phrase")),
        }
    }
    let hint = heard.as_ref().map(|h| h.text.as_str());
    (brain.transcribe(audio, hint).await, heard)
}

/// Speaks the answer sentence by sentence while the model is still writing it.
async fn answer(
    brain: &Brain,
    id: &str,
    text: &str,
    style: &Style,
    request_started: Instant,
    report: &impl Fn(Progress),
) -> Option<Unanswered> {
    let started = Instant::now();
    let (said_tx, mut said_rx) = mpsc::unbounded_channel();
    let thinking = async move {
        let decision = brain.route(text).await;
        if let Some(d) = &decision {
            let sure = d.confidence.map(|c| format!(" {c:.2}")).unwrap_or_default();
            let ms = d.took.as_millis();
            log(format_args!(
                "{id}: route {} by {}{sure} in {ms} ms",
                d.route, d.by
            ));
            if let Some(t) = d.tokens {
                log(format_args!(
                    "{id}: route tokens {} in, {} out",
                    t.prompt, t.completion
                ));
            }
        }
        let thought = brain
            .think_as(text, decision.as_ref(), style, &said_tx)
            .await;
        drop(said_tx);
        (thought, started.elapsed())
    };
    let announced = AtomicBool::new(false);
    // Logged once the answer is known to be the model's, not a rule's.
    let first_sentence = std::sync::OnceLock::new();
    // The answer card goes out with the first sentence: aliced needs it
    // before the speech, and the rest is not written yet.
    let sentences = futures_util::stream::poll_fn(|cx| said_rx.poll_recv(cx)).inspect(|first| {
        if !announced.swap(true, Ordering::Relaxed) {
            let _ = first_sentence.set(started.elapsed().as_millis());
            report(Progress::Speaking {
                id: id.to_owned(),
                text: first.clone(),
            });
        }
    });
    let ((thought, thinking_took), unspoken) = tokio::join!(
        thinking,
        speak(brain, id, sentences, style, request_started, report)
    );
    let by_rule = matches!(&thought, Ok(t) if t.route == RULE_ROUTE);
    if let Some(ms) = first_sentence.get().filter(|_| !by_rule) {
        log(format_args!("{id}: llm first sentence after {ms} ms"));
    }
    match thought {
        Ok(thought) => {
            for tool in &thought.value.tools {
                log(format_args!("{id}: tool {tool}"));
            }
            let stage = if by_rule { "reply" } else { "llm" };
            log_stage(id, stage, thinking_took, &thought, &thought.value.text);
            if let Some(t) = thought.value.tokens {
                let cached = t
                    .cached
                    .map(|c| format!(", {c} cached"))
                    .unwrap_or_default();
                log(format_args!(
                    "{id}: llm tokens {} in, {} out{cached}",
                    t.prompt, t.completion
                ));
            }
            if let Some(err) = &thought.value.cut {
                log(format_args!("{id}: llm broke off: {err}"));
            }
        }
        Err(error) => {
            log(format_args!("{id}: llm failed: {error}"));
            let speaking = announced.load(Ordering::Relaxed);
            return Some(Unanswered { error, speaking });
        }
    }
    unspoken.map(|error| Unanswered {
        error,
        speaking: announced.load(Ordering::Relaxed),
    })
}

/// Streams the speech of `sentences`; the first one is announced with
/// `Progress::Speaking` before it is pulled.
async fn speak(
    brain: &Brain,
    id: &str,
    sentences: impl futures_util::Stream<Item = String> + Unpin,
    style: &Style,
    request_started: Instant,
    report: &impl Fn(Progress),
) -> Option<ChainError> {
    let mut spoken = 0;
    let mut sentence_bytes = 0;
    let mut audio_sent = false;
    let result = brain
        .voice_stream(sentences, style, |piece| {
            sentence_bytes += piece.audio.len();
            if let Some(voiced) = &piece.voiced {
                spoken += 1;
                log_sentence(id, spoken, voiced, std::mem::take(&mut sentence_bytes));
            }
            if piece.audio.is_empty() {
                return;
            }
            if !audio_sent {
                audio_sent = true;
                let ms = request_started.elapsed().as_millis();
                log(format_args!("{id}: first audio after {ms} ms"));
            }
            let audio = piece.audio;
            report(Progress::Audio {
                id: id.to_owned(),
                audio,
            });
        })
        .await;
    match result {
        Err(error) if !audio_sent => {
            log(format_args!("{id}: tts failed: {error}"));
            return Some(error);
        }
        Err(error) => log(format_args!(
            "{id}: tts stopped after {spoken} sentences: {error}"
        )),
        Ok(()) => {}
    }
    report(Progress::Spoken { id: id.to_owned() });
    None
}

/// Plays the recorded phrase that explains the failure. If even that is
/// missing, aliced times out and plays its own error sound.
async fn apologize(brain: &Brain, id: &str, failure: Unanswered, report: &impl Fn(Progress)) {
    let phrase = Phrase::for_failure(&failure.error);
    let reply = brain
        .phrase(phrase)
        .await
        .inspect_err(|e| log(format_args!("{id}: {phrase:?} phrase failed: {e}")))
        .ok();
    let id = id.to_owned();
    match (reply, failure.speaking) {
        (Some(reply), false) => report(Progress::Answered { id, reply }),
        (reply, true) => {
            if let Some(reply) = reply {
                let audio = reply.audio;
                report(Progress::Audio {
                    id: id.clone(),
                    audio,
                });
            }
            report(Progress::Spoken { id });
        }
        (None, false) => {}
    }
}

fn log_sentence(id: &str, n: usize, voiced: &Success<Duration>, bytes: usize) {
    let stage = format!("tts {n}");
    log_stage(id, &stage, voiced.value, voiced, &format!("{bytes} bytes"));
}

fn log_stage<T>(id: &str, stage: &str, took: Duration, ok: &Success<T>, what: &str) {
    let skipped: Vec<String> = ok
        .failures
        .iter()
        .map(|Attempt { route, error }| format!("{route}: {error}"))
        .collect();
    log(format_args!(
        "{id}: {stage} {} ms via {}{}: {what}",
        took.as_millis(),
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

fn now_micros() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_micros() as u64)
        .unwrap_or_default()
}
