//! Speaking an answer sentence by sentence while it is still being written.

use std::sync::Mutex;

use futures_util::{StreamExt, future, stream};
use stationd_cloud::Cloud;
use stationd_core::{Pcm, PcmRx, PcmTx, ProviderError};
use stationd_helpers::lock;
use stationd_player::Level;
use stationd_providers::VoiceRoute;
use stationd_providers::fallback::{Attempt, Chain, ChainError, Key};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::Instant;

use crate::brain::{Ctx, Live, keyed};
use crate::config::Who;
use crate::tone::Style;
use crate::turns::StepStage;

/// Sentences synthesized at once; free voices are rate-limited.
const LOOKAHEAD: usize = 2;
/// How loud a whispered answer is, of the usual loudness.
const WHISPER_PERCENT: u32 = 85;

/// How the speaker was told to talk.
#[derive(Default)]
pub(crate) struct Manner(Mutex<Told>);

struct Told {
    whisper: bool,
    /// For the answer being made.
    once: bool,
    /// The night's own whisper, apart from the user's.
    night: bool,
    percent: u8,
}

impl Default for Told {
    fn default() -> Self {
        Self {
            whisper: false,
            once: false,
            night: false,
            percent: 100,
        }
    }
}

impl Manner {
    /// Another answer begins.
    pub fn begin(&self) {
        lock(&self.0).once = false;
    }

    pub fn whisper(&self, on: bool) {
        lock(&self.0).whisper = on;
    }

    pub fn whisper_once(&self) {
        lock(&self.0).once = true;
    }

    pub fn mode(&self, percent: u8, whisper: bool) {
        let mut told = lock(&self.0);
        told.percent = percent.min(100);
        told.night = whisper;
    }

    /// Whether the user asked for whispers till told otherwise.
    pub fn whispering(&self) -> bool {
        lock(&self.0).whisper
    }

    /// Whether an answer whispers: the user did, or it was asked for.
    pub fn whispers(&self, user: bool) -> bool {
        let told = lock(&self.0);
        user || told.whisper || told.once || told.night
    }

    pub fn level(&self, whisper: bool) -> Level {
        let percent = u32::from(lock(&self.0).percent);
        let percent = match whisper {
            true => percent * WHISPER_PERCENT / 100,
            false => percent,
        };
        Level::User {
            percent: u8::try_from(percent).unwrap_or(100),
        }
    }
}

pub(crate) type Voices = Vec<(Key, Who<VoiceRoute>)>;

/// The voices in the order to try them: those made for whispering are the last
/// to speak up, and the first to whisper.
pub(crate) fn voices(live: &Live, cloud: &Cloud, whisper: bool) -> Voices {
    let mut order = keyed(live.chains(cloud).voices, VoiceRoute::key);
    order.sort_by_key(|(_, who)| matches!(who, Who::Route(r) if r.whisper) != whisper);
    order
}

/// The voice an answer starts in now.
pub(crate) fn answering<'a>(live: &Live, order: &'a Voices) -> Option<&'a (Key, Who<VoiceRoute>)> {
    let (now, cooldowns) = (Instant::now(), live.engines.cooldowns());
    order
        .iter()
        .find(|(key, _)| !cooldowns.is_cooling(key, now))
}

/// Names what a voice sounds like: any setting of it changed, its clips are
/// stale.
pub(crate) fn signature(live: &Live, who: &Who<VoiceRoute>) -> String {
    match who {
        Who::Route(route) => serde_json::json!(route).to_string(),
        Who::Alice | Who::Local => format!("alice {}", live.config.alice.voice),
    }
}

/// Speaks `sentences` as they come in one voice, the first that gives any
/// sound. `play` is called with the first of it. Nothing at all to say is no
/// error; a voice failing later leaves the answer cut short.
pub(crate) async fn speak(
    c: Ctx<'_>,
    mut sentences: mpsc::UnboundedReceiver<String>,
    style: &Style,
    play: impl FnMut(Level) -> PcmTx + Send,
) -> Result<(), ChainError> {
    let Some(first) = sentences.recv().await else {
        return Ok(());
    };
    // Known only now, so that «говори шёпотом» is answered in a whisper.
    let whisper = c.b.manner.whispers(style.whisper);
    let level = c.b.manner.level(whisper);
    let voicing = Voicing {
        c,
        order: voices(c.live, &c.b.cloud, whisper),
        whisper,
        speed: style.speed,
        chosen: watch::channel(None).0,
    };
    let (queue, queued) = mpsc::unbounded_channel();
    let rest = stream::poll_fn(move |cx| sentences.poll_recv(cx));
    let voicing = &voicing;
    let synthesis = stream::once(future::ready(first))
        .chain(rest)
        .enumerate()
        .map(move |(n, text)| {
            let (pcm, sound) = mpsc::unbounded_channel();
            let (done, over) = oneshot::channel();
            let _ = queue.send((sound, over));
            async move {
                let voiced = voicing.sentence(n == 0, &text, &pcm).await;
                drop(pcm);
                let _ = done.send(voiced);
            }
        })
        .buffered(LOOKAHEAD)
        .for_each(|()| future::ready(()));
    let playback = in_order(queued, level, play);
    tokio::pin!(playback);
    tokio::select! {
        biased;
        spoken = &mut playback => return spoken,
        () = synthesis => {}
    }
    playback.await
}

/// The sound of a sentence, and how its synthesis ended.
type Voiced = (PcmRx, oneshot::Receiver<Result<(), ChainError>>);

/// Plays the sentences one after another up to the first that failed.
async fn in_order(
    mut sentences: mpsc::UnboundedReceiver<Voiced>,
    level: Level,
    mut play: impl FnMut(Level) -> PcmTx,
) -> Result<(), ChainError> {
    let mut out = None;
    while let Some((mut sound, over)) = sentences.recv().await {
        while let Some(pcm) = sound.recv().await {
            let _ = out.get_or_insert_with(|| play(level)).send(pcm);
        }
        over.await.unwrap_or(Ok(()))?;
    }
    Ok(())
}

/// One answer being voiced.
struct Voicing<'a> {
    c: Ctx<'a>,
    order: Voices,
    whisper: bool,
    speed: Option<f64>,
    /// The voice of the first sentence, once it is heard.
    chosen: watch::Sender<Option<Key>>,
}

impl Voicing<'_> {
    async fn sentence(&self, first: bool, text: &str, out: &PcmTx) -> Result<(), ChainError> {
        let mut order = self.order.clone();
        if !first {
            let mut chosen = self.chosen.subscribe();
            let voice = chosen.wait_for(Option::is_some).await;
            let voice = voice.map(|v| v.clone()).unwrap_or_default();
            order.sort_by_key(|(key, _)| Some(key) != voice.as_ref());
        }
        if self.clip(&order, text, out) {
            return Ok(());
        }
        let began = Instant::now();
        let mut chain = Chain::new(order, self.c.live.engines.cooldowns());
        while let Some(who) = chain.next() {
            match self.attempt(&who, text, out).await {
                Ok(broke_off) => {
                    let mut ok = chain.done(());
                    ok.failures.extend(broke_off.map(|error| Attempt {
                        route: format!("{} broke off", ok.route),
                        error,
                    }));
                    self.chose(&ok.route);
                    let (trace, stage) = (self.c.trace, StepStage::Voice);
                    trace.asked(stage, &ok.route, began, text, None, &ok.failures);
                    return Ok(());
                }
                Err(err) => chain.failed(err),
            }
        }
        // Another voice is better than none.
        if let Some(pcm) = self.c.b.clips.any(text) {
            let _ = out.send(pcm);
            self.chose("");
            return Ok(());
        }
        let err = chain.give_up();
        self.c.trace.note(&format!("voice: {err}"));
        Err(err)
    }

    /// Plays `text` if it was voiced ahead in the voice of this answer, or in
    /// any while every voice rests, as without a network.
    fn clip(&self, order: &Voices, text: &str, out: &PcmTx) -> bool {
        if self.whisper {
            return false;
        }
        let clips = &self.c.b.clips;
        let who = answering(self.c.live, order);
        let pcm = match who {
            Some((_, who)) => clips.get(&signature(self.c.live, who), text),
            None => clips.any(text),
        };
        let Some(pcm) = pcm else { return false };
        let _ = out.send(pcm);
        self.chose(who.or(order.first()).map_or("", |(key, _)| key));
        let (trace, stage) = (self.c.trace, StepStage::Voice);
        trace.step(stage, "clip", Instant::now(), text);
        true
    }

    /// The next sentences wait for it, "" for no voice of the config.
    fn chose(&self, voice: &str) {
        self.chosen.send_if_modified(|chosen| {
            let first = chosen.is_none();
            chosen.get_or_insert_with(|| voice.to_owned());
            first
        });
    }

    /// Fails while nothing was heard. What was said stays said: an error after
    /// that is only told.
    async fn attempt(
        &self,
        who: &Who<VoiceRoute>,
        text: &str,
        out: &PcmTx,
    ) -> Result<Option<ProviderError>, ProviderError> {
        let (tx, mut pieces) = mpsc::unbounded_channel();
        let synthesis = async move {
            let (live, cloud) = (self.c.live, &self.c.b.cloud);
            voice(live, cloud, who, text, self.speed, self.whisper, &tx).await
        };
        let forward = async {
            let mut heard = false;
            while let Some(pcm) = pieces.recv().await {
                heard = true;
                let _ = out.send(pcm);
            }
            heard
        };
        match tokio::join!(synthesis, forward) {
            (Ok(()), true) => Ok(None),
            (Ok(()), false) => Err(ProviderError::BadResponse("no sound".into())),
            (Err(err), true) => Ok(Some(err)),
            (Err(err), false) => Err(err),
        }
    }
}

/// `text` by `who`, `speed` times as fast as it is set.
async fn voice(
    live: &Live,
    cloud: &Cloud,
    who: &Who<VoiceRoute>,
    text: &str,
    speed: Option<f64>,
    whisper: bool,
    out: &PcmTx,
) -> Result<(), ProviderError> {
    match who {
        Who::Alice | Who::Local => {
            let voice = &live.config.alice.voice;
            cloud.speak(text, voice, speed.unwrap_or(1.0), out).await
        }
        Who::Route(route) => {
            let mut route = route.clone();
            if let Some(factor) = speed {
                route.speed = Some(route.speed.unwrap_or(1.0) * factor);
            }
            live.engines.speak(&route, text, whisper, out).await
        }
    }
}

/// The whole of `text` in one voice, with nobody to stand in for it.
pub(crate) async fn collect(
    live: &Live,
    cloud: &Cloud,
    who: &Who<VoiceRoute>,
    text: &str,
) -> Result<Pcm, ProviderError> {
    let (tx, mut pieces) = mpsc::unbounded_channel();
    let whisper = matches!(who, Who::Route(r) if r.whisper);
    voice(live, cloud, who, text, None, whisper, &tx).await?;
    drop(tx);
    let mut whole = Pcm::default();
    // One answer has one rate.
    while let Some(piece) = pieces.recv().await {
        whole.rate = piece.rate;
        whole.samples.extend(piece.samples);
    }
    match whole.samples.is_empty() {
        true => Err(ProviderError::BadResponse("no sound".into())),
        false => Ok(whole),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::Fakes;
    use crate::trace::Trace;
    use crate::turns::Answerer;
    use serde_json::json;
    use stationd_providers::testing::Asked;

    fn pcm(sample: i16) -> Pcm {
        Pcm {
            rate: 24_000,
            samples: vec![sample],
        }
    }

    fn two_voices() -> Fakes {
        Fakes::new(
            "speak",
            json!({
                "alice": {"enabled": false},
                "models": [{"provider": "p", "model": "m"}],
                "voices": [
                    {"provider": "p", "voice": "hush", "whisper": true},
                    {"provider": "p", "voice": "main", "speed": 2.0},
                    {"provider": "p", "voice": "alt"},
                ],
            }),
        )
    }

    /// The first samples of what was played, its level and the end.
    async fn say(
        fakes: &mut Fakes,
        style: &Style,
        sentences: &[&str],
    ) -> (Vec<i16>, Option<Level>, bool) {
        let b = fakes.brain().await;
        let live = b.live();
        let trace = Trace::new(None, Answerer::Model);
        let c = Ctx {
            b: &b,
            live: &live,
            trace: &trace,
        };
        let (tx, rx) = mpsc::unbounded_channel();
        for s in sentences {
            tx.send((*s).to_owned()).unwrap();
        }
        drop(tx);
        let (out, mut played) = mpsc::unbounded_channel();
        let mut at = None;
        let result = speak(c, rx, style, |level| {
            assert_eq!(at.replace(level), None, "one player for an answer");
            out.clone()
        })
        .await;
        drop(out);
        let mut heard = Vec::new();
        while let Some(pcm) = played.recv().await {
            heard.push(pcm.samples[0]);
        }
        (heard, at, result.is_ok())
    }

    fn asked(fakes: &Fakes) -> Vec<(String, String, Option<f64>)> {
        let spoken = fakes.engines_sent().into_iter().filter_map(|a| match a {
            Asked::Speak { route, text, .. } => Some((route.voice?, text, route.speed)),
            _ => None,
        });
        spoken.collect()
    }

    #[tokio::test]
    async fn an_answer_goes_on_in_the_voice_that_began_it() {
        let mut fakes = two_voices();
        fakes.engines.speak = [
            Err(ProviderError::Timeout),
            Ok(pcm(1)),
            Ok(pcm(2)),
            Ok(pcm(3)),
        ]
        .into();
        let (heard, level, ok) = say(&mut fakes, &Style::default(), &["А.", "Б.", "В."]).await;
        assert_eq!((heard, ok), (vec![1, 2, 3], true));
        assert_eq!(level, Some(Level::User { percent: 100 }));
        let voices: Vec<String> = asked(&fakes).into_iter().map(|(v, ..)| v).collect();
        assert_eq!(voices, ["main", "alt", "alt", "alt"]);
    }

    #[tokio::test]
    async fn an_answer_cut_short_keeps_what_was_said_and_one_never_begun_fails() {
        let mut fakes = two_voices();
        let failed = || Err(ProviderError::Timeout);
        fakes.engines.speak = [Ok(pcm(1)), failed(), failed(), failed()].into();
        let (heard, _, ok) = say(&mut fakes, &Style::default(), &["А.", "Б.", "В."]).await;
        assert_eq!((heard, ok), (vec![1], false));

        let mut fakes = two_voices();
        fakes.engines.speak = [failed(), failed(), failed()].into();
        let (heard, level, ok) = say(&mut fakes, &Style::default(), &["А."]).await;
        assert_eq!((heard, level, ok), (vec![], None, false));
        assert!(say(&mut two_voices(), &Style::default(), &[]).await.2);
    }

    /// Alone, the voices failing, a clip of an old voice begins the answer.
    #[tokio::test]
    async fn an_answer_goes_on_after_a_clip_in_no_voice_of_it() {
        let mut fakes = two_voices();
        let clips = crate::clips::Clips::new(fakes.dir.join("clips"));
        clips.keep("an old voice", "А.", &pcm(7)).unwrap();
        let failed = || Err(ProviderError::Timeout);
        fakes.engines.speak = [failed(), failed(), failed(), Ok(pcm(2))].into();
        let style = Style::default();
        let said = say(&mut fakes, &style, &["А.", "Б."]);
        let said = tokio::time::timeout(std::time::Duration::from_secs(5), said).await;
        let (heard, _, ok) = said.expect("it waits for a voice for ever");
        assert_eq!((heard, ok), (vec![7, 2], true));
    }

    #[tokio::test]
    async fn a_whisper_has_its_own_voice_and_the_tempo_scales_the_speed() {
        let mut fakes = two_voices();
        let style = Style {
            whisper: true,
            ..Style::default()
        };
        let (_, level, _) = say(&mut fakes, &style, &["А."]).await;
        assert_eq!(asked(&fakes)[0].0, "hush");
        assert_eq!(level, Some(Level::User { percent: 85 }));

        let mut fakes = two_voices();
        let style = Style {
            speed: Some(1.1),
            ..Style::default()
        };
        say(&mut fakes, &style, &["А."]).await;
        assert_eq!(asked(&fakes)[0].2, Some(2.2));
    }

    #[test]
    fn the_night_whispers_and_quiets_apart_from_the_user() {
        let manner = Manner::default();
        manner.mode(60, true);
        assert!(manner.whispers(false) && !manner.whispering());
        assert_eq!(manner.level(true), Level::User { percent: 51 });
        manner.mode(100, false);
        manner.whisper_once();
        assert!(manner.whispers(false));
        manner.begin();
        assert!(!manner.whispers(false));
    }
}
