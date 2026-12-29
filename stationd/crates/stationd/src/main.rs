//! `stationd DIR`: the speaker, with its config, keys, skills and log in DIR.
//! `stationd --version`
//! `stationd --probe [DIR]`: tells the profile and whether Alice can be
//! reached; changes nothing.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, bail};
use stationd_assistant::{Assistant, Parts};
use stationd_cloud::Cloud;
use stationd_core::Profile;
use stationd_helpers::gate::Gate;
use stationd_helpers::journal::{self, log};
use stationd_helpers::sysload;
use stationd_wifi::{Ask, Mode, State, Wifi};
use tokio::runtime::Runtime;
use tokio::sync::watch;

const DIR: &str = "/data/opt/stationd";
/// The service restarts a stationd that stops touching it.
const PULSE: &str = "/tmp/stationd/alive";
/// For what still runs when the daemon ends, as a slow request.
const LAST_WAIT: Duration = Duration::from_secs(1);

/// musl's own allocator grows without end, the live heap constant, as
/// Home Assistant's megabyte of services is parsed every minute.
#[cfg(target_env = "musl")]
#[global_allocator]
static ALLOCATOR: dlmalloc::GlobalDlmalloc = dlmalloc::GlobalDlmalloc;

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args.as_slice() {
        ["--version"] => println!("stationd {}", env!("CARGO_PKG_VERSION")),
        ["--probe"] => runtime()?.block_on(probe(Path::new(DIR))),
        ["--probe", dir] => runtime()?.block_on(probe(Path::new(dir))),
        [dir] if !dir.starts_with('-') => {
            let runtime = runtime()?;
            runtime.block_on(run(Path::new(dir)));
            runtime.shutdown_timeout(LAST_WAIT);
            journal::flush();
        }
        _ => bail!("usage: stationd DIR | --version | --probe [DIR]"),
    }
    Ok(())
}

/// The firewall lets only this group through to Yandex. The runtime's threads
/// must start with it.
fn runtime() -> anyhow::Result<Runtime> {
    #[cfg(target_os = "linux")]
    // SAFETY: setegid only changes an id of this process.
    if unsafe { libc::setegid(stationd_helpers::gate::GID) } != 0 {
        let err = std::io::Error::last_os_error();
        log(format_args!("setegid: {err}"));
    }
    Runtime::new().context("tokio runtime")
}

async fn run(dir: &Path) {
    let end = asked_to_end();
    if let Err(err) = std::fs::create_dir_all(dir) {
        log(format_args!("{}: {err}", dir.display()));
    }
    journal::init(&dir.join("log"));
    let profile = Profile::load(dir);
    log(format_args!(
        "stationd {} on {} ({})",
        env!("CARGO_PKG_VERSION"),
        profile.title,
        profile.id
    ));
    let mic = stationd_mic::start(profile);
    tokio::spawn(mic.clone().pulse(PULSE.into()));
    tokio::spawn(sysload::watch());
    let assistant = stationd_assistant::start(Parts {
        dir: dir.to_owned(),
        profile,
        mic,
        gate: Gate::new(),
    });
    let wifi = Wifi::start(dir, &assistant.config().speaker.wifi_country);
    tokio::spawn(switch_setup(assistant.clone(), wifi.clone()));
    let shown = assistant.clone();
    tokio::spawn(show_wifi(wifi.state(), move |seen| match seen {
        Shown::Joining(on) => shown.show_joining(on),
        Shown::Setup(password) => shown.show_setup(password),
    }));
    tokio::spawn(follow_country(assistant.clone(), wifi.clone()));
    if let Err(err) = stationd_panel::start(dir, assistant, wifi.clone()).await {
        log(format_args!("panel off: {err:#}"));
    }
    end.await;
    log(format_args!("stopping"));
    wifi.shutdown().await;
}

/// Counts from the call on, so that a signal during the start is not lost.
#[cfg(unix)]
fn asked_to_end() -> impl Future<Output = ()> {
    use tokio::signal::unix::{SignalKind, signal};
    let term = signal(SignalKind::terminate());
    async {
        match term {
            Ok(mut term) => drop(term.recv().await),
            Err(err) => {
                log(format_args!("SIGTERM: {err}"));
                std::future::pending().await
            }
        }
    }
}

#[cfg(not(unix))]
async fn asked_to_end() {
    let _ = tokio::signal::ctrl_c().await;
}

/// The action button held raises the setup network, or takes it down.
async fn switch_setup(assistant: Arc<Assistant>, wifi: Arc<Wifi>) {
    let mut held = assistant.setup_held();
    while held.recv().await.is_some() {
        if let Err(err) = wifi.ask(Ask::Toggle) {
            log(format_args!("setup network: {err}"));
        }
    }
}

#[derive(Debug, PartialEq)]
enum Shown {
    Joining(bool),
    /// With the password of the setup network while it is up.
    Setup(Option<String>),
}

/// The setup network goes down for a minute now and then to try the known ones.
/// That is only lit: it would be announced aloud again each time, all night.
async fn show_wifi(mut state: watch::Receiver<State>, show: impl Fn(Shown)) {
    while state.changed().await.is_ok() {
        let now = state.borrow_and_update().clone();
        let joining = now.mode == Mode::Trying;
        show(Shown::Joining(joining));
        if !joining {
            show(Shown::Setup(now.password));
        }
    }
}

async fn follow_country(assistant: Arc<Assistant>, wifi: Arc<Wifi>) {
    let mut changed = assistant.changed();
    while changed.changed().await.is_ok() {
        wifi.set_country(&assistant.config().speaker.wifi_country);
    }
}

async fn probe(dir: &Path) {
    let profile = Profile::load(dir);
    let known = match profile.verified {
        true => "",
        false => ", not tested on this model",
    };
    println!("profile: {} ({}){known}", profile.title, profile.id);
    for (what, result) in Cloud::check(profile, &Gate::new()).await.checks {
        match result {
            Ok(found) => println!("{what}: {found}"),
            Err(err) => println!("{what}: WARNING: {err}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_setup_network_that_comes_back_is_the_same_one() {
        let (tx, state) = watch::channel(State::default());
        let (shown, mut heard) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(show_wifi(state, move |seen| drop(shown.send(seen))));
        let up = Some("12345678".to_owned());
        for (mode, password) in [
            (Mode::Trying, None),
            (Mode::Setup, up.clone()),
            (Mode::Trying, None),
            (Mode::Setup, up.clone()),
            (Mode::Client, None),
        ] {
            tx.send_modify(|s| (s.mode, s.password) = (mode, password));
            tokio::task::yield_now().await;
        }
        drop(tx);
        let mut told = Vec::new();
        let mut joining = Vec::new();
        while let Some(seen) = heard.recv().await {
            match seen {
                Shown::Joining(on) => joining.push(on),
                Shown::Setup(password) => told.push(password),
            }
        }
        assert_eq!(told, [up.clone(), up, None]);
        assert_eq!(joining, [true, false, true, false, false]);
    }
}
