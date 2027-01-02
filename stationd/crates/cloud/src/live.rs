//! Alice's session, and the speaker as she drives it.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use jiff::tz::TimeZone;
use stationd_core::{
    By, Command, Done, Kind, Phase, PlayerEvent, ProviderError, Rewind, Speaker, State, Stream,
    What,
};
use stationd_helpers::http::plain;
use stationd_helpers::journal::log;
use stationd_helpers::lock;
use tokio::runtime::Handle;
use tokio::sync::{broadcast, watch};
use tokio::task::JoinSet;
use tokio::time::Instant;

use crate::Status;
use crate::actions::{Act, Callback, Callbacks, Change, Melody};
use crate::auth::{Auth, Refused};
use crate::backend::Backend;
use crate::identity::{Identity, Net};
use crate::memory::{Current, Memory};
use crate::request::{self, Query};
use crate::session::{Request, Session};

const RECONNECT: Duration = Duration::from_secs(2);
const RECONNECT_MAX: Duration = Duration::from_secs(30);
/// A session that lived this long was a good one.
const SETTLED: Duration = Duration::from_secs(60);
/// Further in than this, «previous» starts the track over.
const RESTART_AFTER_MS: u64 = 5_000;
/// One dead track is skipped; so many in a row are a dead network.
const MAX_FAILURES: u32 = 3;

/// What the cloud is asked beside the phrases.
pub enum Asked {
    Text(String),
    Action(Callback),
}

/// What [`Live::start`] works with.
pub struct Parts {
    pub dir: PathBuf,
    pub identity: Identity,
    /// Why there can be no session at all.
    pub broken: Option<String>,
    pub net: Net,
    /// The account's file.
    pub account: PathBuf,
    pub speaker: Arc<dyn Speaker>,
    pub tz: String,
}

pub struct Live {
    pub dir: PathBuf,
    pub identity: Arc<Identity>,
    broken: Option<String>,
    net: Net,
    pub auth: Arc<Auth>,
    pub backend: Backend,
    pub speaker: Arc<dyn Speaker>,
    memory: Mutex<Memory>,
    tz: Mutex<String>,
    session: Mutex<Option<Session>>,
    pub status: watch::Sender<Status>,
    pub runtime: Handle,
    /// Empty while Alice is off.
    tasks: Mutex<JoinSet<()>>,
    asking: Mutex<JoinSet<()>>,
    /// They are asked one at a time.
    pub turn: tokio::sync::Mutex<()>,
}

impl Live {
    /// Must run inside a tokio runtime.
    pub fn start(parts: Parts) -> Arc<Self> {
        let identity = Arc::new(parts.identity);
        Arc::new(Self {
            dir: parts.dir.clone(),
            broken: parts.broken,
            auth: Arc::new(Auth::new(
                parts.net.clone(),
                identity.clone(),
                parts.account,
            )),
            backend: Backend::new(parts.net.clone(), identity.clone()),
            identity,
            net: parts.net,
            speaker: parts.speaker,
            memory: Mutex::new(Memory::load(&parts.dir)),
            tz: Mutex::new(parts.tz),
            session: Mutex::default(),
            status: watch::channel(Status::Off).0,
            runtime: Handle::current(),
            tasks: Mutex::default(),
            asking: Mutex::default(),
            turn: tokio::sync::Mutex::default(),
        })
    }

    pub fn enable(self: &Arc<Self>, on: bool) {
        let mut tasks = lock(&self.tasks);
        if !on {
            tasks.abort_all();
            *tasks = JoinSet::new();
            self.stop_asking();
            *lock(&self.session) = None;
            self.status.send_replace(Status::Off);
            return;
        }
        if let Some(why) = &self.broken {
            self.status.send_replace(Status::Offline(why.clone()));
            return;
        }
        if tasks.is_empty() {
            self.status.send_replace(Status::Connecting);
            tasks.spawn_on(self.clone().keep_linked(), &self.runtime);
            tasks.spawn_on(self.clone().follow(), &self.runtime);
            tasks.spawn_on(crate::sync::keep(self.clone()), &self.runtime);
        }
    }

    pub fn set_tz(&self, tz: &str) {
        tz.clone_into(&mut lock(&self.tz));
    }

    pub fn memory(&self) -> MutexGuard<'_, Memory> {
        lock(&self.memory)
    }

    fn tz(&self) -> String {
        lock(&self.tz).clone()
    }

    fn quiet(&self) -> bool {
        self.memory().quiet.active(&zone(&self.tz()))
    }

    async fn keep_linked(self: Arc<Self>) {
        let mut pause = None;
        loop {
            let since = Instant::now();
            let status = self.link().await;
            self.report(status, None);
            let next = next_pause(pause, since.elapsed());
            tokio::time::sleep(next).await;
            pause = Some(next);
        }
    }

    /// Not after Alice was switched off, which stops the tasks a little later.
    fn report(&self, status: Status, session: Option<Session>) {
        let tasks = lock(&self.tasks);
        if !tasks.is_empty() {
            *lock(&self.session) = session;
            self.status.send_replace(status);
        }
    }

    /// Keeps a session until it ends or cannot be had.
    async fn link(self: &Arc<Self>) -> Status {
        let credentials = match self.auth.fresh().await {
            Ok(credentials) => credentials,
            Err(status) => return status,
        };
        let connected = Session::connect(&self.net, &self.identity, &credentials, &self.tz()).await;
        let (session, mut pushes) = match connected {
            Ok(connected) => connected,
            Err(err) => {
                log(format_args!("alice: no session: {err:#}"));
                if err.is::<Refused>() {
                    self.auth.refused(credentials.token).await;
                    return Status::Refused;
                }
                let why = plain(err.as_ref()).map_or_else(|| format!("{err:#}"), str::to_owned);
                return Status::Offline(format!("Нет связи с Яндексом: {why}"));
            }
        };
        log(format_args!("alice: connected"));
        self.report(Status::Online, Some(session));
        while let Some(directives) = pushes.recv().await {
            for d in &directives {
                self.obey(&d.name, crate::actions::parse(d));
            }
        }
        Status::Connecting
    }

    pub fn session(&self) -> Result<Session, ProviderError> {
        let session = lock(&self.session).clone();
        session.ok_or_else(|| ProviderError::Transport("alice: no session with the cloud".into()))
    }

    /// Asks Alice, who is told how the speaker is now.
    pub fn open(&self, query: &Query<'_>) -> Result<Request, ProviderError> {
        let session = self.session()?;
        let credentials = self.auth.credentials();
        let token = credentials.map(|c| c.token).unwrap_or_default();
        let (tz, state) = (self.tz(), self.speaker.state());
        let device = self
            .memory()
            .device_state(&self.identity.device_id, &tz, &state);
        let sounds = matches!(query, Query::Voice { .. });
        let request = session.request(sounds, |request_id| {
            request::alice(&self.identity, token, &tz, device, query, request_id)
        });
        if matches!(query, Query::Text(_)) {
            request.go_on();
        }
        Ok(request)
    }

    /// Tells the cloud what became of its stream; no answer is waited for.
    fn tell(&self, callback: Option<Callback>) {
        let Some(callback) = callback else { return };
        match self.open(&Query::Action(&callback)) {
            Ok(mut request) => request.settle(),
            Err(err) => log(format_args!("alice: callback {}: {err}", callback.name)),
        }
    }

    /// Asks once what was asked before is answered.
    pub fn ask_later(self: &Arc<Self>, asked: Asked) {
        let live = self.clone();
        let mut asking = lock(&self.asking);
        while asking.try_join_next().is_some() {}
        asking.spawn_on(async move { live.settle(asked).await }, &self.runtime);
    }

    pub fn stop_asking(&self) {
        lock(&self.asking).abort_all();
    }

    pub fn run(&self, command: Command) -> Result<Done, String> {
        self.speaker.run(command, By::Cloud)
    }

    /// Carries a directive out. That it could not be is only logged.
    pub fn obey(self: &Arc<Self>, name: &str, act: Option<Act>) {
        match act.map(|act| self.carry_out(act)) {
            Some(Ok(())) => {}
            Some(Err(why)) => log(format_args!("alice: {name}: {why}")),
            None => log(format_args!("alice: {name}: not known here")),
        }
    }

    /// Whether [`Self::carry_out`] would do it, as things are now.
    pub fn can(&self, act: &Act, state: &State) -> bool {
        let memory = self.memory();
        let now = state.now.as_ref();
        match act {
            Act::Play(stream, _) => matches!(
                &stream.source,
                stationd_core::Source::Url { url, .. } if url.starts_with("http")
            ),
            Act::All(acts) => acts.iter().all(|act| self.can(act, state)),
            Act::Do(Command::Resume | Command::Speed(_)) => now.is_some(),
            Act::Do(Command::Rewind(_)) => now.is_some_and(|n| n.seekable),
            Act::Do(Command::BluetoothMedia(_)) => state.bluetooth,
            Act::Previous => now.is_some_and(|n| n.seekable && n.position_ms >= RESTART_AFTER_MS),
            Act::Next => memory.has_next(),
            Act::Repeat(_) => memory.current.is_some(),
            Act::Entry(kind, id, change) => {
                memory.entry(&state.entries, *kind, id).is_some()
                    || *change == Change::Cancel && rings(state, *kind)
            }
            _ => true,
        }
    }

    /// The error may be told to the user.
    pub fn carry_out(self: &Arc<Self>, act: Act) -> Result<(), String> {
        match act {
            Act::Speech { .. } | Act::Nothing => {}
            Act::Do(command) => {
                self.run(command)?;
            }
            Act::Play(stream, on) => return self.play(*stream, *on),
            Act::Next => {
                let next = self.memory().take_next();
                let next = next.ok_or("Следующего трека нет")?;
                self.ask_later(Asked::Action(next));
            }
            Act::Previous => {
                if !self.can(&Act::Previous, &self.speaker.state()) {
                    return Err("Предыдущего трека нет".into());
                }
                self.run(Command::Rewind(Rewind::To(0)))?;
            }
            Act::Repeat(on) => match &mut self.memory().current {
                Some(current) => current.repeat = on,
                None => return Err("Сейчас ничего не играет".into()),
            },
            Act::Queue(next) => self.memory().next = next,
            Act::Ask(callback) => self.ask_later(Asked::Action(callback)),
            Act::All(acts) => {
                let done = acts.into_iter().map(|act| self.carry_out(act));
                // One that failed does not keep the others from being done.
                return done.fold(Ok(()), Result::and);
            }
            Act::Add(id, command) => self.add(id, command)?,
            Act::AddReminder { id, at, text } => {
                let at = self.minute(at)?.strftime("%Y-%m-%dT%H:%M").to_string();
                self.add(id, Command::AddReminder { at, text })?;
            }
            Act::Entry(kind, id, change) => return self.change_entry(kind, &id, change),
            Act::Snooze(seconds) => {
                self.run(Command::Stop)?;
                let now = jiff::Timestamp::now().as_second();
                let at = self.minute(now.saturating_add(seconds))?;
                self.run(Command::AddAlarm {
                    time: at.strftime("%H:%M").to_string(),
                    date: Some(at.strftime("%Y-%m-%d").to_string()),
                    days: Vec::new(),
                    title: "Будильник".into(),
                })?;
            }
            Act::AlarmSound { level, melody } => return self.set_alarm_sound(level, melody),
            Act::Quiet(on) => {
                let zone = zone(&self.tz());
                self.memory().quiet.force(on, &zone);
            }
            Act::Notify { count, loud } => {
                let loud = loud && !self.quiet();
                self.run(Command::Notify { count, loud })?;
            }
            Act::Block(on) => self.memory().blocked = on,
            Act::NoFollowUp => self.memory().no_follow_up = true,
        }
        Ok(())
    }

    fn add(&self, id: String, command: Command) -> Result<(), String> {
        let before = self.speaker.state().entries;
        let Done::Entry(new) = self.run(command)? else {
            return Ok(());
        };
        let old = match id.is_empty() {
            true => None,
            false => self.memory().entry(&before, new.kind, &id),
        };
        self.memory().name_entry(id, new.id);
        match old {
            Some(old) => self.run(Command::Cancel(old)).map(drop),
            None => Ok(()),
        }
    }

    /// The local time of `at`, rounded up to the minutes alarms and reminders
    /// are kept in: rounded down it could be over.
    fn minute(&self, at: i64) -> Result<jiff::ZonedDateTime, String> {
        let at = jiff::Timestamp::from_second(at.saturating_add(59) / 60 * 60);
        let at = at.map_err(|err| err.to_string())?;
        Ok(at.to_zoned_datetime(zone(&self.tz())))
    }

    fn set_alarm_sound(&self, level: Option<u8>, melody: Melody) -> Result<(), String> {
        match melody {
            Melody::Same => {}
            Melody::Stock => self.memory().set_melody(None),
            Melody::Chosen(callback) => self.memory().set_melody(Some(callback)),
        }
        let Some(level) = level else { return Ok(()) };
        self.memory().alarm_level = Some(level);
        self.run(Command::AlarmLevel(level)).map(drop)
    }

    fn play(&self, stream: Stream, on: Callbacks) -> Result<(), String> {
        let failed = on.failed.clone();
        // The player tells of its end too late: it is not the current one then.
        let replaced = self.memory().current.take_if(|c| c.stream.id != stream.id);
        self.tell(replaced.and_then(|c| c.on.stopped));
        // First: the player's events come at once.
        self.expect(stream.clone(), on);
        self.run(Command::Play(stream)).map(drop).inspect_err(|_| {
            self.memory().current = None;
            self.tell(failed);
        })
    }

    /// Takes note of a stream that is going to play.
    pub fn expect(&self, stream: Stream, on: Callbacks) {
        let mut memory = self.memory();
        memory.next = None;
        memory.current = Some(Current {
            stream,
            on,
            repeat: false,
        });
    }

    /// The entry that rings now may be the one meant, and be gone already.
    fn change_entry(&self, kind: Kind, id: &str, change: Change) -> Result<(), String> {
        let state = self.speaker.state();
        let entry = self.memory().entry(&state.entries, kind, id);
        let rang = change == Change::Cancel && rings(&state, kind);
        if rang {
            self.run(Command::Stop)?;
        }
        match (entry, change) {
            (Some(entry), Change::Cancel) => self.run(Command::Cancel(entry)),
            (Some(entry), Change::Pause(pause)) => self.run(Command::PauseEntry(entry, pause)),
            (None, _) if rang => Ok(Done::Nothing),
            (None, _) if kind == Kind::Alarm => Err("Такого будильника нет".into()),
            (None, _) if kind == Kind::Reminder => Err("Такого напоминания нет".into()),
            (None, _) => Err("Такого таймера нет".into()),
        }
        .map(drop)
    }

    /// Tells the cloud of its streams, and forgets the entries that are gone.
    async fn follow(self: Arc<Self>) {
        let mut events = self.speaker.events();
        let mut changed = self.speaker.changed();
        self.forget_gone();
        loop {
            tokio::select! {
                event = events.recv() => match event {
                    Ok(event) if event.by == By::Cloud => self.heed(event),
                    Ok(_) => {}
                    Err(broadcast::error::RecvError::Lagged(n)) => {
                        log(format_args!("alice: {n} events of the player missed"));
                    }
                    Err(broadcast::error::RecvError::Closed) => return,
                },
                Ok(()) = changed.changed() => self.forget_gone(),
            }
        }
    }

    /// The memory is locked first: an entry named after the look at them would
    /// be taken for a gone one.
    fn forget_gone(&self) {
        let mut memory = self.memory();
        let entries = self.speaker.state().entries;
        memory.forget_gone(&entries);
    }

    fn heed(self: &Arc<Self>, event: PlayerEvent) {
        match event.what {
            What::NextAsked => {
                let next = self.memory().take_next();
                // Without a queue the cloud is asked in words.
                let in_words = || Asked::Text("следующий трек".into());
                self.ask_later(next.map_or_else(in_words, Asked::Action));
            }
            What::PreviousAsked => self.ask_later(Asked::Text("предыдущий трек".into())),
            _ => self.stream_changed(event),
        }
    }

    fn stream_changed(self: &Arc<Self>, event: PlayerEvent) {
        let mut memory = self.memory();
        let Some(current) = memory.current.take_if(|c| c.stream.id == event.id) else {
            return;
        };
        let on = current.on.clone();
        match event.what {
            What::Started | What::Paused => {
                memory.current = Some(current);
                let started = event.what == What::Started;
                if started {
                    memory.failures = 0;
                }
                drop(memory);
                self.tell(if started { on.started } else { on.stopped });
            }
            What::Stopped => {
                memory.next = None;
                drop(memory);
                self.tell(on.stopped);
            }
            What::Ended if current.repeat => {
                let again = Stream {
                    offset_ms: 0,
                    ..current.stream.clone()
                };
                memory.current = Some(current);
                drop(memory);
                if let Err(why) = self.run(Command::Play(again)) {
                    log(format_args!("alice: repeat: {why}"));
                }
            }
            What::Ended => {
                let next = memory.next.take();
                drop(memory);
                match (next, on.finished) {
                    (Some(next), finished) => {
                        self.tell(finished);
                        self.ask_later(Asked::Action(next));
                    }
                    (None, Some(finished)) => self.ask_later(Asked::Action(finished)),
                    (None, None) => {}
                }
            }
            What::Failed(why) => {
                memory.failures = (memory.failures + 1) % MAX_FAILURES;
                let next = memory
                    .next
                    .take()
                    .or(on.finished)
                    .filter(|_| memory.failures != 0);
                drop(memory);
                log(format_args!("alice: the stream failed: {why}"));
                self.tell(on.failed);
                if let Some(next) = next {
                    self.ask_later(Asked::Action(next));
                }
            }
            What::NextAsked | What::PreviousAsked => {}
        }
    }

    /// Carries out what changed in the app's settings since the last time.
    pub fn apply(&self, config: &serde_json::Value) {
        if let Some(hours) = crate::quiet::Hours::parse(config) {
            self.memory().quiet.set_hours(hours);
        }
        let settings = crate::actions::settings(config);
        let old = std::mem::replace(&mut self.memory().settings, settings.clone());
        for command in settings.into_iter().filter(|c| !old.contains(c)) {
            log(format_args!("alice: from the app: {command:?}"));
            if let Err(why) = self.run(command) {
                log(format_args!("alice: from the app: {why}"));
            }
        }
    }
}

/// It grows also while the server accepts and drops at once.
fn next_pause(last: Option<Duration>, lived: Duration) -> Duration {
    match last {
        Some(last) if lived <= SETTLED => (last * 2).min(RECONNECT_MAX),
        _ => RECONNECT,
    }
}

fn rings(state: &State, kind: Kind) -> bool {
    let alarm = kind == Kind::Alarm;
    state.phase == Phase::Ringing { alarm }
}

fn zone(name: &str) -> TimeZone {
    TimeZone::get(name).unwrap_or(TimeZone::UTC)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_server_that_drops_at_once_is_called_ever_less() {
        let at_once = Duration::from_secs(1);
        let mut pause = next_pause(None, at_once);
        assert_eq!(pause, RECONNECT);
        for _ in 0..10 {
            pause = next_pause(Some(pause), at_once);
        }
        assert_eq!(pause, RECONNECT_MAX);
        assert_eq!(next_pause(Some(pause), SETTLED * 2), RECONNECT);
    }
}
