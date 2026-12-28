//! `stationd CONFIG.json`
//! `stationd --mcp-tools URL KEY_FILE`: lists an MCP server's tools, with
//! the key file's token as a bearer token (`-` for none), and exits.
//! `stationd --voice-features FILE.ogg...`: prints each utterance's
//! measurements and how long they took.
//! `stationd --wake MODEL FILE.wav...`: prints where a stock activation
//! model (a directory, or its name under `spotter_models/activation`)
//! hears its word in each 16 kHz recording.
//! `stationd --wake-shadow MODEL...`: runs the models on maind's microphone
//! beside its spotter and logs how they agree, sending nothing to maind.
//! `stationd --say CONFIG.json TEXT...`: speaks the text through the
//! configured voices on the speaker itself and exits.
//! `stationd --capture`: the microphone without maind, see `mic::serve`.
//! `stationd --unblock`: lets aliced answer the wake word again after
//! `voice.mode = "own"` and exits.
//! `stationd --yandex-probe [CONFIG.json]`: checks the speaker's identity,
//! keymaster, account and Yandex's cloud, and exits. The config may be left
//! out on Station Lite only.
//!
//! Local Uniproxy replacement: answers aliced's voice requests with the
//! STT → LLM → TTS cascade described in the config.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, bail};
use futures_util::{Sink, SinkExt, StreamExt};
use stationd::brain::{Brain, Phrase};
use stationd::capture::Capture;
use stationd::config::{self, Config, VoiceMode};
use stationd::device::RING_ACTION;
use stationd::duck::Ducker;
use stationd::journal::log;
use stationd::local_asr::{self, LocalAsr};
use stationd::maind::{Listener, OwnWake};
use stationd::platform::{self, MicMute, Volume};
use stationd::playback::Player;
use stationd::proto::Directive;
use stationd::providers::http_client;
use stationd::request::{self, Local, Progress};
use stationd::ring::{self, Ring};
use stationd::schedule::Schedule;
use stationd::session::{Effect, Outbound, Session, UuidIds};
use stationd::ui;
use stationd::voice::{Sounding, Speaker};
use stationd::voice_features::{self, Style};
use stationd::wake;
use stationd::wire::{audio_frame, decode_client, encode_server};
use stationd::yandex::YandexConfig;
use stationd::yandex::runtime::{self, Native, YandexDeps};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, broadcast, mpsc};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::{Error as WsError, Message};

const BALANCE_CHECK_INTERVAL: Duration = Duration::from_secs(600);
const CONNECTION_CHECK_INTERVAL: Duration = Duration::from_secs(60);
/// Shorter than reqwest's 90 s idle limit, so the pooled connection to the
/// model provider is never dropped for being idle.
const WARM_UP_INTERVAL: Duration = Duration::from_secs(45);
const SCHEDULE_TICK: Duration = Duration::from_secs(1);
const SCHEDULE_FILE: &str = "schedule.json";
const YANDEX_SCHEDULE_FILE: &str = "yandex-schedule.json";
const OWN_PLATFORM: &str = "STATIOND_OWN_PLATFORM";
/// How soon a «громче» past the night cap is taken back.
const NIGHT_CHECK_INTERVAL: Duration = Duration::from_secs(3);
/// Filler audio the voice refused, as when rate-limited, is tried again then.
const FILLER_CHECK_INTERVAL: Duration = Duration::from_secs(600);
/// The stock words for a speaker without a network, an MP3.
const NO_INTERNET: &str = "/system/vendor/quasar/sounds/ru-RU/no_internet.mp3";

/// musl's own allocator grows without end, the live heap constant, as
/// Home Assistant's megabyte of services is parsed every minute.
#[cfg(target_env = "musl")]
#[global_allocator]
static ALLOCATOR: dlmalloc::GlobalDlmalloc = dlmalloc::GlobalDlmalloc;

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
    if let [_, flag, model, files @ ..] = args.as_slice()
        && flag == "--wake"
    {
        return spot(Path::new(model), files);
    }
    if let [_, flag, model, files @ ..] = args.as_slice()
        && flag == "--vad"
    {
        return run_vad(Path::new(model), files);
    }
    if let [_, flag, models @ ..] = args.as_slice()
        && flag == "--wake-shadow"
    {
        let models: Vec<PathBuf> = models.iter().map(PathBuf::from).collect();
        let models = wake::load(&models);
        anyhow::ensure!(!models.is_empty(), "no model to run");
        stationd::maind::run(Listener::Watch, models, None).await;
        return Ok(());
    }
    if let [_, flag, options @ ..] = args.as_slice()
        && flag == "--capture"
    {
        return stationd::mic::serve::run(options);
    }
    if let [_, flag, config_path, phrases @ ..] = args.as_slice()
        && flag == "--ask"
    {
        return ask(Path::new(config_path), phrases).await;
    }
    if let [_, flag, config_path, words @ ..] = args.as_slice()
        && flag == "--say"
    {
        return say(Path::new(config_path), &words.join(" ")).await;
    }
    if let [_, flag] = args.as_slice()
        && flag == "--unblock"
    {
        put_back_duck(&Ducker::speaker());
        put_back_ring();
        return stationd::maind::unblock().await.context("unblock");
    }
    if let [_, flag, config_path @ ..] = args.as_slice()
        && flag == "--yandex-probe"
        && config_path.len() <= 1
    {
        return yandex_probe(config_path.first().map(Path::new)).await;
    }
    let [_, config_path] = args.as_slice() else {
        bail!(
            "usage: stationd CONFIG.json | stationd --mcp-tools URL KEY_FILE |              stationd --ask CONFIG.json PHRASE... | stationd --say CONFIG.json TEXT... | stationd --wake MODEL FILE.wav... | stationd --wake-shadow MODEL... |              stationd --capture [-p PORT] [-f FILE.wav [-o OUT.wav]] | stationd --unblock | stationd --yandex-probe [CONFIG.json]"
        );
    };
    stationd::journal::to_file_from_env().context("STATIOND_LOG")?;
    let mut config = Config::load(Path::new(config_path))?;
    // Set by S96stationd in the no-maind mode: the file keeps its own mode.
    if std::env::var(OWN_PLATFORM).is_ok_and(|v| !v.is_empty()) {
        config = config.with_own_platform();
        config.validate()?;
        log(format_args!("{OWN_PLATFORM}: platform.own"));
    }
    if config.yandex_runs() {
        config.use_native(Some(Native::default()));
    }
    let native = config.native.clone();
    let alice_takes_phrases = config.alice_takes_phrases();
    // The native session needs no exception: S71netblock is off for it.
    stationd::alice::apply_firewall(config.alice().filter(|_| native.is_none()));
    let keys = config.load_keys()?;
    let listen = config.listen.clone();
    let ui_settings = config.ui.clone();
    let voice_mode = config.voice.mode;
    let own_platform = config.platform.clone();
    let yandex_cfg = config.yandex.clone();
    let timezone_name = config.timezone.clone();
    let hw = platform::profile::init(own_platform.model);
    log(format_args!("hardware profile: {}", hw.device_type));
    let keys_dir = config.dir.join("keys");
    let wake_shadow = config.voice.wake_shadow.clone();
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
    let schedule = Arc::new(
        Schedule::load(Some(schedule_path), tz.clone())?.ringing_here(voice_mode == VoiceMode::Own),
    );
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
    tokio::spawn(stationd::sysload::watch_rss(
        stationd::sysload::DEFAULT_RSS_LIMIT_KB,
        Duration::from_secs(60),
        3,
    ));
    let ducker = Arc::new(Ducker::speaker());
    put_back_duck(&ducker);
    if voice_mode != VoiceMode::Own {
        put_back_ring();
    }
    let mut own_wake = None;
    let mut wifi = None;
    let wake = match voice_mode {
        VoiceMode::Uniproxy => None,
        VoiceMode::Shadow => Some(Listener::Shadow {
            brain: brain.clone(),
            capture: capture.clone(),
        }),
        VoiceMode::Own => {
            let (spots, heard) = mpsc::unbounded_channel();
            let ring = Ring::speaker_for(hw, own_platform.own, own_platform.led_color.as_deref());
            let speaker = Arc::new(Speaker {
                brain: brain.clone(),
                capture: capture.clone(),
                ducker: ducker.clone(),
                ring: ring.clone(),
                own_platform: own_platform.own,
            });
            let pushes = schedule.subscribe_local();
            let sounding: Arc<Sounding> = Arc::default();
            let mut yandex_follow_up: Option<mpsc::UnboundedSender<()>> = None;
            let mut yandex_mute: Option<Arc<MicMute>> = None;
            let (heard, own) = if own_platform.own {
                let (numbers, clock) = mpsc::unbounded_channel();
                let cue = platform::volume_cue(ring.clone(), numbers);
                let volume = Arc::new(Volume::speaker().with_cue(cue));
                let mute = Arc::new(MicMute::default());
                let (button, listen) = mpsc::unbounded_channel();
                yandex_follow_up = Some(button.clone());
                yandex_mute = Some(mute.clone());
                let shown = ring.shown();
                let lost = Duration::from_secs(own_platform.wifi_setup_after_min * 60);
                tokio::spawn(platform::wifi::set_country(
                    own_platform.wifi_country.clone(),
                ));
                let setup = platform::setup::Wifi::start(&keys_dir, lost);
                wifi = Some(setup.clone());
                let password = setup.ap.password.clone();
                platform::start(
                    volume.clone(),
                    mute.clone(),
                    schedule.clone(),
                    Arc::clone(&sounding),
                    button,
                    ring.clone(),
                    setup,
                    announce_setup(brain.clone()),
                );
                if hw.has_clock {
                    tokio::spawn(platform::clock::run(tz, clock, shown, password));
                } else {
                    drop((clock, shown, password));
                }
                let player = Arc::new(platform::Player::new(schedule.clone())?);
                let commands = command_model(&own_platform).map(|model| {
                    let (words, heard) = mpsc::unbounded_channel();
                    tokio::spawn(platform::obey(
                        heard,
                        Arc::clone(&sounding),
                        volume.clone(),
                        schedule.clone(),
                    ));
                    (model, words)
                });
                own_wake = Some(OwnWake {
                    models: own_wake_models(&own_platform),
                    mute: mute.clone(),
                    button: listen,
                    commands,
                });
                let brain = brain.clone();
                let hear = move |audio| {
                    let brain = brain.clone();
                    async move { brain.hear_first(audio).await }
                };
                if own_platform.mic_clips_mb > 0 {
                    stationd::mic::clips::enable(own_platform.mic_clips_mb);
                }
                let samples = std::env::var_os("STATIOND_LOG")
                    .filter(|_| own_platform.wake_samples)
                    .map(|log| PathBuf::from(log).with_file_name("wake-samples"));
                (
                    platform::gate(heard, mute, hear, samples),
                    Some((volume, player)),
                )
            } else {
                (heard, None)
            };
            let yandex = match (yandex_cfg.filter(|y| y.enabled), &own) {
                (Some(cfg), Some((volume, player))) => runtime::prepare(cfg)
                    .map_err(|err| {
                        log(format_args!("yandex off, stationd answers itself: {err:#}"));
                    })
                    .ok()
                    .map(|prepared| (prepared, volume.clone(), player.clone())),
                _ => None,
            };
            tokio::spawn(stationd::maind::execute(schedule.subscribe(), own));
            let mut heard = Some(heard);
            if let Some((prepared, volume, player)) = yandex {
                let deps = YandexDeps {
                    brain: brain.clone(),
                    volume,
                    player,
                    schedule: schedule.clone(),
                    ring: ring.clone(),
                    ducker: ducker.clone(),
                    sounding: Arc::clone(&sounding),
                    bluetooth: Arc::new(platform::bluetooth::BluetoothController::speaker()),
                    mute: yandex_mute.unwrap_or_default(),
                    follow_up: yandex_follow_up,
                    lang: "ru-RU".into(),
                    timezone: timezone_name.clone(),
                    schedule_ids: Path::new(config_path).with_file_name(YANDEX_SCHEDULE_FILE),
                    pipeline: !alice_takes_phrases,
                };
                let taken = heard.take_if(|_| alice_takes_phrases);
                let native = native.unwrap_or_default();
                runtime::start(prepared, deps, &native, taken, schedule.subscribe_local());
            }
            if let Some(heard) = heard {
                tokio::spawn(stationd::voice::run(
                    speaker,
                    heard,
                    pushes,
                    Arc::clone(&sounding),
                ));
            }
            Some(Listener::Own(spots, sounding))
        }
    };
    if voice_mode != VoiceMode::Own {
        // A block left by `own` before a switch back would keep Alice silent.
        tokio::spawn(async {
            match stationd::maind::unblock().await {
                Ok(()) => log(format_args!("aliced unblocked")),
                Err(err) => log(format_args!("unblock: {err}")),
            }
        });
    }
    if let Some(listener) = wake {
        // maind's spots are what the shadow models are held against.
        let shadow = if own_wake.is_some() {
            Vec::new()
        } else {
            wake::load(&wake_shadow)
        };
        tokio::spawn(stationd::maind::run(listener, shadow, own_wake));
    }
    let restart = Arc::new(Notify::new());
    if let Some(settings) = ui_settings {
        let path = PathBuf::from(config_path);
        if let Err(err) = start_ui(settings, path, brain.clone(), restart.clone(), wifi).await {
            log(format_args!("ui off: {err:#}"));
        }
    }
    let result = tokio::select! {
        result = accept(listener, brain, schedule, local, capture, voice_mode) => result,
        () = restart.notified() => Err(reexec()),
    };
    stationd::journal::flush();
    result
}

/// The speaker's model and `yandex` section as the daemon takes them from the
/// config, or the defaults without one.
fn probe_settings(
    config_path: Option<&Path>,
) -> anyhow::Result<(platform::profile::HardwareModel, YandexConfig)> {
    let Some(path) = config_path else {
        return Ok(Default::default());
    };
    let config = Config::load(path)?;
    Ok((config.platform.model, config.yandex.unwrap_or_default()))
}

/// Non-destructive live check of the speaker's hardware identity, OP-TEE
/// `/dev/keymaster_svc`, `account_storage.dat`, `quasar.yandex.net/get_sync_info`,
/// and `uniproxy.alice.yandex.net` `SynchronizeState`. Never prints tokens.
async fn yandex_probe(config_path: Option<&Path>) -> anyhow::Result<()> {
    use stationd::yandex::{
        auth::{AuthEndpoints, AuthManager},
        backend::BackendClient,
        identity::DeviceIdentity,
        keymaster::{KeymasterClient, sign_v2_headers},
        uniproxy::{UniProxyHandle, UniProxySettings},
    };
    let (model, cfg) = probe_settings(config_path)?;
    let hw = platform::profile::init(model);
    println!(
        "hardware: {} (led={:?}, clock={})",
        hw.device_type, hw.led_kind, hw.has_clock
    );
    let id = DeviceIdentity::load(&cfg, Path::new(stationd::device::QUASAR_DATA))?;
    println!(
        "identity: device_id={} type={} uuid={}",
        id.device_id, id.device_type, id.uuid
    );

    let km = Arc::new(KeymasterClient::new(&cfg.keymaster_socket));
    let hdrs = sign_v2_headers(km.as_ref(), "probe=1").await?;
    println!(
        "keymaster: ok ({}={}, sig_len={})",
        hdrs[1].0,
        hdrs[1].1,
        hdrs[2].1.len()
    );

    let http = http_client()?;
    let auth = AuthManager::new(
        http.clone(),
        AuthEndpoints::new(&id.device_name),
        &id.device_id,
        &cfg.account_storage,
    )?;
    let creds = auth
        .credentials()
        .context("no active credentials in account_storage.dat")?;
    println!("auth: uid={} (token redacted)", creds.uid);

    let backend = BackendClient::new(http, &cfg.backend_url, id.clone(), km);
    let sync = backend.get_sync_info(&creds.auth_token).await?;
    println!("backend /get_sync_info: status={:?}", sync.status);
    let glagol = backend.glagol_device_list(&creds.auth_token).await?;
    println!(
        "backend /glagol/device_list: status={:?} devices={}",
        glagol.status,
        glagol.devices.len()
    );

    let settings = UniProxySettings {
        url: cfg.uniproxy_url,
        api_key: cfg.api_key,
        ..UniProxySettings::default()
    };
    let (handle, session_id, mut rx) =
        UniProxyHandle::connect(settings, id.clone(), creds.clone()).await?;
    println!("uniproxy: connected, session_id={session_id}");

    let (msg_id, req_id) = handle.send_text_input(
        &creds.auth_token,
        "привет",
        stationd::yandex::uniproxy_proto::DeviceStateFull {
            device_id: id.device_id.clone(),
            sound_level: 5,
            ..Default::default()
        },
    )?;
    let reply = tokio::time::timeout(std::time::Duration::from_secs(8), async {
        let mut text = String::new();
        let mut tts_bytes = 0usize;
        let mut tts_stream = None;
        while let Ok(ev) = rx.recv().await {
            match ev {
                stationd::yandex::uniproxy::UniProxyEvent::AliceResponse {
                    ref_message_id,
                    response,
                } if ref_message_id == msg_id => {
                    if let Some(speech) = response
                        .voice_response
                        .as_ref()
                        .and_then(|v| v.output_speech.as_ref())
                        .and_then(|o| o.text.as_deref())
                    {
                        text = speech.to_owned();
                    }
                    if text.is_empty()
                        && let Some(resp) = response.response.as_ref()
                    {
                        text = resp
                            .cards
                            .iter()
                            .filter_map(|c| c.text.as_deref())
                            .collect::<Vec<_>>()
                            .join(" ");
                    }
                }
                stationd::yandex::uniproxy::UniProxyEvent::DeferredResponse { response }
                    if response.request_id == req_id =>
                {
                    if let Some(t) = response.answer.map(|a| a.text)
                        && !t.is_empty()
                    {
                        text = t;
                    }
                }
                stationd::yandex::uniproxy::UniProxyEvent::TtsStart {
                    ref_message_id,
                    stream_id,
                    ..
                } if ref_message_id == msg_id => {
                    tts_stream = Some(stream_id as u32);
                }
                stationd::yandex::uniproxy::UniProxyEvent::TtsAudio { stream_id, data }
                    if tts_stream == Some(stream_id) =>
                {
                    tts_bytes += data.len();
                }
                stationd::yandex::uniproxy::UniProxyEvent::StreamClosed { stream_id }
                    if tts_stream == Some(stream_id as u32) =>
                {
                    break;
                }
                _ => {}
            }
        }
        (text, tts_bytes)
    })
    .await;
    match reply {
        Ok((text, tts_bytes)) => {
            println!("uniproxy TextInput(\"привет\"): reply={text:?}, tts_bytes={tts_bytes}");
        }
        Err(_) => {
            println!("uniproxy TextInput(\"привет\"): timeout waiting for reply");
        }
    }
    Ok(())
}

/// A stationd that died while answering left maind's player turned down.
fn put_back_duck(ducker: &Ducker) {
    if let Err(err) = ducker.restore_left() {
        log(format_args!("duck: {err}"));
    }
}

/// A stationd that died while answering left the ring or the logo lit.
fn put_back_ring() {
    for (fb, left) in [(ring::FB, ring::LEFT), (ring::LOGO_FB, ring::LOGO_LEFT)] {
        if let Err(err) = ring::restore_left(Path::new(fb), Path::new(left)) {
            log(format_args!("ring: {err}"));
        }
    }
}

async fn accept(
    listener: TcpListener,
    brain: Arc<Brain>,
    schedule: Arc<Schedule>,
    local: Option<Local>,
    capture: Option<Arc<Capture>>,
    mode: VoiceMode,
) -> anyhow::Result<()> {
    loop {
        let (stream, peer) = listener.accept().await.context("accept")?;
        let brain = brain.clone();
        let local = local.clone();
        let capture = capture.clone();
        let pushes = schedule.subscribe();
        tokio::spawn(async move {
            match serve(stream, brain, pushes, local, capture, mode).await {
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
    wifi: Option<Arc<platform::setup::Wifi>>,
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
    server.wifi = wifi;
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
    stationd::journal::flush();
    let err = std::process::Command::new(program).args(args).exec();
    anyhow::Error::new(err).context("restart")
}

#[cfg(not(unix))]
fn reexec() -> anyhow::Error {
    anyhow::anyhow!("config saved; start stationd again to apply it")
}

/// Says how to set up Wi-Fi, in the words recorded while there was a
/// network, else with the stock «no internet».
fn announce_setup(brain: Arc<Brain>) -> impl Fn() + Send + 'static {
    move || {
        let brain = brain.clone();
        tokio::spawn(async move {
            let played = match brain.phrase(Phrase::NoWifi).await {
                Ok(reply) => match stationd::playback::Player::spawn(None) {
                    Ok(mut player) => match player.push(&reply.audio).await {
                        Ok(()) => player.finish().await.map_err(|e| e.to_string()),
                        Err(err) => Err(err.to_string()),
                    },
                    Err(err) => Err(err.to_string()),
                },
                Err(err) => Err(err.to_string()),
            };
            if let Err(err) = played {
                log(format_args!("wifi setup phrase: {err}"));
                stationd::playback::play_stock(NO_INTERNET).await;
            }
        });
    }
}

async fn prepare_phrases(brain: Arc<Brain>) {
    for phrase in [Phrase::Error, Phrase::NoBalance, Phrase::NoWifi] {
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

async fn say(config_path: &Path, text: &str) -> anyhow::Result<()> {
    let config = Config::load(config_path)?;
    let keys = config.load_keys()?;
    let brain = Brain::new(config, keys, http_client()?);
    let mut player = Player::spawn(None)?;
    let started = Instant::now();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let brain = &brain;
    let speaking = async move {
        let sentence = futures_util::stream::iter([text.to_owned()]);
        let spoken = brain
            .voice_stream(sentence, &Style::default(), |piece| {
                let _ = tx.send(piece.audio);
            })
            .await;
        drop(tx);
        spoken
    };
    let playing = async move {
        let mut first = true;
        while let Some(ogg) = rx.recv().await {
            if first && !ogg.is_empty() {
                first = false;
                log(format_args!(
                    "first audio after {} ms",
                    started.elapsed().as_millis()
                ));
            }
            player.push(&ogg).await?;
        }
        player.finish().await
    };
    let (spoken, played) = tokio::join!(speaking, playing);
    spoken?;
    played?;
    Ok(())
}

async fn watch_connections(brain: Arc<Brain>) {
    let mut every = tokio::time::interval(CONNECTION_CHECK_INTERVAL);
    loop {
        every.tick().await;
        brain.check_connections().await;
    }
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

/// The models of `platform.wake` that load, each with whether its word
/// needs confirming.
fn own_wake_models(platform: &config::Platform) -> Vec<(wake::Model, bool)> {
    let models: Vec<_> = platform
        .wake
        .iter()
        .filter_map(|name| {
            match wake::Model::load(name).and_then(|model| match &platform.wake_verify {
                Some(helper) => model.with_verifier(name, helper),
                None => Ok(model),
            }) {
                Ok(model) => Some((model, platform.wake_confirm.contains(name))),
                Err(err) => {
                    log(format_args!("wake: {err:#}"));
                    None
                }
            }
        })
        .collect();
    if models.is_empty() {
        log(format_args!(
            "wake: no model, only the action button listens"
        ));
    }
    models
}

/// The stock command model with the words of `platform.commands`, if any.
fn command_model(platform: &config::Platform) -> Option<wake::Model> {
    if platform.commands.is_empty() {
        return None;
    }
    let keep: Vec<&str> = platform.commands.iter().map(String::as_str).collect();
    match wake::Model::load(Path::new(wake::COMMAND)) {
        Ok(model) => {
            let model = model.only(&keep);
            if model.words().next().is_none() {
                log(format_args!("commands: none of {keep:?} in the model"));
                return None;
            }
            Some(model)
        }
        Err(err) => {
            log(format_args!("commands: {err:#}"));
            None
        }
    }
}

fn run_vad(model: &Path, files: &[String]) -> anyhow::Result<()> {
    for file in files {
        let wav = std::fs::read(file).with_context(|| format!("read {file}"))?;
        let speech = stationd::speech::convert::parse_wav(&wav)?;
        anyhow::ensure!(speech.rate == 16_000, "{file}: {} Hz", speech.rate);
        let mut vad = wake::vad::Vad::load(model)?;
        let started = Instant::now();
        for (i, block) in speech.pcm.chunks(512).enumerate() {
            for ev in vad.feed(block) {
                let at = (i * 512) as f64 / 16_000.0;
                println!("{file}: {ev:?} at {at:.2} s (p={:.2})", vad.speech_prob());
            }
        }
        let audio = speech.pcm.len() as f64 / 16_000.0;
        let took = started.elapsed().as_secs_f64();
        println!(
            "{file}: {audio:.1} s in {took:.2} s, {:.1}% of a core",
            100.0 * took / audio.max(1e-6)
        );
    }
    Ok(())
}

fn spot(model: &Path, files: &[String]) -> anyhow::Result<()> {
    for file in files {
        let wav = std::fs::read(file).with_context(|| format!("read {file}"))?;
        let speech = stationd::speech::convert::parse_wav(&wav)?;
        anyhow::ensure!(speech.rate == 16_000, "{file}: {} Hz", speech.rate);
        let mut detector = wake::Detector::new(wake::Model::load(model)?);
        let started = Instant::now();
        for block in speech.pcm.chunks(512) {
            for hit in detector.push(block) {
                let at = hit.frame as f64 / 100.0;
                println!(
                    "{file}: «{}» at {at:.2} s, score {:.2}",
                    detector.name(hit.word),
                    hit.score
                );
            }
        }
        let audio = speech.pcm.len() as f64 / 16_000.0;
        let took = started.elapsed().as_secs_f64();
        println!(
            "{file}: {audio:.0} s in {took:.1} s, {:.1}% of a core",
            100.0 * took / audio
        );
    }
    Ok(())
}

async fn serve(
    stream: TcpStream,
    brain: Arc<Brain>,
    mut pushes: broadcast::Receiver<Vec<Directive>>,
    local: Option<Local>,
    capture: Option<Arc<Capture>>,
    mode: VoiceMode,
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
                            let job = request::handle(
                                brain.clone(),
                                local.clone(),
                                None,
                                capture.clone(),
                                req,
                                progress_tx.clone(),
                            );
                            tasks.insert(id, tokio::spawn(job));
                        }
                        Effect::Say { message_id, text } => {
                            let job = request::say(brain.clone(), message_id.clone(), text, progress_tx.clone());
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
            Ok(mut directives) = pushes.recv() => {
                // In own mode stationd carries out everything itself, on maind.
                directives.retain(|d| mode != VoiceMode::Own && d.name != RING_ACTION);
                if directives.is_empty() {
                    continue;
                }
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

#[cfg(test)]
mod tests {
    use stationd::platform::profile::HardwareModel;

    use super::*;

    #[test]
    fn the_probe_goes_by_the_config_or_the_defaults() {
        let defaults = (HardwareModel::Auto, YandexConfig::default());
        assert_eq!(probe_settings(None).unwrap(), defaults);

        let path = std::env::temp_dir().join(format!("stationd-probe-{}", uuid::Uuid::new_v4()));
        assert!(probe_settings(Some(&path)).is_err(), "no such file");
        let config = r#"{
            "listen": "127.0.0.1:0",
            "timezone": "UTC",
            "voice": {"mode": "own"},
            "platform": {"own": true, "model": "cucumber"},
            "yandex": {"enabled": true, "software_version": "1.2", "device_name": "Миди"}
        }"#;
        std::fs::write(&path, config).unwrap();
        let settings = probe_settings(Some(&path));
        std::fs::remove_file(&path).unwrap();
        let (model, yandex) = settings.unwrap();
        assert_eq!(model, HardwareModel::Cucumber);
        assert_eq!(yandex.software_version.as_deref(), Some("1.2"));
        assert_eq!(yandex.device_name.as_deref(), Some("Миди"));
    }
}
