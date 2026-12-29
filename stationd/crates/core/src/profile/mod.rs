//! What one model of speaker has and how its firmware introduces it.

use std::fmt;
use std::path::Path;

use anyhow::Context;
use serde::Deserialize;
use serde::de::Error;
use serde_json::{Value, json};
use stationd_helpers::journal::log;
use stationd_helpers::json::merge;

mod device_id;
mod models;
mod quasar_cfg;

use models::model;

const GENERIC: &str = "generic";
const QUASAR_CFG: &str = "/system/vendor/quasar/quasar.cfg";
const BUILT_IN: [&str; 2] = [
    include_str!("../../profiles/cucumber.json"),
    include_str!("../../profiles/yandexmicro.json"),
];

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Profile {
    /// As the firmware names the model; `generic` when nothing names it.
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
    #[serde(skip)]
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
    /// The brightness file of a segment, `{loc}` standing for it.
    pub segments: String,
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
    /// Later layers win: the generic profile, that of the model, the stock
    /// `quasar.cfg`, `profile.json` in `dir`. Never fails: a layer that does
    /// not fit is left out, a model nobody described gets the generic one.
    pub fn load(dir: &Path) -> &'static Self {
        let stock = read_json(Path::new(QUASAR_CFG));
        let own = read_json(&dir.join("profile.json")).or_else(|| forced_by_old_config(dir));
        Box::leak(Box::new(Self::of_layers(
            model(),
            stock.as_ref(),
            own.as_ref(),
        )))
    }

    /// The profile of the model `id` with nothing read from a speaker.
    pub(crate) fn of(id: &str) -> Self {
        compose(id, None, None).expect("the built-in profiles are whole")
    }

    fn of_layers(model: Option<&str>, stock: Option<&Value>, own: Option<&Value>) -> Self {
        let id = own
            .and_then(|own| own.get("id")?.as_str())
            .or_else(|| stock.and_then(quasar_cfg::model))
            .or(model)
            .unwrap_or(GENERIC);
        for (stock, own) in [(stock, own), (stock, None)] {
            match compose(id, stock, own) {
                Ok(profile) => return profile,
                Err(err) => log(format_args!("profile of {id}: {err}")),
            }
        }
        Self::of(id)
    }

    pub fn device_id(&self) -> anyhow::Result<String> {
        device_id::read(
            Path::new("/proc/cmdline"),
            Path::new("/sys/class/unifykeys"),
        )
        .context("cannot tell the speaker's serial number")
    }
}

fn compose(
    id: &str,
    stock: Option<&Value>,
    own: Option<&Value>,
) -> Result<Profile, serde_json::Error> {
    let mut profile: Value = serde_json::from_str(include_str!("../../profiles/generic.json"))?;
    merge(&mut profile, &json!({"id": id, "mic": {"preset": id}}));
    let known = BUILT_IN
        .iter()
        .filter_map(|text| serde_json::from_str::<Value>(text).ok())
        .find(|known| known["id"] == id);
    match (known, stock) {
        (Some(known), _) => merge(&mut profile, &known),
        (None, Some(stock)) => {
            let guess = quasar_cfg::guess(stock, &profile["mic"]["streams"]);
            merge(&mut profile, &guess);
        }
        (None, None) => {}
    }
    if let Some(stock) = stock {
        merge(&mut profile, &quasar_cfg::patch(stock));
    }
    if let Some(own) = own {
        merge(&mut profile, own);
    }
    let stock = profile["stock"].take();
    Ok(Profile {
        // The text of the error would quote a secret.
        stock: serde_json::from_value(stock)
            .map_err(|_| serde_json::Error::custom("a field of `stock` has a wrong type"))?,
        ..serde_json::from_value(profile)?
    })
}

/// 0.4 kept a forced model in its config, which becomes `profile.json` only
/// after the profile is loaded: too late for the trial boot of an upgrade.
fn forced_by_old_config(dir: &Path) -> Option<Value> {
    let config = read_json(&dir.join("config.json"))?;
    let id = config.pointer("/platform/model")?.as_str()?;
    (id != "auto").then(|| json!({"id": id}))
}

fn read_json(path: &Path) -> Option<Value> {
    let text = std::fs::read(path).ok()?;
    serde_json::from_slice(&text)
        .inspect_err(|err| log(format_args!("{}: {err}", path.display())))
        .ok()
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

    fn quasar_cfg() -> Value {
        serde_json::from_str(include_str!("testdata/quasar.cfg")).unwrap()
    }

    #[test]
    fn the_stock_file_agrees_with_the_profiles_and_adds_the_keys() {
        let midi = Profile::of_layers(None, Some(&quasar_cfg()), None);
        assert!(midi.stock.experiments.contains(&"quasar_tv".to_owned()));
        assert_eq!(midi.stock.api_key, "test-api-key");
        let client = ("test-x-id".to_owned(), "test-x-secret".to_owned());
        assert_eq!(midi.stock.x_client, client);
        assert_eq!(midi.stock.auth_client.1, "test-auth-secret");
        let built_in = Profile {
            firmware: "0.369.1.46.4778262955.20261013.160".into(),
            stock: midi.stock.clone(),
            ..Profile::of("cucumber")
        };
        assert_eq!(midi, built_in);

        let mut cfg = quasar_cfg();
        let lite = json!({
            "common": {"deviceType": "yandexmicro", "softwareVersion": null},
            "patterns": null,
            "audiod": {"audioDevice": {"vqe": {"preset": "yandexmicro"}}},
            "volume_capability": {
                "volume_manager_settings": {"platformToAlsaMap": "{\"20\": 255, \"0\": 0}"}
            },
            "smart_volume": null,
        });
        merge(&mut cfg, &lite);
        let lite = Profile::of_layers(Some("cucumber"), Some(&cfg), None);
        let built_in = Profile {
            stock: lite.stock.clone(),
            ..Profile::of("yandexmicro")
        };
        assert_eq!(lite, built_in);
    }

    #[test]
    fn a_model_nobody_described_takes_its_wiring_from_the_stock_file() {
        let mut cfg = quasar_cfg();
        let plum = json!({
            "common": {"deviceType": "plum"},
            "audiod": {"audioDevice": {"micChannels": 2, "vqe": {"preset": "plum_x"}}},
        });
        merge(&mut cfg, &plum);
        let plum = Profile::of_layers(None, Some(&cfg), None);
        assert_eq!((plum.id.as_str(), plum.verified), ("plum", false));
        assert_eq!(plum.title, plum.name);
        assert_eq!(plum.mic.preset, "plum_x");
        let stream = &plum.mic.streams[0];
        assert_eq!((stream.channels, stream.take.len()), (6, 6));
    }

    #[test]
    fn the_owners_file_wins_unless_it_is_broken() {
        let own = json!({"id": "yandexmicro", "mic": {"period": 256}, "clock": null});
        let ported = Profile::of_layers(Some("cucumber"), Some(&quasar_cfg()), Some(&own));
        assert_eq!(
            (ported.id.as_str(), ported.mic.period),
            ("yandexmicro", 256)
        );
        assert!(ported.buttons.gestures);

        let broken = json!({"speaker": 5});
        let profile = Profile::of_layers(None, Some(&quasar_cfg()), Some(&broken));
        assert_eq!(profile.id, "cucumber");
        assert_eq!(profile.stock.api_key, "test-api-key");

        let secret = json!({"stock": {"x_client": "s3cret"}});
        let err = compose("cucumber", None, Some(&secret)).unwrap_err();
        assert!(!err.to_string().contains("s3cret"));
    }

    #[test]
    fn a_model_forced_in_an_old_config_counts_until_there_is_a_profile() {
        let dir = stationd_helpers::testing::temp_dir("old-model");
        let id = |file: &str, text: &str| {
            std::fs::write(dir.join(file), text).unwrap();
            Profile::load(&dir).id.clone()
        };
        let auto = id("config.json", r#"{"platform": {"model": "auto"}}"#);
        assert_ne!(auto, "auto");
        let old = r#"{"platform": {"model": "yandexmicro"}}"#;
        assert_eq!(id("config.json", old), "yandexmicro");
        assert_eq!(id("profile.json", r#"{"id": "cucumber"}"#), "cucumber");
        std::fs::remove_dir_all(dir).unwrap();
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
