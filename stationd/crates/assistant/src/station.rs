//! The speaker itself: carries out the commands and tells everyone who follows
//! its state.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use jiff::tz::TimeZone;
use stationd_core::{
    BtMedia, By, Command, Done, Entry, Kind, Now, Phase, PlayerEvent, Profile, Rewind, Schedule,
    Sounding, Speaker, State, What,
};
use stationd_helpers::fs::write_atomic;
use stationd_helpers::gate::Gate;
use stationd_helpers::journal::log;
use stationd_helpers::lock;
use stationd_hw::{Act, Buttons, Clock, Flash, Hold, Leds, Show};
use stationd_player::{Bluetooth, BtStatus, Cue, Level, Output, Player, Volume};
use tokio::runtime::Handle;
use tokio::sync::{Notify, broadcast, mpsc, watch};
use tokio::time::Instant;

use crate::smart_volume;
use crate::speak::Manner;

pub(crate) const NO_NEXT: &str = "Следующего трека нет";
const ALARM_LEVEL: u8 = 7;
/// Read by the cloud's memory, too.
const ALARM_LEVEL_FILE: &str = "alarm-level.json";
/// Past this, «назад» goes to the start of the track first.
const RESTART_AFTER_MS: u64 = 5_000;
/// How long a volume set by hand is left alone.
const BY_HAND: Duration = Duration::from_secs(300);
/// Each look at BlueZ is a program started.
const BT_POLL: Duration = Duration::from_secs(3);

/// What the conductor is asked for.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Order {
    /// The action button.
    Button,
    /// Ends what is rung, said or answered.
    Stop(By),
    Notice(Notice),
}

/// What waits for its turn to sound.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Notice {
    Say(String),
    /// Must not pass unnoticed.
    Remind(String),
    Ring {
        alarm: bool,
    },
    /// How to join the setup network.
    Setup,
}

/// The volume that follows the noise in the room.
#[derive(Default)]
struct Smart {
    on: bool,
    by_hand: Option<Instant>,
}

pub(crate) struct Station {
    dir: PathBuf,
    profile: &'static Profile,
    pub volume: Arc<Volume>,
    pub output: Output,
    pub player: Arc<Player>,
    pub schedule: Arc<Schedule>,
    pub leds: Arc<Leds>,
    clock: Option<Clock>,
    buttons: Buttons,
    bluetooth: Bluetooth,
    bluetooth_asked: mpsc::UnboundedSender<bool>,
    pub manner: Arc<Manner>,
    orders: mpsc::UnboundedSender<Order>,
    sounding: watch::Sender<Sounding>,
    events: broadcast::Sender<PlayerEvent>,
    changed: watch::Sender<u64>,
    /// The cloud told another time zone.
    pub zone_told: Notify,
    /// A ring or a reminder waits for the turn to end.
    pub due: watch::Sender<bool>,
    alarm_level: AtomicU8,
    smart: Mutex<Smart>,
    bluetooth_on: AtomicBool,
    bt_connected: AtomicBool,
    bt_playing: AtomicBool,
    /// As lit: the same light again would begin anew.
    bt_show: Mutex<Option<Show>>,
    /// Lights that stay until they are taken back.
    lit: Mutex<[Option<Hold>; 4]>,
    chiming: Arc<AtomicBool>,
    rt: Handle,
}

/// What [`Station::follow`] listens to.
pub(crate) struct Asked {
    pressed: mpsc::UnboundedReceiver<Act>,
    /// BlueZ may think for seconds: its turn comes there.
    bluetooth: mpsc::UnboundedReceiver<bool>,
}

/// The places of [`Station::lit`].
#[derive(Clone, Copy)]
enum Lit {
    Bluetooth,
    Notified,
    Setup,
    Joining,
}

impl Station {
    /// Must run inside a tokio runtime.
    pub fn new(
        dir: &Path,
        profile: &'static Profile,
        gate: Gate,
        tz: TimeZone,
        color: Option<&str>,
        orders: mpsc::UnboundedSender<Order>,
    ) -> (Self, Asked) {
        let sounding = watch::channel(Sounding::default()).0;
        let volume = Volume::start(profile);
        let leds = Leds::start(profile, color);
        let (buttons, pressed) = Buttons::start(profile, sounding.subscribe());
        let (bluetooth_asked, bluetooth) = mpsc::unbounded_channel();
        let alarm_level = std::fs::read_to_string(dir.join(ALARM_LEVEL_FILE))
            .ok()
            .and_then(|kept| kept.trim().parse().ok())
            .map_or(ALARM_LEVEL, |level: u8| level.clamp(1, 10));
        let station = Self {
            dir: dir.to_owned(),
            profile,
            output: Output::new(profile, volume.clone()),
            volume,
            player: Player::new(profile, gate),
            schedule: Arc::new(Schedule::load(Some(dir.join("schedule.json")), tz.clone())),
            clock: Clock::start(profile, tz, &leds),
            leds,
            buttons,
            bluetooth: Bluetooth::new(&profile.name),
            bluetooth_asked,
            manner: Arc::default(),
            orders,
            sounding,
            events: broadcast::channel(64).0,
            changed: watch::channel(0).0,
            zone_told: Notify::new(),
            due: watch::channel(false).0,
            alarm_level: AtomicU8::new(alarm_level),
            smart: Mutex::default(),
            bluetooth_on: AtomicBool::new(false),
            bt_connected: AtomicBool::new(false),
            bt_playing: AtomicBool::new(false),
            bt_show: Mutex::default(),
            lit: Mutex::default(),
            chiming: Arc::default(),
            rt: Handle::current(),
        };
        (station, Asked { pressed, bluetooth })
    }

    /// Follows the buttons, the player and the schedule, for ever.
    /// `setup` hears of the button held for the setup network.
    pub async fn follow(self: Arc<Self>, mut asked: Asked, setup: mpsc::UnboundedSender<()>) {
        let (due_tx, mut due) = mpsc::unbounded_channel();
        let ticking = self.schedule.clone().run(due_tx);
        let buttons = async {
            let mut before = None;
            while let Some(act) = asked.pressed.recv().await {
                self.press(act, &mut before, &setup);
            }
        };
        let playing = async {
            let mut events = self.player.events();
            loop {
                match events.recv().await {
                    Ok(event) => self.played(event),
                    Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(broadcast::error::RecvError::Closed) => return,
                }
            }
        };
        let schedule = async {
            while let Some(entry) = due.recv().await {
                self.fire(entry);
            }
        };
        let bluetooth = async {
            // At boot `bluetoothd` may come after us.
            let mut known = false;
            let mut poll = tokio::time::interval(BT_POLL);
            poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                let wanted = !known || self.bluetooth_on.load(Ordering::Relaxed);
                tokio::select! {
                    asked = asked.bluetooth.recv() => match asked {
                        Some(on) => self.power_bluetooth(on).await,
                        None => return,
                    },
                    _ = poll.tick(), if wanted => known |= self.sync_bluetooth().await,
                }
            }
        };
        self.leds.mic_off(self.mic_off());
        tokio::join!(ticking, buttons, playing, schedule, bluetooth);
    }

    pub fn sounding(&self) -> watch::Receiver<Sounding> {
        self.sounding.subscribe()
    }

    pub fn mics(&self) -> watch::Receiver<bool> {
        self.buttons.mic_off()
    }

    pub fn mic_off(&self) -> bool {
        *self.buttons.mic_off().borrow()
    }

    pub fn alarm_level(&self) -> u8 {
        self.alarm_level.load(Ordering::Relaxed)
    }

    /// Tells what the conductor is busy with.
    pub fn phase(&self, phase: Phase) {
        // Its melody may play; a timer only ducks what does.
        if phase == (Phase::Ringing { alarm: true }) {
            self.hush_phone();
        }
        let mut told = false;
        self.sounding.send_if_modified(|s| {
            told = std::mem::replace(&mut s.phase, phase) != phase;
            told
        });
        if told {
            self.bump();
        }
    }

    fn update_playing(&self) {
        let playing =
            self.player.now().is_some_and(|n| n.playing) || self.bt_playing.load(Ordering::Relaxed);
        self.sounding
            .send_if_modified(|s| std::mem::replace(&mut s.playing, playing) != playing);
    }

    pub fn set_tz(&self, tz: TimeZone) {
        self.schedule.set_tz(tz.clone());
        if let Some(clock) = &self.clock {
            clock.set_tz(tz);
        }
        self.bump();
    }

    /// True when the setup network has just come up.
    pub fn show_setup(&self, password: Option<String>) -> bool {
        let on = password.is_some();
        if let Some(clock) = &self.clock {
            clock.setup(password);
        }
        let was = lock(&self.lit)[Lit::Setup as usize].is_some();
        if on != was {
            self.light(Lit::Setup, on.then_some(Show::Setup));
        }
        on && !was
    }

    /// Joining a Wi-Fi network.
    pub fn show_joining(&self, on: bool) {
        self.light(Lit::Joining, on.then_some(Show::Connecting));
    }

    /// Sets the volume by the noise in `pcm`, unless a person has just set it.
    pub fn adapt(&self, pcm: &[i16]) {
        let (level, muted) = self.volume.now();
        let Some(spec) = self.profile.smart_volume.as_ref().filter(|_| !muted) else {
            return;
        };
        let free = {
            let smart = lock(&self.smart);
            smart.on && smart.by_hand.is_none_or(|at| at.elapsed() >= BY_HAND)
        };
        if let Some(to) = smart_volume::advise(spec, level, pcm).filter(|_| free) {
            log(format_args!("smart volume: {level} -> {to}"));
            self.volume.adapt(to);
            self.bump();
        }
    }

    fn bump(&self) {
        self.changed.send_modify(|n| *n += 1);
    }

    fn light(&self, place: Lit, show: Option<Show>) {
        let hold = show.map(|s| self.leds.show(s));
        lock(&self.lit)[place as usize] = hold;
    }

    pub fn order(&self, order: Order) {
        let _ = self.orders.send(order);
    }

    fn press(
        &self,
        act: Act,
        before: &mut Option<(u8, bool, Option<Instant>)>,
        setup: &mpsc::UnboundedSender<()>,
    ) {
        match act {
            Act::Volume(by) => {
                let (level, muted) = self.volume.now();
                let by_hand = lock(&self.smart).by_hand;
                *before = Some((level, muted, by_hand));
                let _ = self.run(Command::VolumeStep(by), By::Button);
            }
            Act::VolumeBack => {
                if let Some((level, muted, by_hand)) = before.take() {
                    self.volume.set(level);
                    if muted {
                        self.volume.mute(true);
                    }
                    lock(&self.smart).by_hand = by_hand;
                    self.bump();
                }
            }
            Act::Action => self.order(Order::Button),
            Act::Next => {
                let _ = self.run(Command::Next, By::Button);
            }
            Act::Previous => {
                let _ = self.run(Command::Previous, By::Button);
            }
            Act::SetupHeld => {
                let _ = setup.send(());
            }
            Act::MicOff(off) => {
                self.leds.mic_off(off);
                self.leds
                    .flash(if off { Flash::Mute } else { Flash::Unmute });
                if off && self.profile.buttons.mute_stops_answer {
                    self.order(Order::Stop(By::Button));
                }
                self.bump();
            }
        }
    }

    fn played(&self, event: PlayerEvent) {
        self.update_playing();
        let over = !matches!(event.what, What::Started);
        let sleeps = |e: &Entry| e.kind == Kind::Stop && e.stream == event.id;
        if over && self.schedule.list().iter().any(sleeps) {
            log(format_args!("sleep timer: the stream stopped, dropped"));
            let _ = self.schedule.clear_stop();
        }
        if let What::Failed(why) = &event.what {
            log(format_args!("player: {}: {why}", event.id));
            // An alarm whose melody failed rings instead.
            if !matches!(self.sounding.borrow().phase, Phase::Ringing { .. }) {
                self.cue(&[Cue::PlayFailed]);
            }
        }
        let _ = self.events.send(event);
        self.bump();
    }

    fn fire(&self, entry: Entry) {
        log(format_args!(
            "{:?} {} due: {}",
            entry.kind, entry.id, entry.text
        ));
        match entry.kind {
            Kind::Timer | Kind::Alarm => {
                let alarm = entry.kind == Kind::Alarm;
                self.order(Order::Notice(Notice::Ring { alarm }));
            }
            Kind::Reminder => {
                // A late one says so itself.
                let text = match entry.text.starts_with("Пропущено напоминание")
                {
                    true => entry.text,
                    false => format!("Напоминаю: {}", entry.text),
                };
                self.order(Order::Notice(Notice::Remind(text)));
            }
            Kind::Stop if self.playing_id().as_ref() == Some(&entry.stream) => self.player.stop(),
            Kind::Stop => log(format_args!("sleep timer: something else plays, skipped")),
        }
        self.bump();
    }

    fn playing_id(&self) -> Option<String> {
        let now = self.player.now();
        now.filter(|n| n.playing).map(|n| n.id)
    }

    /// Plays sounds one after another without waiting for them.
    fn cue(&self, cues: &'static [Cue]) {
        let output = self.output.clone();
        self.rt.spawn(async move {
            for cue in cues {
                output.cue(*cue, Level::User { percent: 100 }).wait().await;
            }
        });
    }

    fn told_volume(&self, level: u8) -> Done {
        lock(&self.smart).by_hand = Some(Instant::now());
        self.leds.flash(Flash::Volume(level));
        // A held button does not pile its sounds up.
        if !self.chiming.swap(true, Ordering::Relaxed) {
            let (output, chiming) = (self.output.clone(), self.chiming.clone());
            self.rt.spawn(async move {
                let level = Level::User { percent: 100 };
                output.cue(Cue::Volume, level).wait().await;
                chiming.store(false, Ordering::Relaxed);
            });
        }
        Done::Level(level)
    }

    fn previous(&self) -> Result<(), String> {
        let now = self.player.now().ok_or("Сейчас ничего не играет")?;
        if now.seekable && now.position_ms > RESTART_AFTER_MS {
            return self.player.rewind(Rewind::To(0));
        }
        let none = "Предыдущего трека нет";
        self.ask_cloud(What::PreviousAsked, Flash::PlayerPrev, none)
    }

    /// Only the cloud knows what comes before and after its stream.
    fn ask_cloud(&self, what: What, flash: Flash, none: &str) -> Result<(), String> {
        let Some(Now { id, by, .. }) = self.player.now().filter(|n| n.by == By::Cloud) else {
            return Err(none.into());
        };
        self.leds.flash(flash);
        let _ = self.events.send(PlayerEvent { id, by, what });
        Ok(())
    }

    fn keep_zone(&self, name: &str) -> Result<(), String> {
        TimeZone::get(name).map_err(|e| e.to_string())?;
        let path = self.dir.join("timezone");
        let kept = std::fs::read_to_string(&path).unwrap_or_default();
        if kept.trim() != name {
            write_atomic(&path, name.as_bytes(), false).map_err(|e| e.to_string())?;
            self.zone_told.notify_one();
        }
        Ok(())
    }

    fn set_bt_light(&self, show: Option<Show>) {
        let mut current = lock(&self.bt_show);
        if *current != show {
            *current = show;
            drop(current);
            self.light(Lit::Bluetooth, show);
        }
    }

    /// False when BlueZ does not answer.
    async fn sync_bluetooth(&self) -> bool {
        let bluetooth = self.bluetooth.clone();
        let Ok(Ok(status)) = tokio::task::spawn_blocking(move || bluetooth.status()).await else {
            return false;
        };
        let was_on = self.bluetooth_on.swap(status.powered, Ordering::Relaxed);
        self.bt_connected.store(status.connected, Ordering::Relaxed);
        let was_playing = self.bt_playing.swap(status.playing, Ordering::Relaxed);
        if status.playing && !was_playing {
            self.player.pause();
        }
        self.set_bt_light(match status {
            BtStatus { powered: false, .. } => None,
            BtStatus { playing: true, .. } => Some(Show::BluetoothPlaying),
            BtStatus {
                connected: true, ..
            } => Some(Show::BluetoothConnected),
            _ => status.discoverable.then_some(Show::BluetoothPairing),
        });
        if was_playing != status.playing {
            self.update_playing();
        }
        if was_on != status.powered || was_playing != status.playing {
            self.bump();
        }
        true
    }

    async fn power_bluetooth(&self, on: bool) {
        let bluetooth = self.bluetooth.clone();
        let done = tokio::task::spawn_blocking(move || {
            bluetooth.enable(on)?;
            Ok::<_, anyhow::Error>(on && bluetooth.connected().unwrap_or(false))
        });
        let connected = match done.await {
            Ok(Ok(connected)) => connected,
            Ok(Err(err)) => return log(format_args!("bluetooth: {err:#}")),
            Err(err) => return log(format_args!("bluetooth: {err}")),
        };
        self.bluetooth_on.store(on, Ordering::Relaxed);
        self.bt_connected.store(connected, Ordering::Relaxed);
        if !on {
            self.bt_playing.store(false, Ordering::Relaxed);
            self.update_playing();
        }
        let show = match connected {
            true => Show::BluetoothConnected,
            false => Show::BluetoothPairing,
        };
        self.set_bt_light(on.then_some(show));
        self.cue(match on {
            true => &[Cue::BtOnJingle, Cue::BtOn],
            false => &[Cue::BtOffJingle, Cue::BtOff],
        });
        self.bump();
    }

    fn bluetooth_media(&self, media: BtMedia) -> Result<(), String> {
        if !self.bluetooth_on.load(Ordering::Relaxed) {
            return Err("Блютус выключен".into());
        }
        self.tell_phone(media);
        self.leds.flash(match media {
            BtMedia::Play => Flash::PlayerContinue,
            BtMedia::Pause => Flash::PlayerPause,
            BtMedia::Next => Flash::PlayerNext,
            BtMedia::Previous => Flash::PlayerPrev,
        });
        Ok(())
    }

    fn tell_phone(&self, media: BtMedia) {
        let bluetooth = self.bluetooth.clone();
        self.rt
            .spawn_blocking(move || match bluetooth.media(media) {
                Ok(true) => {}
                Ok(false) => log(format_args!("bluetooth: no phone to tell {media:?}")),
                Err(err) => log(format_args!("bluetooth: {err:#}")),
            });
    }

    /// Makes way for a sound of the speaker's own.
    fn hush_phone(&self) {
        if self.bt_playing.load(Ordering::Relaxed) {
            self.tell_phone(BtMedia::Pause);
        }
    }

    fn notify(&self, count: usize, loud: bool) {
        self.light(
            Lit::Notified,
            match (count, loud) {
                (0, _) => None,
                (_, true) => Some(Show::NotificationAvailable),
                (_, false) => Some(Show::NotificationPassive),
            },
        );
        if count > 0 && loud {
            self.cue(&[Cue::Notification]);
        }
    }

    /// The commands of the player.
    fn play(&self, command: Command, by: By) -> Result<(), String> {
        let now = self.player.now();
        let connected = self.bt_connected.load(Ordering::Relaxed) && now.is_none();
        let phone =
            connected || self.bt_playing.load(Ordering::Relaxed) && !now.is_some_and(|n| n.playing);
        match command {
            Command::Pause if phone => self.bluetooth_media(BtMedia::Pause)?,
            Command::Resume if connected => self.bluetooth_media(BtMedia::Play)?,
            Command::Next if phone => self.bluetooth_media(BtMedia::Next)?,
            Command::Previous if phone => self.bluetooth_media(BtMedia::Previous)?,
            Command::Play(stream) => {
                self.hush_phone();
                self.player.play(stream, by)?;
            }
            Command::Pause => {
                self.player.pause();
                self.leds.flash(Flash::PlayerPause);
            }
            Command::Resume => {
                self.hush_phone();
                self.player.resume()?;
                self.leds.flash(Flash::PlayerContinue);
            }
            Command::StopPlayer => {
                self.player.stop();
                self.hush_phone();
                self.leds.flash(Flash::PlayerPause);
            }
            Command::Next => self.ask_cloud(What::NextAsked, Flash::PlayerNext, NO_NEXT)?,
            Command::Previous => self.previous()?,
            Command::Rewind(to) => self.player.rewind(to)?,
            Command::Speed(speed) => self.player.speed(speed),
            Command::Equalizer(bands) => self.player.equalizer(bands),
            other => return Err(format!("{other:?} is no command of the player")),
        }
        Ok(())
    }

    fn carry_out(&self, command: Command, by: By) -> Result<Done, String> {
        if let Some(done) = self.schedule.act(&command, self.playing_id().as_deref()) {
            return done;
        }
        match command {
            Command::Volume(level) => return Ok(self.told_volume(self.volume.set(level))),
            Command::VolumeStep(step) => return Ok(self.told_volume(self.volume.step(step))),
            Command::Mute(on) => self.volume.mute(on),
            Command::VolumeCap(cap) => self.volume.cap(cap),
            Command::SmartVolume(on) => lock(&self.smart).on = on,
            Command::Say(text) => self.order(Order::Notice(Notice::Say(text))),
            Command::Stop => self.order(Order::Stop(by)),
            Command::AlarmLevel(level) => {
                let level = level.clamp(1, 10);
                self.alarm_level.store(level, Ordering::Relaxed);
                let path = self.dir.join(ALARM_LEVEL_FILE);
                write_atomic(&path, level.to_string().as_bytes(), false)
                    .map_err(|e| e.to_string())?;
            }
            Command::Whisper(on) => self.manner.whisper(on),
            Command::WhisperOnce => self.manner.whisper_once(),
            Command::SpeechMode { percent, whisper } => self.manner.mode(percent, whisper),
            Command::TimeZone(name) => self.keep_zone(&name)?,
            Command::ChildLock(on) => self.buttons.block(on),
            Command::AlicePro(on) => self.leds.pro(on),
            Command::Bluetooth(on) => {
                let _ = self.bluetooth_asked.send(on);
            }
            Command::BluetoothMedia(media) => self.bluetooth_media(media)?,
            Command::Notify { count, loud } => self.notify(count, loud),
            player => self.play(player, by)?,
        }
        Ok(Done::Nothing)
    }
}

impl Speaker for Station {
    fn run(&self, command: Command, by: By) -> Result<Done, String> {
        let what = match &command {
            // Its URL may hold a token.
            Command::Play(stream) => format!("play {}", stream.id),
            command => format!("{command:?}"),
        };
        // The night skill sets these again every minute.
        let routine = matches!(command, Command::VolumeCap(_) | Command::SpeechMode { .. });
        let done = self.carry_out(command, by);
        match &done {
            Ok(_) if routine && by == By::Skill => {}
            Ok(_) => log(format_args!("speaker: {what}, by {by:?}")),
            Err(err) => log(format_args!("speaker: {what}, by {by:?}: {err}")),
        }
        self.bump();
        done
    }

    fn state(&self) -> State {
        let (volume, muted) = self.volume.now();
        State {
            volume,
            muted,
            mic_off: self.mic_off(),
            phase: self.sounding.borrow().phase,
            now: self.player.now(),
            entries: self.schedule.list(),
            bluetooth: self.bluetooth_on.load(Ordering::Relaxed),
            whisper: self.manner.whispering(),
        }
    }

    fn events(&self) -> broadcast::Receiver<PlayerEvent> {
        self.events.subscribe()
    }

    fn changed(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::Timestamp;
    use stationd_core::What;
    use stationd_helpers::testing::temp_dir;
    use stationd_player::Sound;

    fn entry(kind: Kind, text: &str) -> Entry {
        Entry {
            id: 1,
            kind,
            at: Timestamp::now().as_second(),
            text: text.into(),
            days: Vec::new(),
            paused_left: None,
            duration: None,
            started_at: None,
            stream: "gone".into(),
        }
    }

    #[tokio::test]
    async fn what_is_due_rings_or_is_said() {
        let dir = temp_dir("station-due");
        let (station, _, mut orders) = crate::testing::station(&dir);
        let late = "Пропущено напоминание: плита";
        for due in [
            entry(Kind::Alarm, ""),
            entry(Kind::Timer, "чай"),
            entry(Kind::Reminder, "плита"),
            entry(Kind::Reminder, late),
            entry(Kind::Stop, ""),
        ] {
            station.fire(due);
        }
        for notice in [
            Notice::Ring { alarm: true },
            Notice::Ring { alarm: false },
            Notice::Remind("Напоминаю: плита".into()),
            Notice::Remind(late.into()),
        ] {
            assert_eq!(orders.try_recv(), Ok(Order::Notice(notice)));
        }
        assert!(orders.try_recv().is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn a_sleep_timer_ends_with_its_stream_and_clients_hear_of_every_change() {
        let dir = temp_dir("station-sleep");
        let (station, _, _orders) = crate::testing::station(&dir);
        let mut changed = station.changed();
        let schedule = &station.schedule;
        schedule
            .add_stop(Timestamp::now(), 60, "", "radio")
            .unwrap();
        let event = |id: &str, what| PlayerEvent {
            id: id.into(),
            by: By::Skill,
            what,
        };
        station.played(event("song", What::Ended));
        station.played(event("radio", What::Started));
        assert_eq!(station.state().entries.len(), 1);
        assert!(changed.has_changed().unwrap());
        changed.mark_unchanged();
        station.played(event("radio", What::Stopped));
        assert!(station.state().entries.is_empty());
        station.phase(Phase::Thinking);
        assert_eq!(station.state().phase, Phase::Thinking);
        assert!(changed.has_changed().unwrap());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn commands_reach_what_they_are_for() {
        let dir = temp_dir("station-run");
        let (station, played, mut orders) = crate::testing::station(&dir);
        let run = |command| station.run(command, By::Skill);
        assert_eq!(run(Command::Volume(4)), Ok(Done::Level(4)));
        assert_eq!(run(Command::VolumeStep(-1)), Ok(Done::Level(3)));
        tokio::task::yield_now().await;
        let chimes = lock(&played)
            .iter()
            .filter(|p| p.sound == Sound::Cue(Cue::Volume))
            .count();
        assert_eq!(chimes, 1, "a held button does not pile its sounds up");

        run(Command::Say("да".into())).unwrap();
        assert_eq!(
            orders.try_recv(),
            Ok(Order::Notice(Notice::Say("да".into())))
        );
        run(Command::Stop).unwrap();
        assert_eq!(orders.try_recv(), Ok(Order::Stop(By::Skill)));
        run(Command::Whisper(true)).unwrap();
        assert!(station.state().whisper);
        run(Command::AlarmLevel(0)).unwrap();
        assert_eq!(station.alarm_level(), 1);
        run(Command::AlarmLevel(9)).unwrap();
        assert_eq!(crate::testing::station(&dir).0.alarm_level(), 9);
        assert_eq!(run(Command::Next), Err(NO_NEXT.into()));
        station.bluetooth_on.store(true, Ordering::Relaxed);
        station.bt_playing.store(true, Ordering::Relaxed);
        assert_eq!(run(Command::Next), Ok(Done::Nothing), "the phone's");

        let tea = Command::AddTimer {
            seconds: 60,
            title: "чай".into(),
        };
        assert!(matches!(run(tea), Ok(Done::Entry(e)) if e.text == "чай"));
        let sleep = Command::AddStop {
            seconds: 60,
            title: String::new(),
        };
        assert!(run(sleep).is_err(), "nothing plays");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn the_zone_of_the_cloud_is_kept_once() {
        let dir = temp_dir("station-zone");
        let (station, ..) = crate::testing::station(&dir);
        let tell = |name: &str| station.run(Command::TimeZone(name.into()), By::Cloud);
        assert!(tell("Mars/Olympus").is_err());
        tell("Asia/Omsk").unwrap();
        station.zone_told.notified().await;
        tell("Asia/Omsk").unwrap();
        let again = station.zone_told.notified();
        assert!(
            tokio::time::timeout(Duration::from_millis(20), again)
                .await
                .is_err()
        );
        let kept = std::fs::read_to_string(dir.join("timezone")).unwrap();
        assert_eq!(kept, "Asia/Omsk");
        let _ = std::fs::remove_dir_all(dir);
    }
}
