//! Carries out the commands for the speaker and tells everyone who follows
//! them.

use std::sync::Arc;

use jiff::Timestamp;
use tokio::sync::broadcast;

use stationd_core::legacy::schedule::{Entry, Kind, Schedule};
use stationd_core::legacy::{By, Command, Event, Speaker};
use stationd_helpers::journal::log;
use stationd_player::legacy::player::Player;
use stationd_player::legacy::volume::Volume;

const EVENTS_KEPT: usize = 64;

pub struct Station {
    pub volume: Arc<Volume>,
    pub player: Arc<Player>,
    pub schedule: Arc<Schedule>,
    events: broadcast::Sender<Event>,
}

impl Station {
    pub fn new(volume: Arc<Volume>, schedule: Arc<Schedule>) -> anyhow::Result<Self> {
        let events = broadcast::channel(EVENTS_KEPT).0;
        let (followed, told) = (schedule.clone(), events.clone());
        let player = Player::new(move |id| {
            followed.ended(id);
            let _ = told.send(Event::Ended(id.to_owned()));
        })?;
        Ok(Self {
            volume,
            player: Arc::new(player),
            schedule,
            events,
        })
    }

    pub fn events(&self) -> broadcast::Receiver<Event> {
        self.events.subscribe()
    }

    /// Rings, says or stops what is due at `now`, and returns it.
    pub fn fire_due(&self, now: Timestamp) -> Vec<Entry> {
        let due = self.schedule.fire_due(now);
        for e in &due {
            match e.kind {
                Kind::Timer | Kind::Alarm => {
                    let alarm = e.kind == Kind::Alarm;
                    let _ = self.events.send(Event::Ring { alarm });
                }
                Kind::Reminder => {
                    let _ = self.run(Command::Say(format!("Напоминаю: {}", e.text)), By::Skill);
                }
                Kind::Stop if self.schedule.playing().as_deref() == Some(&e.stream) => {
                    let _ = self.run(Command::StopPlayer, By::Skill);
                }
                Kind::Stop => log(format_args!("sleep timer: stream changed, skipped")),
            }
        }
        due
    }
}

impl Speaker for Station {
    fn run(&self, command: Command, by: By) -> Result<(), String> {
        let done = match &command {
            Command::Volume(level) => self.volume.set(*level),
            Command::VolumeStep(delta) => self.volume.step(*delta).map(drop),
            Command::Mute(muted) => self.volume.mute(*muted),
            Command::Play(stream) => self.player.play(stream),
            Command::Pause => {
                self.player.pause();
                Ok(())
            }
            Command::Resume => self.player.resume().map(drop),
            Command::StopPlayer => {
                self.player.stop();
                Ok(())
            }
            // Whoever answers or owns the stream hears of these as events.
            Command::Next | Command::Previous | Command::Say(_) | Command::Stop => Ok(()),
        };
        let what = match &command {
            // Its URL may hold a token.
            Command::Play(stream) => format!("play {}", stream.id),
            command => format!("{command:?}"),
        };
        if let Err(err) = done {
            log(format_args!("speaker: {what}, by {by:?}: {err:#}"));
            return Err(format!("{err:#}"));
        }
        log(format_args!("speaker: {what}, by {by:?}"));
        self.schedule.follow(&command);
        let _ = self.events.send(Event::Done(command, by));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use stationd_core::legacy::Stream;
    use stationd_player::legacy::duck::Mixer;

    struct NoMixer;

    impl Mixer for NoMixer {
        fn get(&self) -> std::io::Result<u8> {
            Ok(0)
        }

        fn set(&self, _: u8) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn station(dir: &Path) -> Station {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let schedule = Schedule::load(None, jiff::tz::TimeZone::UTC).unwrap();
        let volume = Volume::new(Box::new(NoMixer), dir);
        Station::new(Arc::new(volume), Arc::new(schedule)).unwrap()
    }

    fn all(events: &mut broadcast::Receiver<Event>) -> Vec<Event> {
        std::iter::from_fn(|| events.try_recv().ok()).collect()
    }

    #[tokio::test]
    async fn a_command_is_carried_out_and_told_or_its_failure_returned() {
        let dir = std::env::temp_dir().join(format!("stationd-station-{}", uuid::Uuid::new_v4()));
        let station = station(&dir);
        let mut events = station.events();
        let err = station.run(Command::Volume(4), By::Skill).unwrap_err();
        assert!(err.starts_with("write "), "{err}");
        let nowhere = Stream::new("s", "no url", "", 0);
        assert!(station.run(Command::Play(nowhere), By::Skill).is_err());
        assert_eq!(all(&mut events), []);

        std::fs::create_dir(&dir).unwrap();
        station.run(Command::Volume(4), By::Skill).unwrap();
        let kept = std::fs::read_to_string(dir.join("last_vendor_volume")).unwrap();
        assert_eq!(kept, "8");
        assert_eq!(
            all(&mut events),
            [Event::Done(Command::Volume(4), By::Skill)]
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn what_is_due_rings_is_said_or_stops_its_own_stream() {
        let station = station(Path::new("nowhere"));
        let mut events = station.events();
        let now: Timestamp = "2026-12-02T16:00:00Z".parse().unwrap();
        let later = now + jiff::SignedDuration::from_secs(60);
        let schedule = &station.schedule;
        let stop = Event::Done(Command::StopPlayer, By::Skill);

        schedule.add_timer(now, 60, "чай").unwrap();
        schedule.add_alarm(now, "16:01", None, &[], "").unwrap();
        schedule
            .add_reminder(now, "2026-12-02T16:01", "плита")
            .unwrap();
        schedule.follow(&Command::Play(Stream::new("s1", "", "", 0)));
        schedule.add_stop(now, 60, "").unwrap();
        assert!(station.fire_due(now).is_empty());
        assert_eq!(station.fire_due(later).len(), 4);
        assert_eq!(
            all(&mut events),
            [
                Event::Ring { alarm: false },
                Event::Ring { alarm: true },
                Event::Done(Command::Say("Напоминаю: плита".into()), By::Skill),
                stop,
            ]
        );
        assert_eq!(schedule.playing(), None);
    }
}
