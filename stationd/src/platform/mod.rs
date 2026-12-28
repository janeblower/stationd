//! `platform.own`: what `maind --platformd` did that the speaker needs
//! without maind. Wi-Fi recovery and setup, the volume at start, the buttons, the
//! segment clock, the clock file and the TCP congestion control; and the
//! player of `maind --mediad`.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tokio::sync::mpsc;

use crate::device::{
    QUASAR_DATA, audio_stop_directive, player_pause_directives, say_directive, stop_directive,
    volume_now,
};
use crate::eou;
use crate::journal::log;
use crate::maind::{CONFIRM_BEFORE, Confirm, Spot};
use crate::playback;
use crate::proto::Directive;
use crate::ring::{Flash, Ring, Show};
use crate::schedule::Schedule;
use crate::voice::{Heeding, Sounding};

pub mod bluetooth;
pub mod buttons;
pub mod clock;
pub mod dsp;
mod hls;
pub mod player;
pub mod profile;
pub mod setup;
pub mod time_sync;
pub mod volume;
pub mod wifi;
pub mod wpa;

/// The most the wake word clips of [`gate`] take on disk: about 350.
const SAMPLES_MAX: u64 = 16 << 20;

pub use buttons::MicMute;
pub use player::Player;
pub use volume::Volume;

/// Read by onboot.sh's set_monotonic_time.sh: the clock never starts
/// behind it.
const MONOTONIC_TIME: &str = "/data/quasar/data/monotonic_time";
/// Child-lock flag from `quasar.cfg` (`builtin_buttons_capability.flag_path_override`).
pub const BUTTONS_BLOCKED_FILE: &str = "/data/quasar/data/button_click_prohibited";
static BUTTONS_BLOCKED: AtomicBool = AtomicBool::new(false);

/// Returns whether touch buttons (`VolumeUp`/`VolumeDown`/short `Action`) are blocked (child lock).
pub fn buttons_blocked() -> bool {
    BUTTONS_BLOCKED.load(Ordering::Relaxed)
}

/// Sets touch button child-lock state and persists it to [`BUTTONS_BLOCKED_FILE`].
pub fn set_buttons_blocked(blocked: bool) {
    BUTTONS_BLOCKED.store(blocked, Ordering::Relaxed);
    let val = if blocked { "1" } else { "0" };
    if let Err(err) = std::fs::write(BUTTONS_BLOCKED_FILE, val) {
        log(format_args!("buttons_blocked persist: {err}"));
    }
}

fn load_buttons_blocked() {
    if let Ok(text) = std::fs::read_to_string(BUTTONS_BLOCKED_FILE) {
        let blocked = matches!(text.trim(), "1" | "true" | "yes");
        BUTTONS_BLOCKED.store(blocked, Ordering::Relaxed);
        if blocked {
            log(format_args!("buttons: child lock active"));
        }
    }
}
const MONOTONIC_EVERY: Duration = Duration::from_secs(3600);
const CONGESTION: &str = "/proc/sys/net/ipv4/tcp_congestion_control";
const VOLUME_STEP: i8 = 1;
/// The action button held this long brings up the Wi-Fi setup network,
/// or takes it down, as on the stock speaker.
const SETUP_HOLD: Duration = Duration::from_secs(5);
/// How often the ring is checked to still show the setup network.
const SETUP_SHOW_EVERY: Duration = Duration::from_secs(5);

/// Starts everything. `sounding.playing` says the player plays: the action button
/// stops it, and otherwise asks for a phrase on `listen`, as the stock
/// speaker does. The microphone button shows on `ring`. The clock is
/// [`clock::run`]. Holding the action button asks `wifi` for the setup
/// network, shown on `ring` and told by `announce` once.
#[allow(clippy::too_many_arguments)]
pub fn start(
    volume: Arc<Volume>,
    mute: Arc<MicMute>,
    schedule: Arc<Schedule>,
    sounding: Arc<Sounding>,
    listen: mpsc::UnboundedSender<()>,
    ring: Arc<Ring>,
    wifi: Arc<setup::Wifi>,
    announce: impl Fn() + Send + 'static,
) {
    match volume.restore() {
        Ok((level, muted)) => log(format_args!(
            "volume {level}{}",
            if muted { ", muted" } else { "" }
        )),
        Err(err) => log(format_args!("volume: {err:#}")),
    }
    if let Err(err) = std::fs::write(CONGESTION, "bbr") {
        log(format_args!("{CONGESTION}: {err}"));
    }
    tokio::spawn(wifi::watch(wifi.state.clone()));
    tokio::spawn(show_setup(wifi.state.clone(), ring.clone(), announce));
    tokio::spawn(time_sync::sync_on_boot());
    tokio::spawn(keep_monotonic_time());
    load_buttons_blocked();
    let spec = profile::active();
    let keys_dev = buttons::keys_device(spec.default_keys_dev);
    let mute_dev = buttons::mute_device(spec.default_mute_dev);
    log(format_args!(
        "platform: {} (keys {keys_dev}, mute {mute_dev})",
        spec.device_type
    ));
    let muted = mute.clone();
    let mute_schedule = schedule.clone();
    let is_lite = spec.model == profile::ResolvedModel::YandexMicro;
    let stop_on_mute = is_lite;
    let held = Arc::new(AtomicU64::new(0));
    let action_held = Arc::new(AtomicU64::new(0));
    let mut limiter = buttons::ClickLimiter::default();
    let mut pad = buttons::Pad::default();
    let mut level_before = None;
    buttons::follow(
        keys_dev,
        move |press| {
            let now = std::time::Instant::now();
            if matches!(
                press,
                buttons::Press::VolumeUp | buttons::Press::VolumeDown | buttons::Press::Action
            ) {
                if !limiter.allow_press(now) {
                    log(format_args!("buttons: dropped burst/bounce {press:?}"));
                    return;
                }
                if is_lite && pad.suppressed(now) {
                    return;
                }
                let playing = sounding.playing.load(Ordering::Relaxed);
                if is_lite
                    && playing
                    && let Some(gesture) = pad.observe(press, now)
                {
                    held.fetch_add(1, Ordering::SeqCst);
                    action_held.fetch_add(1, Ordering::SeqCst);
                    if buttons_blocked() {
                        return;
                    }
                    let name = match gesture {
                        buttons::Gesture::SwipeRight | buttons::Gesture::ActionDoubleClick => {
                            "player_next_track"
                        }
                        buttons::Gesture::SwipeLeft => "player_previous_track",
                    };
                    log(format_args!("buttons: gesture {gesture:?} -> {name}"));
                    // A swipe begins on a volume key, which has moved the level.
                    if gesture != buttons::Gesture::ActionDoubleClick
                        && let Some(level) = level_before.take()
                        && let Err(err) = volume.set(level)
                    {
                        log(format_args!("buttons: volume: {err:#}"));
                    }
                    let switch = Directive {
                        name: name.into(),
                        ..Default::default()
                    };
                    if let Err(err) = schedule.send(vec![switch]) {
                        log(format_args!("buttons: {name}: {err:#}"));
                    }
                    return;
                }
            }
            match press {
                buttons::Press::VolumeUp | buttons::Press::VolumeDown => {
                    if buttons_blocked() {
                        log(format_args!("buttons: volume ignored (blocked)"));
                        return;
                    }
                    let delta = if press == buttons::Press::VolumeUp {
                        VOLUME_STEP
                    } else {
                        -VOLUME_STEP
                    };
                    if is_lite {
                        level_before = volume_now(Path::new(QUASAR_DATA)).ok().map(|(l, _)| l);
                    }
                    let volume = volume.clone();
                    let (delay, every) = (buttons::REPEAT_DELAY, buttons::REPEAT_EVERY);
                    buttons::repeat(&held, delay, every, move || step(&volume, delta));
                }
                buttons::Press::VolumeReleased => {
                    held.fetch_add(1, Ordering::SeqCst);
                }
                buttons::Press::ActionReleased => {
                    action_held.fetch_add(1, Ordering::SeqCst);
                }
                buttons::Press::Action => {
                    let wifi = wifi.clone();
                    buttons::after_hold(&action_held, SETUP_HOLD, move || {
                        log(format_args!("buttons: action held"));
                        if let Err(err) = wifi.ask(setup::Ask::Toggle) {
                            log(format_args!("buttons: {err}"));
                        }
                    });
                    if buttons_blocked() {
                        log(format_args!("buttons: action ignored (blocked)"));
                        return;
                    }
                    // Closed only when stationd is going down.
                    if !muted.muted()
                        && !sounding.playing.load(Ordering::Relaxed)
                        && listen.send(()).is_ok()
                    {
                        return;
                    }
                    let playing = sounding.playing.load(Ordering::Relaxed);
                    let mut directives = vec![stop_directive()];
                    if playing {
                        directives.push(audio_stop_directive());
                    }
                    let schedule = schedule.clone();
                    let stop = move || {
                        if let Err(err) = schedule.send(directives) {
                            log(format_args!("buttons: stop: {err:#}"));
                        }
                    };
                    if is_lite && playing {
                        pad.tapped(stop);
                    } else {
                        stop();
                    }
                }
                _ => {}
            }
        },
        None,
    );
    let follower = mute.clone();
    buttons::follow(
        mute_dev,
        move |press| {
            if press == buttons::Press::MuteRead {
                return ring.mute(follower.muted());
            }
            if let Some(muted) = follower.follow(press) {
                log(format_args!(
                    "microphones {}",
                    if muted { "off" } else { "on" }
                ));
                if muted && stop_on_mute {
                    let _ = mute_schedule.send(vec![stop_directive()]);
                }
                ring.flash(if muted { Flash::Mute } else { Flash::Unmute });
                ring.mute(muted);
            }
        },
        Some(mute),
    );
}

/// The setup network and a switch on the ring, taken back whenever
/// something else drew over it and let go; `announce` once each time the
/// setup network comes up from a client.
async fn show_setup(
    mut state: tokio::sync::watch::Receiver<setup::State>,
    ring: Arc<Ring>,
    announce: impl Fn(),
) {
    let shown = ring.shown();
    let mut hold: Option<(Show, crate::ring::Hold)> = None;
    let mut announced = false;
    loop {
        let mode = state.borrow_and_update().mode;
        let want = match mode {
            setup::Mode::Client => None,
            setup::Mode::Trying => Some(Show::Connecting),
            setup::Mode::Setup => Some(Show::Setup),
        };
        if mode == setup::Mode::Client {
            announced = false;
        }
        if mode == setup::Mode::Setup && !std::mem::replace(&mut announced, true) {
            announce();
        }
        match want {
            None => hold = None,
            Some(show) => {
                let stale = hold.as_ref().is_none_or(|(held, _)| *held != show)
                    || shown.borrow().1 == Show::Off;
                if stale {
                    hold = Some((show, ring.show(show)));
                }
            }
        }
        tokio::select! {
            changed = state.changed() => if changed.is_err() { return },
            () = tokio::time::sleep(SETUP_SHOW_EVERY) => {}
        }
    }
}

/// A volume change shown on `ring` and the clock, and heard at the new
/// volume, as maind's.
pub fn volume_cue(ring: Arc<Ring>, clock: mpsc::UnboundedSender<u32>) -> volume::Cue {
    let rt = tokio::runtime::Handle::current();
    // A held button does not pile its sounds up.
    let chiming = Arc::new(AtomicBool::new(false));
    Box::new(move |level| {
        ring.flash(Flash::Volume(level));
        // maind shows level 4 as 40; a clock turned off takes none.
        let _ = clock.send(u32::from(level) * 10);
        if chiming.swap(true, Ordering::SeqCst) {
            return;
        }
        let chiming = chiming.clone();
        rt.spawn(async move {
            playback::play_stock(playback::VOLUME).await;
            chiming.store(false, Ordering::SeqCst);
        });
    })
}

const NO_NEXT_TRACK: &str = "Следующего трека нет";

/// What a command word does.
#[derive(Debug, PartialEq)]
enum Command {
    Send(Vec<Directive>),
    Volume(i8),
}

/// «стоп» ends a ring, as the action button does; over the player it
/// pauses, as «Алиса, стоп» does, so that «продолжи» can resume it.
/// Nothing comes after a station or a track: «дальше» says so rather
/// than leave the word unanswered.
fn command(word: &str, heeding: Heeding) -> Option<Command> {
    Some(match (heeding, word) {
        (Heeding::Ring, "стоп" | "хватит") => Command::Send(vec![stop_directive()]),
        (Heeding::Player, "стоп" | "хватит" | "пауза") => {
            Command::Send(player_pause_directives())
        }
        (Heeding::Player, "тише") => Command::Volume(-VOLUME_STEP),
        (Heeding::Player, "громче") => Command::Volume(VOLUME_STEP),
        (Heeding::Player, "дальше" | "следующий") => {
            Command::Send(vec![say_directive(NO_NEXT_TRACK)])
        }
        _ => return None,
    })
}

/// Carries out the words of `platform.commands`, heard without the wake
/// word over a ring or the player.
pub async fn obey(
    mut words: mpsc::UnboundedReceiver<String>,
    sounding: Arc<Sounding>,
    volume: Arc<Volume>,
    schedule: Arc<Schedule>,
) {
    while let Some(word) = words.recv().await {
        let Some(heeding) = sounding.heeding() else {
            continue;
        };
        match command(&word, heeding) {
            Some(Command::Send(directives)) => {
                log(format_args!("commands: «{word}» over {heeding:?}"));
                if let Err(err) = schedule.send(directives) {
                    log(format_args!("commands: {err:#}"));
                }
            }
            Some(Command::Volume(delta)) => match volume.step(delta) {
                Ok(level) => log(format_args!("commands: «{word}», volume {level}")),
                Err(err) => log(format_args!("commands: volume: {err:#}")),
            },
            None => log(format_args!(
                "commands: «{word}» does nothing over {heeding:?}"
            )),
        }
    }
}

fn step(volume: &Volume, delta: i8) {
    match volume.step(delta) {
        Ok(level) => log(format_args!("buttons: volume {level}")),
        Err(err) => log(format_args!("buttons: volume: {err:#}")),
    }
}

/// `spots` without the ones heard while the microphones are off, nor
/// those whose word `hear` does not find around it: before they are
/// passed on when they must come first, else while the phrase is heard.
/// Each clip is kept in `samples`, if given, to tune the check on.
pub fn gate<F, Fut>(
    mut spots: mpsc::UnboundedReceiver<Spot>,
    mute: Arc<MicMute>,
    hear: F,
    samples: Option<PathBuf>,
) -> mpsc::UnboundedReceiver<Spot>
where
    F: Fn(mpsc::UnboundedReceiver<Arc<[i16]>>) -> Fut + Send + 'static,
    Fut: Future<Output = Result<String, String>> + Send + 'static,
{
    let (tx, rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Some(mut spot) = spots.recv().await {
            if mute.muted() {
                log(format_args!("wake word ignored: microphones off"));
                continue;
            }
            if !spot.button {
                crate::mic::clips::request();
            }
            if let Some(confirm) = spot.confirm.take() {
                let (clip, heard) = mpsc::unbounded_channel();
                let first = confirm.first;
                let verdict = verdict(confirm, clip, hear(heard), samples.clone());
                if first {
                    if verdict.await != Some(true) {
                        continue;
                    }
                } else {
                    // asr-golos failing is no reason to go deaf.
                    spot.verdict = Some(Box::pin(async move { verdict.await != Some(false) }));
                }
            }
            if tx.send(spot).is_err() {
                return;
            }
        }
    });
    rx
}

/// Whether the word is in the clip: the stock verifier says so, or else
/// asr-golos finds it in `text`, heard in the clip passed on to `heard`;
/// `None` when neither could tell.
async fn verdict(
    confirm: Confirm,
    heard: mpsc::UnboundedSender<Arc<[i16]>>,
    text: impl Future<Output = Result<String, String>>,
    samples: Option<PathBuf>,
) -> Option<bool> {
    let Confirm {
        word,
        mut clip,
        verifier,
        ..
    } = confirm;
    let mut pcm = Vec::new();
    // The first block ends at the hit.
    let mut hit = None;
    let mut verifier = verifier;
    let mut heard = Some(heard);
    let mut text = std::pin::pin!(text);
    let text = loop {
        tokio::select! {
            block = clip.recv(), if heard.is_some() => {
                let Some(block) = block else {
                    heard = None;
                    continue;
                };
                let golos = if hit.is_none() {
                    hit = Some(block.len());
                    let skip = block.len().saturating_sub(eou::samples(CONFIRM_BEFORE));
                    Arc::from(&block[skip..])
                } else {
                    block.clone()
                };
                pcm.extend_from_slice(&block);
                // asr-golos may have failed already: the clip is still kept.
                let _ = heard.as_ref().map(|h| h.send(golos));
                let Some(at) = hit else { continue };
                if let Some(v) = verifier.take_if(|v| pcm.len() >= at + v.after())
                    && verified(&word, v, &pcm, at).await
                {
                    keep(samples, pcm, word, Some(true));
                    return Some(true);
                }
            }
            text = &mut text => break text,
        }
    };
    let verdict = match text {
        Ok(text) if crate::wake::confirms(&text, &word) => {
            log(format_args!("wake: «{word}» confirmed: [{text}]"));
            Some(true)
        }
        Ok(text) => {
            log(format_args!("wake: «{word}» not confirmed: [{text}]"));
            Some(false)
        }
        Err(err) => {
            log(format_args!("wake: «{word}» not checked: {err}"));
            None
        }
    };
    keep(samples, pcm, word, verdict);
    verdict
}

/// Whether the stock verifier passes the hit at `at` in `pcm`; when it
/// cannot tell, asr-golos decides alone.
async fn verified(word: &str, v: Arc<crate::wake::Verifier>, pcm: &[i16], at: usize) -> bool {
    let Some(window) = at
        .checked_sub(v.before())
        .and_then(|start| pcm.get(start..at + v.after()))
        .map(<[i16]>::to_vec)
    else {
        log(format_args!("wake: «{word}» too little audio to verify"));
        return false;
    };
    let scored = tokio::task::spawn_blocking(move || {
        let score = v.score(&window)?;
        Ok::<_, anyhow::Error>((score, v.passes(score)))
    })
    .await;
    match scored {
        Ok(Ok((score, true))) => {
            log(format_args!("wake: «{word}» verified, score {score:.2}"));
            true
        }
        Ok(Ok((score, false))) => {
            log(format_args!(
                "wake: «{word}» not verified, score {score:.2}"
            ));
            false
        }
        Ok(Err(err)) => {
            log(format_args!("wake: «{word}» not verified: {err:#}"));
            false
        }
        Err(err) => {
            log(format_args!("wake: «{word}» not verified: {err}"));
            false
        }
    }
}

fn keep(samples: Option<PathBuf>, pcm: Vec<i16>, word: String, verdict: Option<bool>) {
    if let Some(dir) = samples {
        keep_sample(dir, pcm, word, verdict);
    }
}

/// Keeps a wake word's clip, named by the time of its log line and its
/// verdict, until the folder holds [`SAMPLES_MAX`].
fn keep_sample(dir: PathBuf, pcm: Vec<i16>, word: String, verdict: Option<bool>) {
    tokio::task::spawn_blocking(move || {
        if crate::capture::dir_size(&dir).is_ok_and(|n| n >= SAMPLES_MAX) {
            return;
        }
        let what = match verdict {
            Some(true) => "yes",
            Some(false) => "no",
            None => "unchecked",
        };
        let at = jiff::Timestamp::now().strftime("%Y%m%d-%H%M%S%.3f");
        let path = dir.join(format!("{at}-{word}-{what}.wav"));
        let wav = crate::speech::convert::wav(&pcm, crate::maind::mic::SAMPLE_RATE);
        if let Err(err) = std::fs::create_dir_all(&dir).and_then(|()| std::fs::write(&path, wav)) {
            log(format_args!("wake: {}: {err}", path.display()));
        }
    });
}

async fn keep_monotonic_time() {
    loop {
        // On flash: a stalled write must not hold a runtime worker.
        let saved =
            tokio::task::spawn_blocking(|| save_time(Path::new(MONOTONIC_TIME), SystemTime::now()))
                .await;
        if let Ok(Err(err)) = saved {
            log(format_args!("{MONOTONIC_TIME}: {err}"));
        }
        tokio::time::sleep(MONOTONIC_EVERY).await;
    }
}

/// Writes `now` in unix seconds unless the file is already ahead: a clock
/// that lost its time must not pull the floor down.
fn save_time(path: &Path, now: SystemTime) -> std::io::Result<()> {
    let secs = now.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let kept = std::fs::read_to_string(path)
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(0);
    if secs <= kept {
        return Ok(());
    }
    std::fs::write(path, format!("{secs}\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spot(confirm: Option<(&str, bool)>) -> Spot {
        Spot {
            phrase: Box::pin(async { Err("none".to_owned()) }),
            audio: mpsc::unbounded_channel().1,
            confirm: confirm.map(|(word, first)| {
                let (clip, rx) = mpsc::unbounded_channel();
                clip.send(Arc::from(vec![0i16; 4])).unwrap();
                Confirm {
                    word: word.to_owned(),
                    clip: rx,
                    verifier: None,
                    first,
                }
            }),
            verdict: None,
            button: false,
        }
    }

    #[tokio::test]
    async fn the_gate_passes_confirmed_words_and_open_microphones() {
        let mute = Arc::new(MicMute::default());
        let (tx, rx) = mpsc::unbounded_channel();
        let samples = std::env::temp_dir().join(format!("stationd-wake-{}", uuid::Uuid::new_v4()));
        let hear = |mut clip: mpsc::UnboundedReceiver<Arc<[i16]>>| async move {
            assert_eq!(clip.recv().await.unwrap().len(), 4);
            Ok::<_, String>("джарвис".to_owned())
        };
        let mut out = gate(rx, mute.clone(), hear, Some(samples.clone()));
        tx.send(spot(Some(("яндекс", true)))).unwrap();
        tx.send(spot(Some(("джарвис", true)))).unwrap();
        tx.send(spot(None)).unwrap();
        tx.send(spot(Some(("алиса", false)))).unwrap();
        for _ in 0..2 {
            let spot = out.recv().await.unwrap();
            assert!(spot.confirm.is_none() && spot.verdict.is_none());
        }
        let later = out.recv().await.unwrap().verdict.unwrap();
        assert!(!later.await, "«алиса» is not «джарвис»");
        mute.follow(buttons::Press::MuteKey);
        tx.send(spot(None)).unwrap();
        drop(tx);
        assert!(out.recv().await.is_none());
        for _ in 0..100 {
            if std::fs::read_dir(&samples).is_ok_and(|d| d.count() == 3) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let names: Vec<String> = std::fs::read_dir(&samples)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(
            names.iter().any(|n| n.ends_with("-джарвис-yes.wav")),
            "{names:?}"
        );
        assert!(
            names.iter().any(|n| n.ends_with("-яндекс-no.wav")),
            "{names:?}"
        );
        assert!(
            names.iter().any(|n| n.ends_with("-алиса-no.wav")),
            "{names:?}"
        );
        std::fs::remove_dir_all(samples).unwrap();
    }

    #[test]
    fn command_words_stop_the_ring_and_steer_the_player() {
        let stop = Some(Command::Send(vec![stop_directive()]));
        assert_eq!(command("стоп", Heeding::Ring), stop);
        assert_eq!(command("хватит", Heeding::Ring), stop);
        assert_eq!(command("тише", Heeding::Ring), None);
        let pause = Some(Command::Send(player_pause_directives()));
        for word in ["стоп", "хватит", "пауза"] {
            assert_eq!(command(word, Heeding::Player), pause);
        }
        assert_eq!(command("тише", Heeding::Player), Some(Command::Volume(-1)));
        assert_eq!(command("громче", Heeding::Player), Some(Command::Volume(1)));
        let no_next = Some(Command::Send(vec![say_directive(NO_NEXT_TRACK)]));
        assert_eq!(command("дальше", Heeding::Player), no_next);
        assert_eq!(command("следующий", Heeding::Player), no_next);
        assert_eq!(command("дальше", Heeding::Ring), None);
    }

    #[test]
    fn the_time_file_only_moves_forward() {
        let path = std::env::temp_dir().join(format!("stationd-mono-{}", uuid::Uuid::new_v4()));
        let at = |s| UNIX_EPOCH + Duration::from_secs(s);
        save_time(&path, at(1_800_000_000)).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "1800000000\n");
        save_time(&path, at(100)).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "1800000000\n");
        save_time(&path, at(1_800_003_600)).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "1800003600\n");
        let _ = std::fs::remove_file(path);
    }
}
