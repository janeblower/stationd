//! `stationd CONFIG.json`: the speaker.
//! `stationd --version`
//! `stationd --ask CONFIG.json PHRASE...`: prints how each phrase is answered.
//! `stationd --wake MODEL FILE.wav...`: prints where a stock activation
//! model (a directory, or its name under `spotter_models/activation`)
//! hears its word in each 16 kHz recording.
//! `stationd --capture -f IN.wav -o OUT.wav`: runs a raw recording of the
//! microphones through the capture chain, see `mic::capture`.
//! `stationd --yandex-probe [CONFIG.json]`: checks the speaker's identity,
//! keymaster, account and Yandex's cloud, and exits. The config may be left
//! out on Station Lite only.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use stationd_assistant::legacy::brain::{Brain, Phrase};
use stationd_assistant::legacy::capture::Capture;
use stationd_assistant::legacy::config::{self, Config};
use stationd_assistant::legacy::platform::{obey, volume_cue};
use stationd_assistant::legacy::station::Station;
use stationd_assistant::legacy::voice::Speaker;
use stationd_assistant::legacy::voice_features::Style;
use stationd_cloud::legacy::YandexConfig;
use stationd_cloud::legacy::runtime::{self, Native, YandexDeps};
use stationd_core::legacy::schedule::Schedule;
use stationd_core::legacy::{Mic, Sounding, profile};
use stationd_helpers::journal::log;
use stationd_helpers::legacy::http::http_client;
use stationd_hw::legacy::buttons::MicMute;
use stationd_hw::legacy::clock;
use stationd_hw::legacy::ring::Ring;
use stationd_panel::legacy as ui;
use stationd_player::legacy::bluetooth::BluetoothController;
use stationd_player::legacy::duck::Ducker;
use stationd_player::legacy::volume::Volume;
use stationd_wake as wake;
use stationd_wake::legacy::gate::gate;
use stationd_wake::legacy::listen::{self, Ears};
use stationd_wifi::setup::Wifi;
use tokio::net::TcpListener;
use tokio::sync::{Notify, mpsc};

mod platform;

const BALANCE_CHECK_INTERVAL: Duration = Duration::from_secs(600);
const CONNECTION_CHECK_INTERVAL: Duration = Duration::from_secs(60);
/// Shorter than reqwest's 90 s idle limit, so the pooled connection to the
/// model provider is never dropped for being idle.
const WARM_UP_INTERVAL: Duration = Duration::from_secs(45);
const SCHEDULE_TICK: Duration = Duration::from_secs(1);
const SCHEDULE_FILE: &str = "schedule.json";
const YANDEX_SCHEDULE_FILE: &str = "yandex-schedule.json";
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
    if let [_, flag] = args.as_slice()
        && flag == "--version"
    {
        println!("stationd {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    if let [_, flag, model, files @ ..] = args.as_slice()
        && flag == "--wake"
    {
        return spot(Path::new(model), files);
    }
    if let [_, flag, options @ ..] = args.as_slice()
        && flag == "--capture"
    {
        return stationd_mic::capture::run(options);
    }
    if let [_, flag, config_path, phrases @ ..] = args.as_slice()
        && flag == "--ask"
    {
        return ask(Path::new(config_path), phrases).await;
    }
    if let [_, flag, config_path @ ..] = args.as_slice()
        && flag == "--yandex-probe"
        && config_path.len() <= 1
    {
        return yandex_probe(config_path.first().map(Path::new)).await;
    }
    let [_, config_path] = args.as_slice() else {
        bail!(
            "usage: stationd CONFIG.json | --version | --ask CONFIG.json PHRASE... | --wake MODEL FILE.wav... | --capture -f IN.wav -o OUT.wav | --yandex-probe [CONFIG.json]"
        );
    };
    let result = run(Path::new(config_path)).await;
    stationd_helpers::journal::flush();
    result
}

/// Runs the speaker until the panel saves another config.
async fn run(config_path: &Path) -> anyhow::Result<()> {
    stationd_helpers::legacy::journal::to_file_from_env().context("STATIOND_LOG")?;
    let config = Config::load(config_path)?;
    let native = Native::default();
    let alice_takes_phrases = config.alice_takes_phrases();
    let keys = config.load_keys()?;
    let ui_settings = config.ui.clone();
    let platform_cfg = config.platform.clone();
    let yandex_cfg = config.yandex.clone().filter(|y| y.enabled);
    let timezone_name = config.timezone.clone();
    let hw = profile::init(platform_cfg.model);
    log(format_args!("hardware profile: {}", hw.device_type));
    let keys_dir = config.dir.join("keys");
    let capture = config
        .capture
        .as_ref()
        .map(|settings| Capture::new(settings, &config.dir));
    let tz = jiff::tz::TimeZone::get(&config.timezone).context("timezone")?;
    let schedule_path = config_path.with_file_name(SCHEDULE_FILE);
    let schedule = Arc::new(Schedule::load(Some(schedule_path), tz.clone())?);
    let sounds = TcpListener::bind("127.0.0.1:0")
        .await
        .context("bind the sleep sound server")?;
    let sound_port = sounds.local_addr().context("sleep sound server")?.port();

    let ducker = Arc::new(Ducker::speaker());
    put_back_duck(&ducker);
    let ring = Ring::speaker_for(hw, true, platform_cfg.led_color.as_deref());
    let (numbers, clock) = mpsc::unbounded_channel();
    let cue = volume_cue(ring.clone(), numbers);
    let volume = Arc::new(Volume::speaker().with_cue(cue));
    let station = Arc::new(Station::new(volume.clone(), schedule.clone())?);
    let brain = Arc::new(
        Brain::new(config, keys, http_client()?)
            .with_native(native.clone())
            .with_speaker(station.clone(), schedule.clone())
            .with_sounds(sound_port),
    );
    tokio::spawn(prepare_phrases(brain.clone()));
    tokio::spawn(keep_fillers(brain.clone()));
    tokio::spawn(watch_balances(brain.clone()));
    tokio::spawn(watch_connections(brain.clone()));
    tokio::spawn(keep_warm(brain.clone()));
    tokio::spawn(stationd_player::legacy::sounds::serve(sounds));
    tokio::spawn(keep_night(brain.clone(), station.clone()));
    tokio::spawn(stationd_helpers::sysload::watch());
    tokio::spawn(stationd_helpers::sysload::watch_rss(
        stationd_helpers::sysload::DEFAULT_RSS_LIMIT_KB,
        Duration::from_secs(60),
        3,
    ));

    let sounding: Arc<Sounding> = Arc::default();
    let mute = Arc::new(MicMute::default());
    let (button, pressed) = mpsc::unbounded_channel();
    let shown = ring.shown();
    let lost = Duration::from_secs(platform_cfg.wifi_setup_after_min * 60);
    tokio::spawn(stationd_wifi::wifi::set_country(
        platform_cfg.wifi_country.clone(),
    ));
    let wifi = Wifi::start_with(&keys_dir, lost);
    let password = wifi.ap.password.clone();
    platform::start(
        volume.clone(),
        mute.clone(),
        station.clone(),
        sounding.clone(),
        button.clone(),
        ring.clone(),
        wifi.clone(),
        announce_setup(brain.clone()),
    );
    if hw.has_clock {
        tokio::spawn(clock::run(tz, clock, shown, password));
    } else {
        drop((clock, shown, password));
    }

    let mic = Mic::default();
    if let Some(path) = std::env::var_os("STATIOND_PULSE") {
        tokio::spawn(mic.clone().pulse(PathBuf::from(path)));
    }
    stationd_mic::capture::start(mic.clone());
    let commands = command_model(&platform_cfg).map(|model| {
        let (words, heard) = mpsc::unbounded_channel();
        tokio::spawn(obey(heard, sounding.clone(), station.clone()));
        (model, words)
    });
    let off: listen::Mute = {
        let mute = mute.clone();
        Arc::new(move || mute.muted())
    };
    let ears = Ears {
        models: wake_models(&platform_cfg),
        mute: off.clone(),
        button: pressed,
        commands,
    };
    let (spots, spotted) = mpsc::unbounded_channel();
    tokio::spawn(listen::run(ears, mic, spots, sounding.clone()));
    let hear = {
        let brain = brain.clone();
        move |audio| {
            let brain = brain.clone();
            async move { brain.hear_first(audio).await }
        }
    };
    let samples = std::env::var_os("STATIOND_LOG")
        .filter(|_| platform_cfg.wake_samples)
        .map(|log| PathBuf::from(log).with_file_name("wake-samples"));
    let mut heard = Some(gate(spotted, off, hear, samples));

    let prepared = yandex_cfg.and_then(|cfg| {
        runtime::prepare(cfg)
            .map_err(|err| {
                log(format_args!("yandex off, stationd answers itself: {err:#}"));
            })
            .ok()
    });
    if let Some(prepared) = prepared {
        let deps = YandexDeps {
            voice: {
                let brain = brain.clone();
                Arc::new(move |text| {
                    let brain = brain.clone();
                    Box::pin(async move {
                        let said = brain.voice(&text).await;
                        said.map(|s| s.value).map_err(|e| e.to_string())
                    })
                })
            },
            speaker: station.clone(),
            volume,
            player: station.player.clone(),
            schedule,
            ring: ring.clone(),
            ducker: ducker.clone(),
            sounding: sounding.clone(),
            bluetooth: Arc::new(BluetoothController::speaker()),
            mute,
            follow_up: Some(button),
            lang: "ru-RU".into(),
            timezone: timezone_name,
            schedule_ids: config_path.with_file_name(YANDEX_SCHEDULE_FILE),
            pipeline: !alice_takes_phrases,
        };
        let taken = heard.take_if(|_| alice_takes_phrases);
        runtime::start(prepared, deps, &native, taken, station.events());
    }
    if let Some(heard) = heard {
        let speaker = Speaker {
            brain: brain.clone(),
            capture,
            ducker,
            ring,
        };
        let answering = stationd_assistant::legacy::voice::run(
            Arc::new(speaker),
            heard,
            station.events(),
            sounding,
        );
        tokio::spawn(answering);
    }
    // After whoever rings and speaks has subscribed.
    tokio::spawn(fire_schedule(station));

    let restart = Arc::new(Notify::new());
    if let Some(settings) = ui_settings {
        let path = config_path.to_owned();
        if let Err(err) = start_ui(settings, path, brain, restart.clone(), wifi).await {
            log(format_args!("ui off: {err:#}"));
        }
    }
    restart.notified().await;
    Err(reexec())
}

/// The speaker's model and `yandex` section as the daemon takes them from the
/// config, or the defaults without one.
fn probe_settings(
    config_path: Option<&Path>,
) -> anyhow::Result<(profile::HardwareModel, YandexConfig)> {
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
    use stationd_cloud::keymaster::{KeymasterClient, sign_v2_headers};
    use stationd_cloud::legacy::auth::{AuthEndpoints, AuthManager};
    use stationd_cloud::legacy::backend::BackendClient;
    use stationd_cloud::legacy::identity::DeviceIdentity;
    use stationd_cloud::legacy::uniproxy::{UniProxyHandle, UniProxySettings};
    let (model, cfg) = probe_settings(config_path)?;
    let hw = profile::init(model);
    println!(
        "hardware: {} (led={:?}, clock={})",
        hw.device_type, hw.led_kind, hw.has_clock
    );
    let id = DeviceIdentity::load(&cfg, Path::new(stationd_core::legacy::device::QUASAR_DATA))?;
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
        stationd_cloud::legacy::uniproxy_proto::DeviceStateFull {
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
                stationd_cloud::legacy::uniproxy::UniProxyEvent::AliceResponse {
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
                stationd_cloud::legacy::uniproxy::UniProxyEvent::DeferredResponse { response }
                    if response.request_id == req_id =>
                {
                    if let Some(t) = response.answer.map(|a| a.text)
                        && !t.is_empty()
                    {
                        text = t;
                    }
                }
                stationd_cloud::legacy::uniproxy::UniProxyEvent::TtsStart {
                    ref_message_id,
                    stream_id,
                    ..
                } if ref_message_id == msg_id => {
                    tts_stream = Some(stream_id as u32);
                }
                stationd_cloud::legacy::uniproxy::UniProxyEvent::TtsAudio { stream_id, data }
                    if tts_stream == Some(stream_id) =>
                {
                    tts_bytes += data.len();
                }
                stationd_cloud::legacy::uniproxy::UniProxyEvent::StreamClosed { stream_id }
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

/// A stationd that died while answering left the player turned down.
fn put_back_duck(ducker: &Ducker) {
    if let Err(err) = ducker.restore_left() {
        log(format_args!("duck: {err}"));
    }
}

/// A broken UI setup is logged, not fatal: the voice assistant matters more.
async fn start_ui(
    settings: config::Ui,
    config_path: PathBuf,
    brain: Arc<Brain>,
    restart: Arc<Notify>,
    wifi: Arc<Wifi>,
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
    server.wifi = Some(wifi);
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
    stationd_helpers::journal::flush();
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
                Ok(reply) => match stationd_player::legacy::playback::Player::spawn(None) {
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
                stationd_player::legacy::playback::play_stock(NO_INTERNET).await;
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

async fn fire_schedule(station: Arc<Station>) {
    let mut every = tokio::time::interval(SCHEDULE_TICK);
    loop {
        every.tick().await;
        for e in station.fire_due(jiff::Timestamp::now()) {
            log(format_args!("{:?} {} due: {}", e.kind, e.id, e.text));
        }
    }
}

async fn keep_night(brain: Arc<Brain>, station: Arc<Station>) {
    let mut every = tokio::time::interval(NIGHT_CHECK_INTERVAL);
    let mut failing = false;
    loop {
        every.tick().await;
        let Some(night) = brain.night() else {
            continue;
        };
        let data = Path::new(stationd_core::legacy::device::QUASAR_DATA);
        match night.enforce(&*station, &station.schedule, data, jiff::Timestamp::now()) {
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

/// The models of `platform.wake` that load, each with whether its word
/// needs confirming.
fn wake_models(platform: &config::Platform) -> Vec<(wake::Model, bool)> {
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

fn spot(model: &Path, files: &[String]) -> anyhow::Result<()> {
    for file in files {
        let wav = std::fs::read(file).with_context(|| format!("read {file}"))?;
        let speech = stationd_helpers::legacy::convert::parse_wav(&wav)?;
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

#[cfg(test)]
mod tests {
    use profile::HardwareModel;

    use super::*;

    #[test]
    fn the_probe_goes_by_the_config_or_the_defaults() {
        let defaults = (HardwareModel::Auto, YandexConfig::default());
        assert_eq!(probe_settings(None).unwrap(), defaults);

        let path = std::env::temp_dir().join(format!("stationd-probe-{}", uuid::Uuid::new_v4()));
        assert!(probe_settings(Some(&path)).is_err(), "no such file");
        let config = r#"{
            "timezone": "UTC",
            "platform": {"model": "cucumber"},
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
