//! What every turn shares, and what one turn works by.

use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError, RwLock};

use jiff::tz::TimeZone;
use jiff::{Timestamp, ZonedDateTime};
use stationd_cloud::Cloud;
use stationd_core::{Blocks, ProviderError, Speaker};
use stationd_providers::Engines;
use stationd_providers::fallback::Key;
use stationd_skills::{Deps, Skills, ha_access};
use tokio::sync::mpsc;

use crate::clips::Clips;
use crate::config::{self, ALICE, Chains, Config, Who, chains};
use crate::corpus::Corpus;
use crate::dialog::Dialog;
use crate::router::Router;
use crate::speak::Manner;
use crate::tone::Tracker;
use crate::trace::Trace;
use crate::turns::Turns;

/// The config with what is made from it. A turn keeps the one it began with.
pub(crate) struct Live {
    pub config: Arc<Config>,
    pub engines: Engines,
    pub router: Router,
    /// An IANA name.
    pub zone: String,
    pub tz: TimeZone,
}

impl Live {
    /// `before` lends the new engines what it learned of the providers.
    pub fn new(config: Config, dir: &Path, before: Option<&Engines>) -> Self {
        let homes = ha_access(&config.values(), dir);
        let engines = match before {
            Some(engines) => engines.renew(config.engines(), homes),
            None => Engines::new(config.engines(), dir, homes),
        };
        Self::with(config, dir, engines)
    }

    pub fn with(config: Config, dir: &Path, engines: Engines) -> Self {
        let zone = config::timezone(dir, &config);
        Self {
            router: Router::new(&config),
            tz: TimeZone::get(&zone).unwrap_or(TimeZone::UTC),
            zone,
            engines,
            config: Arc::new(config),
        }
    }

    pub fn chains(&self, cloud: &Cloud) -> Chains {
        let up = self.engines.local().up();
        chains(&self.config, up, &cloud.status().borrow())
    }

    pub fn now(&self) -> ZonedDateTime {
        Timestamp::now().to_zoned_datetime(self.tz.clone())
    }

    pub fn deps(&self, dir: &Path, cloud: &Cloud, speaker: Arc<dyn Speaker>) -> Deps {
        Deps {
            dir: dir.to_owned(),
            skills_dir: dir.join(&self.config.skills_dir),
            engines: self.engines.clone(),
            cloud: cloud.clone(),
            speaker,
            tz: self.zone.clone(),
        }
    }
}

pub(crate) struct Brain {
    live: RwLock<Arc<Live>>,
    pub skills: Arc<Skills>,
    pub cloud: Cloud,
    pub speaker: Arc<dyn Speaker>,
    pub manner: Arc<Manner>,
    pub dialog: Mutex<Dialog>,
    pub clips: Clips,
    pub tone: Tracker,
    pub corpus: Arc<Corpus>,
    pub turns: Turns,
}

impl Brain {
    pub fn new(
        dir: &Path,
        live: Live,
        skills: Arc<Skills>,
        cloud: Cloud,
        speaker: Arc<dyn Speaker>,
        manner: Arc<Manner>,
        turns: Turns,
    ) -> Self {
        Self {
            live: RwLock::new(Arc::new(live)),
            skills,
            cloud,
            speaker,
            manner,
            dialog: Mutex::default(),
            clips: Clips::new(dir.join("clips")),
            tone: Tracker::load(dir.join("voice_baseline.json")),
            corpus: Arc::new(Corpus::new(dir.join("recordings"))),
            turns,
        }
    }

    pub fn live(&self) -> Arc<Live> {
        let live = self.live.read().unwrap_or_else(PoisonError::into_inner);
        live.clone()
    }

    pub fn set_live(&self, live: Live) {
        *self.live.write().unwrap_or_else(PoisonError::into_inner) = Arc::new(live);
    }
}

/// What the steps of one turn are given.
#[derive(Clone, Copy)]
pub(crate) struct Ctx<'a> {
    pub b: &'a Brain,
    pub live: &'a Live,
    pub trace: &'a Trace<'a>,
}

/// A stage of [`Chains`] for [`stationd_providers::fallback::Chain`].
pub(crate) fn keyed<R>(stage: Vec<Who<R>>, key: impl Fn(&R) -> Key) -> Vec<(Key, Who<R>)> {
    let named = |who: Who<R>| {
        let key = match &who {
            Who::Local => "local".into(),
            Who::Route(route) => key(route),
            Who::Alice => ALICE.into(),
        };
        (key, who)
    };
    stage.into_iter().map(named).collect()
}

/// A finished phrase as if it was being said.
pub(crate) fn replay(pcm: &[i16]) -> Blocks {
    const BLOCK: usize = 512;
    let (blocks, audio) = mpsc::unbounded_channel();
    for block in pcm.chunks(BLOCK) {
        let _ = blocks.send(block.into());
    }
    audio
}

/// The words Alice hears.
pub(crate) async fn cloud_hears(cloud: &Cloud, audio: Blocks) -> Result<String, ProviderError> {
    let mut texts = cloud.hear(audio);
    while let Some(heard) = texts.recv().await {
        match heard? {
            (text, true) if text.trim().is_empty() => return Err(ProviderError::NoSpeech),
            (text, true) => return Ok(text),
            (_, false) => {}
        }
    }
    Err(ProviderError::Transport("the link was lost".into()))
}

/// Lowercase words without punctuation.
pub(crate) fn words(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect()
}
