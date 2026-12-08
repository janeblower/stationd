//! Reading the user's voice: measuring each utterance and choosing how to
//! answer it.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use serde_json::Value;
use tokio::sync::mpsc;
use tokio::time::Instant;

use super::{Brain, stt_label};
use crate::config::Provider;
use crate::journal::log;
use crate::speech::convert::ogg_to_pcm;
use crate::speech::{Live, websocket};
use crate::voice_features::{self, Features, Heard, Settings, Style, Verdict, analyze, judge};

const DEBUG_DIR: &str = "debug";

impl Brain {
    pub(super) fn voice_settings(&self) -> Settings {
        self.config.user_voice.clone().unwrap_or_default()
    }

    /// Measures the utterance `ogg`, learns from it and decides how to
    /// answer; `None` if it cannot be decoded.
    pub async fn assess(&self, id: &str, request_id: Option<&str>, ogg: &[u8]) -> Option<Verdict> {
        let settings = self.voice_settings();
        let started = Instant::now();
        let owned = ogg.to_vec();
        let measured = tokio::task::spawn_blocking(move || {
            ogg_to_pcm(&owned, voice_features::RATE).map(|pcm| analyze(&pcm))
        })
        .await;
        let measured = measured
            .map_err(|e| e.to_string())
            .and_then(|r| r.map_err(|e| e.to_string()));
        let features = match measured {
            Ok(f) => f,
            Err(e) => {
                log(format_args!("{id}: voice not measured: {e}"));
                return None;
            }
        };
        let took_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let verdict = judge(&settings, &features, &self.heard.medians());
        if let Err(e) = self.heard.learn(&settings, &features) {
            log(format_args!("{id}: voice baseline not saved: {e}"));
        }
        let name = request_id.unwrap_or(id);
        let notes = verdict.notes.join(", ");
        if settings.calibration {
            log(format_args!(
                "{id}: voice {} in {took_ms} ms [{notes}]",
                measurements(name, &features)
            ));
            if settings.save_audio
                && let Err(e) =
                    voice_features::keep_audio(&self.config.dir.join(DEBUG_DIR), name, ogg)
            {
                log(format_args!("{id}: utterance not saved: {e}"));
            }
        } else if !notes.is_empty() {
            log(format_args!("{id}: voice: {notes}"));
        }
        self.heard.record(Heard {
            request_id: name.to_owned(),
            at: self.local_now().strftime("%H:%M:%S").to_string(),
            features,
            took_ms,
            notes: verdict.notes.clone(),
        });
        Some(verdict)
    }

    /// Starts recognizing the `rate` Hz speech on `audio` as it is said, if
    /// the first stt route takes it so and is not resting.
    pub fn listen_live(
        &self,
        audio: mpsc::UnboundedReceiver<Arc<[i16]>>,
        rate: u32,
    ) -> Option<Live> {
        let route = self.config.stt.first()?;
        let Some(Provider::Websocket(p)) = self.config.providers.get(&route.provider) else {
            return None;
        };
        if !websocket::streams(p, rate)
            || self.cooldowns.is_cooling(&stt_label(route), Instant::now())
        {
            return None;
        }
        let p = p.clone();
        Some(Live(tokio::spawn(async move {
            websocket::transcribe_live(&p, audio).await
        })))
    }

    /// Whether this reply whispers: the user whispered, whisper mode is on,
    /// or it is night and whispering at night is asked for.
    pub(crate) fn whispering(&self, style: &Style) -> bool {
        let night = || {
            self.voice_settings().whisper_at_night
                && self
                    .night()
                    .is_some_and(|n| n.active(self.local_now().time()))
        };
        style.whisper
            || self.skills.local.whisper.load(Ordering::Relaxed)
            || self.skills.local.whisper_once.load(Ordering::Relaxed)
            || night()
    }

    /// How loud the reply is, never louder than speech normally is.
    pub(super) fn reply_gain(&self, whisper: bool) -> f32 {
        let whisper_gain = match whisper {
            true => self.voice_settings().whisper_gain(),
            false => 1.0,
        };
        self.tts_gain() * whisper_gain
    }

    /// The latest measurements and the user's medians, for the panel.
    pub fn voice_status(&self) -> Value {
        let mut status = self.heard.status();
        status["whisper_mode"] = Value::Bool(self.skills.local.whisper.load(Ordering::Relaxed));
        status
    }
}

fn measurements(name: &str, f: &Features) -> String {
    format!(
        "request_id={name} dur_ms={} speech_ms={} voiced_pct={:.1} tilt_db={:.1} \
         noise_db={:.1} snr_db={:.1} rate={:.2}",
        f.dur_ms, f.speech_ms, f.voiced_pct, f.tilt_db, f.noise_db, f.snr_db, f.rate
    )
}
