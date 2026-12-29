//! What one model of speaker has and how its firmware introduces it.

use std::fmt;
use std::path::Path;

use anyhow::Context;
use serde::Deserialize;

mod builtin;
mod device_id;
mod models;

use models::named_in;

const GENERIC: &str = "generic";

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Profile {
    /// `cucumber`, `yandexmicro`, …; `generic` for a model nobody described.
    pub id: String,
    /// For people: «Станция Миди».
    pub title: String,
    /// What the firmware calls the speaker to the cloud and over Bluetooth.
    pub name: String,
    /// The stock firmware's version, empty when unknown.
    pub firmware: String,
    /// Tried on a real speaker of this model.
    pub verified: bool,
    pub speaker: SpeakerHw,
    pub mic: MicHw,
    pub leds: Vec<LedHw>,
    pub clock: Option<ClockHw>,
    pub buttons: ButtonsHw,
    /// Points of the curve from the stock volume, 0–20, two steps a level, to
    /// the 0–255 of ALSA; linear in between.
    pub volume_map: Vec<(u32, u32)>,
    pub smart_volume: Option<SmartVolume>,
    pub stock: Stock,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct SpeakerHw {
    /// The ALSA device behind the softvol `Master`.
    pub play: String,
    /// The one past it, for speech.
    pub direct: Option<Direct>,
    pub softvol_min_db: f32,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Direct {
    pub pcm: String,
    pub rate: u32,
    pub channels: usize,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct MicHw {
    /// The name of the calibration in the `mic` crate.
    pub preset: String,
    /// Frames.
    pub period: u32,
    pub buffer: u32,
    /// Read together, a frame of each at a time.
    pub streams: Vec<MicStream>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct MicStream {
    /// Under `/dev/snd`.
    pub node: String,
    pub channels: usize,
    /// The channels of it the preset takes, in the preset's order.
    pub take: Vec<usize>,
}

/// Directories of patterns are under `/system/vendor/quasar/ledpatterns`,
/// colors are `RRGGBB`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(untagged)]
pub enum LedHw {
    Fb {
        fb: String,
        count: usize,
        #[serde(default)]
        patterns: String,
        #[serde(default)]
        muted: Option<String>,
        /// Patterns this screen does not show.
        #[serde(default)]
        skip: Vec<String>,
    },
    Sysfs {
        /// A name under `/sys/class/leds` with `{color}` and `{n}`.
        sysfs: String,
        count: usize,
        #[serde(default)]
        patterns: String,
        #[serde(default)]
        muted: Option<String>,
        /// The directory of color corrections, one file for each body color.
        #[serde(default)]
        colors: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ClockHw {
    pub currents: Vec<String>,
    /// Names under `/sys/class/backlight`.
    pub backlights: Vec<String>,
    /// The light sensor's name among the IIO devices.
    pub sensor: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Deserialize)]
pub struct ButtonsHw {
    /// `KEY_MUTE` tells the state of the switch, not a press.
    pub mute_is_state: bool,
    pub mute_stops_answer: bool,
    pub gestures: bool,
}

/// From `smart_volume` of the model's `quasar.cfg`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct SmartVolume {
    /// SPL of a full-scale signal, in dB.
    pub spl_shift: f64,
    /// Rules for each volume up to the given percent.
    pub thresholds: Vec<(f64, Vec<SmartRule>)>,
}

/// `(loudest ambient SPL, target percent)`; no SPL is any, no target keeps the
/// volume.
pub type SmartRule = (Option<f64>, Option<u8>);

/// How the stock firmware introduces itself to the cloud. What is missing is
/// empty.
#[derive(Clone, Default, PartialEq, Deserialize)]
pub struct Stock {
    pub app_id: String,
    pub app_version: String,
    pub manufacturer: String,
    pub os: String,
    pub os_version: String,
    pub experiments: Vec<String>,
    pub api_key: String,
    /// `(id, secret)`.
    pub x_client: (String, String),
    pub auth_client: (String, String),
}

impl fmt::Debug for Stock {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Stock(<redacted>)")
    }
}

impl Profile {
    /// Never fails: a model nobody described gets the generic profile.
    pub fn load(_dir: &Path) -> &'static Self {
        let id = model().unwrap_or(GENERIC);
        Box::leak(Box::new(Self::of(id)))
    }

    /// The profile of the model `id` with nothing read from a speaker.
    pub(crate) fn of(id: &str) -> Self {
        builtin::profile(id)
    }

    pub fn device_id(&self) -> anyhow::Result<String> {
        device_id::read(
            Path::new("/proc/cmdline"),
            Path::new("/sys/class/unifykeys"),
        )
        .context("cannot tell the speaker's serial number")
    }
}

/// The model of the speaker this runs on, if its name is known.
pub fn model() -> Option<&'static str> {
    if Path::new("/sys/class/leds/micro:red:ring1").exists() {
        return Some("yandexmicro");
    }
    named_in(&std::fs::read("/proc/device-tree/compatible").ok()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_known_models_and_an_unknown_one_have_a_profile() {
        let midi = Profile::of("cucumber");
        let direct = midi.speaker.direct.unwrap();
        assert_eq!(
            (direct.pcm.as_str(), direct.rate, direct.channels),
            ("plug:mixer", 96_000, 4)
        );
        assert!(midi.verified && midi.clock.is_some());
        assert!(matches!(midi.leds[0], LedHw::Fb { .. }));

        let lite = Profile::of("yandexmicro");
        assert!(lite.buttons.mute_is_state && lite.clock.is_none());
        assert!(matches!(lite.leds[0], LedHw::Sysfs { .. }));

        let other = Profile::of("plum");
        assert_eq!(other.id, "plum");
        assert!(!other.verified && other.leds.is_empty());
    }

    #[test]
    fn led_outputs_are_told_by_their_key() {
        let leds: Vec<LedHw> = serde_json::from_str(
            r#"[{"fb": "/dev/fb1", "count": 6, "patterns": "oknix", "skip": ["volume"]},
                {"sysfs": "micro:{color}:ring{n}", "count": 3, "muted": "ff0000"}]"#,
        )
        .unwrap();
        assert!(matches!(&leds[0], LedHw::Fb { skip, .. } if skip == &["volume"]));
        assert!(matches!(&leds[1], LedHw::Sysfs { count: 3, .. }));
    }

    #[test]
    fn keys_do_not_show_in_debug_output() {
        let stock = Stock {
            api_key: "k3y".into(),
            ..Stock::default()
        };
        assert!(!format!("{stock:?}").contains("k3y"));
    }
}
