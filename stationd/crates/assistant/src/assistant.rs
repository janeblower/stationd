//! Everything from the microphone's stream to the sound of an answer, as the
//! panel and `main` see it.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;
use stationd_cloud::Cloud;
use stationd_core::{MIC_RATE, Mic, Pcm, Profile, ProviderError, Speaker};
use stationd_helpers::audio::{OPUS_RATE, OggReader, resample};
use stationd_helpers::gate::Gate;
use stationd_helpers::lock;
use stationd_providers::{Engines, HearingRoute, VoiceRoute};
use stationd_skills::Skills;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

use crate::brain::{Brain, Live, cloud_hears, replay};
use crate::clips;
use crate::conductor::Conductor;
use crate::config::{self, ALICE, Config, Edit, EditError, Who};
use crate::home::{self, BodyState, Problem, Severity};
use crate::speak::collect;
use crate::station::{Notice, Order, Station};
use crate::turns::{Turn, Turns};

/// The capture skips its first two seconds.
const MIC_STARTS: Duration = Duration::from_secs(15);
const TURNS: &str = "/tmp/stationd/turns.jsonl";

pub struct Parts {
    /// Where the config, the keys and the skills are.
    pub dir: PathBuf,
    pub profile: &'static Profile,
    pub mic: Mic,
    pub gate: Gate,
}

pub struct Assistant {
    dir: PathBuf,
    profile: &'static Profile,
    brain: Arc<Brain>,
    load_problems: Mutex<Vec<Problem>>,
    /// One change at a time; the revision after it.
    changed: Mutex<watch::Sender<String>>,
    /// None in the tests of the panel.
    body: Option<Body>,
}

/// What only a real speaker has.
struct Body {
    station: Arc<Station>,
    words: watch::Sender<Vec<String>>,
    /// The upkeep of the engines of the present config.
    upkeep: Mutex<JoinHandle<()>>,
    mic: Mic,
    /// Wake words without a working model.
    deaf: watch::Receiver<Vec<String>>,
    gate: Gate,
    began: Instant,
    setup_held: Mutex<Option<mpsc::UnboundedReceiver<()>>>,
}

/// Never fails: what does not work is in [`Assistant::problems`]. Must run
/// inside a tokio runtime.
pub fn start(p: Parts) -> Arc<Assistant> {
    let (dir, profile) = (p.dir, p.profile);
    let (config, problems) = Config::load(&dir);
    let live = Live::new(config, &dir, None);
    let config = live.config.clone();
    let (orders, ordered) = mpsc::unbounded_channel();
    let color = config.speaker.led_color.as_deref();
    let (tz, gate) = (live.tz.clone(), p.gate.clone());
    let (station, asked) = Station::new(&dir, profile, gate, tz, color, orders);
    let station = Arc::new(station);
    let upkeep = tokio::spawn(live.engines.clone().maintain());
    let brain = Arc::new(think_with(live, &dir, profile, p.gate.clone(), &station));

    let words = watch::channel(config.wake_words()).0;
    let (listen, listens) = mpsc::unbounded_channel();
    let (heard, deaf) = stationd_wake::start(
        &dir,
        words.subscribe(),
        p.mic.clone(),
        station.sounding(),
        station.mics(),
        listens,
        check(brain.clone()),
    );
    let conductor = Conductor::new(
        brain.clone(),
        station.clone(),
        p.mic.clone(),
        heard,
        ordered,
        listen,
    );
    tokio::spawn(conductor.run());
    let (setup, setup_held) = mpsc::unbounded_channel();
    tokio::spawn(station.clone().follow(asked, setup));
    tokio::spawn(brain.skills.clone().maintain());
    tokio::spawn(clips::maintain(brain.clone()));
    tokio::spawn(stationd_hw::keep_time());
    let gate = p.gate.clone();
    // Told in the log at once, not when the panel is opened.
    tokio::task::spawn_blocking(move || gate.on());

    let assistant = Arc::new(Assistant {
        changed: Mutex::new(watch::channel(config::revision(&dir)).0),
        dir,
        profile,
        brain,
        load_problems: Mutex::new(problems),
        body: Some(Body {
            station: station.clone(),
            words,
            upkeep: Mutex::new(upkeep),
            mic: p.mic,
            deaf,
            gate: p.gate,
            began: Instant::now(),
            setup_held: Mutex::new(Some(setup_held)),
        }),
    });
    tokio::spawn(follow_zone(assistant.clone(), station));
    assistant
}

/// The brain of a real speaker.
fn think_with(
    live: Live,
    dir: &Path,
    profile: &'static Profile,
    gate: Gate,
    station: &Arc<Station>,
) -> Brain {
    let speaker: Arc<dyn Speaker> = station.clone();
    let alice = live.config.alice.enabled;
    let cloud = Cloud::start(dir, profile, gate, speaker.clone(), &live.zone, alice);
    let deps = live.deps(dir, &cloud, speaker.clone());
    let skills = Skills::load(live.config.values(), deps);
    let turns = Turns::open(TURNS.into());
    let manner = station.manner.clone();
    Brain::new(dir, live, skills, cloud, speaker, manner, turns)
}

/// The words asr-golos hears around a wake word.
fn check(brain: Arc<Brain>) -> stationd_wake::Check {
    Arc::new(move |audio| {
        let engines = brain.live().engines.clone();
        Box::pin(async move { engines.local().confirm(audio).await })
    })
}

/// The zone the cloud tells counts while the config names none.
async fn follow_zone(assistant: Arc<Assistant>, station: Arc<Station>) {
    loop {
        station.zone_told.notified().await;
        let changed = lock(&assistant.changed);
        let config = assistant.config();
        if config.timezone.is_none() {
            assistant.enliven((*config).clone());
        }
        drop(changed);
    }
}

impl Assistant {
    pub fn config(&self) -> Arc<Config> {
        self.brain.live().config.clone()
    }

    /// Of the file on the disk now.
    pub fn revision(&self) -> String {
        config::revision(&self.dir)
    }

    /// The revision after every [`Assistant::apply`].
    pub fn changed(&self) -> watch::Receiver<String> {
        lock(&self.changed).subscribe()
    }

    /// The ids of the secrets that are saved.
    pub fn secrets(&self) -> Vec<String> {
        config::secrets(&self.dir)
    }

    /// Saves the change and works by it from the next phrase on; gives the new
    /// revision. Blocks for the time of a few small writes; must run inside a
    /// tokio runtime.
    pub fn apply(&self, e: Edit) -> Result<String, EditError> {
        let changed = lock(&self.changed);
        let (config, revision) = config::apply(&self.dir, &e)?;
        self.enliven(config);
        // The file is good now; what a migration left out still is.
        lock(&self.load_problems).retain(|p| p.level == Severity::Warn);
        changed.send_replace(revision.clone());
        Ok(revision)
    }

    /// Works by `config` from now on.
    fn enliven(&self, config: Config) {
        let b = &self.brain;
        let live = Live::new(config, &self.dir, Some(&b.live().engines));
        let config = live.config.clone();
        let deps = live.deps(&self.dir, &b.cloud, b.speaker.clone());
        b.skills.reload(config.values(), deps);
        b.cloud.set_tz(&live.zone);
        b.cloud.enable(config.alice.enabled);
        if let Some(body) = &self.body {
            body.station.set_tz(live.tz.clone());
            body.station.leds.color(config.speaker.led_color.as_deref());
            let wake = config.wake_words();
            body.words.send_if_modified(|words| {
                let new = *words != wake;
                *words = wake;
                new
            });
            let upkeep = tokio::spawn(live.engines.clone().maintain());
            std::mem::replace(&mut *lock(&body.upkeep), upkeep).abort();
        }
        b.set_live(live);
        b.clips.wake();
    }

    pub fn problems(&self) -> Vec<Problem> {
        home::problems(self)
    }

    /// `GET /api/home` without `wifi`.
    pub fn home(&self) -> Value {
        home::home(self)
    }

    /// Newest first, and the id to go on from when there are older ones.
    pub fn turns(&self, n: usize, before: Option<&str>) -> (Vec<Turn>, Option<String>) {
        self.brain.turns.page(n, before)
    }

    pub fn engines(&self) -> Engines {
        self.brain.live().engines.clone()
    }

    pub fn skills(&self) -> &Arc<Skills> {
        &self.brain.skills
    }

    pub fn cloud(&self) -> &Cloud {
        &self.brain.cloud
    }

    pub fn speaker(&self) -> Arc<dyn Speaker> {
        self.brain.speaker.clone()
    }

    /// `text` in the voice of `r`, Alice's too, for the panel to play.
    pub async fn preview(&self, r: &VoiceRoute, text: &str) -> Result<Pcm, ProviderError> {
        let who = match r.provider == ALICE {
            true => Who::Alice,
            false => Who::Route(r.clone()),
        };
        collect(&self.brain.live(), &self.brain.cloud, &who, text).await
    }

    /// What `r` hears in the built-in recording, and in how many milliseconds.
    pub async fn check_hearing(&self, r: &HearingRoute) -> Result<(String, u64), ProviderError> {
        let pcm = check_recording()?;
        let began = Instant::now();
        let text = match r.provider == ALICE {
            true => cloud_hears(&self.brain.cloud, replay(&pcm)).await?,
            false => self.engines().hear(r, &pcm, None).await?.text,
        };
        let ms = u64::try_from(began.elapsed().as_millis()).unwrap_or(u64::MAX);
        Ok((text, ms))
    }

    /// The action button held for the setup network. For `main`, once: a second
    /// receiver gets nothing.
    pub fn setup_held(&self) -> mpsc::UnboundedReceiver<()> {
        let held = self.body.as_ref();
        held.and_then(|b| lock(&b.setup_held).take())
            .unwrap_or_else(|| mpsc::unbounded_channel().1)
    }

    /// The light of a Wi-Fi network being joined.
    pub fn show_joining(&self, on: bool) {
        if let Some(body) = &self.body {
            body.station.show_joining(on);
        }
    }

    /// Lights, the clock and a phrase about the setup network while it has a
    /// password.
    pub fn show_setup(&self, password: Option<String>) {
        if let Some(body) = &self.body
            && body.station.show_setup(password)
        {
            body.station.order(Order::Notice(Notice::Setup));
        }
    }

    pub(crate) fn profile(&self) -> &'static Profile {
        self.profile
    }

    /// Runs a program: not for a thread of the runtime.
    pub(crate) fn body_state(&self) -> Option<BodyState> {
        let body = self.body.as_ref()?;
        Some(BodyState {
            firewall: body.gate.on(),
            hears: body.mic.alive() || body.began.elapsed() < MIC_STARTS,
            deaf: body.deaf.borrow().clone(),
        })
    }

    /// What reading the config said.
    pub(crate) fn load_problems(&self) -> Vec<Problem> {
        lock(&self.load_problems).clone()
    }

    #[cfg(any(test, feature = "testing"))]
    pub(crate) fn brain(&self) -> &Arc<Brain> {
        &self.brain
    }

    /// Without a body, for the tests of the panel.
    #[cfg(any(test, feature = "testing"))]
    pub(crate) fn silent(
        dir: &Path,
        engines: Engines,
        skills: Arc<Skills>,
        cloud: Cloud,
        speaker: Arc<dyn Speaker>,
    ) -> Arc<Self> {
        let (config, problems) = Config::load(dir);
        cloud.enable(config.alice.enabled);
        let live = Live::with(config, dir, engines);
        let turns = Turns::open(dir.join("turns.jsonl"));
        let manner = Arc::default();
        let brain = Brain::new(dir, live, skills, cloud, speaker, manner, turns);
        Arc::new(Self {
            dir: dir.to_owned(),
            profile: stationd_core::testing::profile("cucumber"),
            brain: Arc::new(brain),
            load_problems: Mutex::new(problems),
            changed: Mutex::new(watch::channel(config::revision(dir)).0),
            body: None,
        })
    }
}

/// What the recording of [`Assistant::check_hearing`] says.
pub const CHECK_PHRASE: &str = "Привет, это проверка связи.";

fn check_recording() -> Result<Vec<i16>, ProviderError> {
    let pcm = OggReader::new().push(include_bytes!("check.ogg"))?;
    Ok(resample(&pcm, OPUS_RATE, MIC_RATE))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::Fakes;
    use serde_json::json;
    use stationd_core::Transcript;
    use stationd_providers::Secret;

    #[test]
    fn the_recording_is_a_second_or_two_of_speech() {
        let seconds = check_recording().unwrap().len() as f64 / f64::from(MIC_RATE);
        assert!((1.0..4.0).contains(&seconds), "{seconds}");
    }

    #[tokio::test]
    async fn a_route_is_tried_before_it_is_saved_alice_too() {
        let mut fakes = Fakes::new("tries", json!({}));
        let heard = Transcript {
            text: CHECK_PHRASE.into(),
            score: None,
        };
        fakes.engines.hear = [Ok(heard)].into();
        fakes.cloud.hear = [Ok("привет".into())].into();
        let a = fakes.assistant().await;
        for (provider, text, rate) in [("p", CHECK_PHRASE, 24_000), ("alice", "привет", 48_000)]
        {
            let ear = serde_json::from_value(json!({"provider": provider})).unwrap();
            assert_eq!(a.check_hearing(&ear).await.unwrap().0, text);
            let voice = serde_json::from_value(json!({"provider": provider})).unwrap();
            assert_eq!(a.preview(&voice, "раз").await.unwrap().rate, rate);
        }
        a.setup_held().recv().await;
    }

    #[tokio::test]
    async fn a_change_works_from_the_next_turn_on_and_a_turn_keeps_its_own() {
        let mut fakes = Fakes::new("live", json!({}));
        let a = fakes.assistant().await;
        let before = a.brain.live();
        let edit = Edit {
            patch: json!({
                "models": [{"provider": "p", "model": "m"}],
                "timezone": "Asia/Novosibirsk",
                "router": {"rules": [{"match": "^эй$", "route": "chat"}]},
            }),
            secrets: [("providers/p".into(), Some(Secret::new("k3y")))].into(),
            revision: Some(a.revision()),
            ..Edit::default()
        };
        a.apply(edit).unwrap();
        let live = a.brain.live();
        assert!(before.config.models.is_empty() && before.router.rules.is_empty());
        assert_eq!((live.config.models.len(), live.router.rules.len()), (1, 1));
        assert_eq!(live.zone, "Asia/Novosibirsk");
        assert_eq!(a.secrets(), ["providers/p"]);
    }
}
