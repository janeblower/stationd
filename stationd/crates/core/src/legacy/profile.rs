//! Hardware profiles for supported speakers: Station Midi (`cucumber`) and
//! Station Lite (`yandexmicro`).

use std::path::Path;
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

/// Configured hardware model; `Auto` detects from `/proc/device-tree/compatible`
/// and sysfs LEDs, falling back to `Cucumber` off-device.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HardwareModel {
    #[default]
    Auto,
    Cucumber,
    YandexMicro,
}

impl HardwareModel {
    pub fn is_auto(&self) -> bool {
        *self == Self::Auto
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolvedModel {
    Cucumber,
    YandexMicro,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LedKind {
    /// Station Midi: `/dev/fb0` (24 LEDs) + `/dev/fb1` (6 LEDs).
    Framebuffer,
    /// Station Lite: 9 sysfs brightness files on I2C AW9110 (`micro:{r,g,b}:ring{1,2,3}`).
    SysfsAw9110,
}

/// `(loudest_ambient_spl, target_percent)`; no SPL is any, no target keeps the volume.
pub type ThresholdRule = (Option<f64>, Option<u8>);

/// What `smart_volume` in the model's `quasar.cfg` says of its microphones and speaker.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SmartVolumeSpec {
    /// `splCalibShift`: SPL of a full-scale signal, in dB.
    pub spl_calib_shift: f64,
    /// `percentThresholds`: rules for each volume up to `from`, in percent.
    pub percent_thresholds: &'static [(f64, &'static [ThresholdRule])],
}

/// Static hardware capabilities for the active speaker model.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HardwareSpec {
    pub model: ResolvedModel,
    pub device_type: &'static str,
    /// ALSA playback PCM routed through `Master Playback Volume` softvol.
    pub playback_device: &'static str,
    /// ALSA playback PCM bypassing softvol (for ducked speech).
    pub direct_device: &'static str,
    pub direct_rate: u32,
    pub direct_channels: usize,
    pub has_clock: bool,
    pub led_kind: LedKind,
    pub default_keys_dev: &'static str,
    pub default_mute_dev: &'static str,
    pub led_patterns_dir: &'static str,
    pub led_configs_dir: &'static str,
    /// ALSA softvol minimum dB (from `amixer cget`: `-60.0` on Midi, `-51.0` on Lite).
    pub softvol_min_db: f32,
    /// ALSA value for platform volume 1 (49 on Midi, 0 = linear 0..255 on Lite).
    pub alsa_at_1: u32,
    /// True when `KEY_MUTE` reports absolute hardware latch state (1 = muted,
    /// 0 = unmuted), as `gpio-keys-filter` (`btn_mute_state`) on Station Lite.
    pub mute_key_is_state: bool,
    pub smart_volume: SmartVolumeSpec,
}

pub const CUCUMBER: HardwareSpec = HardwareSpec {
    model: ResolvedModel::Cucumber,
    device_type: "cucumber",
    playback_device: "speakers",
    direct_device: "plug:mixer",
    direct_rate: 96_000,
    direct_channels: 4,
    has_clock: true,
    led_kind: LedKind::Framebuffer,
    default_keys_dev: "/dev/input/event3",
    default_mute_dev: "/dev/input/event2",
    led_patterns_dir: "/system/vendor/quasar/ledpatterns/ring",
    led_configs_dir: "/system/vendor/quasar/ledconfigs",
    softvol_min_db: -60.0,
    alsa_at_1: 49,
    mute_key_is_state: false,
    smart_volume: SmartVolumeSpec {
        spl_calib_shift: 121.8,
        percent_thresholds: &[
            (0.0, &[(None, Some(10))]),
            (14.9999, &[(Some(36.65), None), (None, Some(30))]),
            (24.9999, &[(Some(40.65), None), (None, Some(40))]),
            (34.9999, &[(Some(45.15), None), (None, Some(50))]),
            (44.9999, &[(Some(50.15), None), (None, Some(60))]),
            (54.9999, &[(Some(55.15), None), (None, Some(70))]),
            (64.9999, &[(Some(59.65), None), (None, Some(80))]),
            (74.9999, &[(Some(55.15), Some(50)), (None, None)]),
            (84.9999, &[(Some(59.65), Some(60)), (None, None)]),
            (94.9999, &[(Some(64.65), Some(70)), (None, None)]),
            (100.0, &[(Some(69.65), Some(80)), (None, None)]),
        ],
    },
};

pub const YANDEXMICRO: HardwareSpec = HardwareSpec {
    model: ResolvedModel::YandexMicro,
    device_type: "yandexmicro",
    playback_device: "default",
    direct_device: "dmix_spk_plug",
    direct_rate: 48_000,
    direct_channels: 2,
    has_clock: false,
    led_kind: LedKind::SysfsAw9110,
    default_keys_dev: "/dev/input/event1",
    default_mute_dev: "/dev/input/event0",
    led_patterns_dir: "/system/vendor/quasar/ledpatterns",
    led_configs_dir: "/system/vendor/quasar/ledconfigs",
    softvol_min_db: -51.0,
    alsa_at_1: 0,
    mute_key_is_state: true,
    smart_volume: SmartVolumeSpec {
        spl_calib_shift: 125.3,
        percent_thresholds: &[
            (0.0, &[(None, Some(10))]),
            (14.9999, &[(Some(27.85), None), (None, Some(30))]),
            (24.9999, &[(Some(31.35), None), (None, Some(40))]),
            (34.9999, &[(Some(36.35), None), (None, Some(50))]),
            (44.9999, &[(Some(40.85), None), (None, Some(60))]),
            (54.9999, &[(Some(45.85), None), (None, Some(70))]),
            (64.9999, &[(Some(52.85), None), (None, Some(80))]),
            (74.9999, &[(None, None)]),
            (84.9999, &[(None, None)]),
            (94.9999, &[(Some(55.85), Some(70)), (None, None)]),
            (100.0, &[(Some(62.85), Some(80)), (None, None)]),
        ],
    },
};

static ACTIVE: OnceLock<HardwareSpec> = OnceLock::new();

/// Resolves `model` to a concrete [`HardwareSpec`].
pub fn resolve(model: HardwareModel) -> HardwareSpec {
    match model {
        HardwareModel::Cucumber => CUCUMBER,
        HardwareModel::YandexMicro => YANDEXMICRO,
        HardwareModel::Auto => detect_from(
            Path::new("/proc/device-tree/compatible"),
            Path::new("/sys/class/leds/micro:red:ring1"),
            std::env::var("STATIOND_MODEL").ok().as_deref(),
        ),
    }
}

/// Initializes the process-wide hardware profile once at startup.
pub fn init(model: HardwareModel) -> &'static HardwareSpec {
    ACTIVE.get_or_init(|| resolve(model))
}

/// Returns the active hardware profile (auto-detecting if [`init`] was not called).
pub fn active() -> &'static HardwareSpec {
    ACTIVE.get_or_init(|| resolve(HardwareModel::Auto))
}

fn detect_from(
    compatible_path: &Path,
    micro_led_path: &Path,
    env_override: Option<&str>,
) -> HardwareSpec {
    if let Some(model) = env_override {
        match model.trim().to_ascii_lowercase().as_str() {
            "yandexmicro" | "lite" | "micro" => return YANDEXMICRO,
            "cucumber" | "midi" => return CUCUMBER,
            _ => {}
        }
    }
    if micro_led_path.exists() {
        return YANDEXMICRO;
    }
    if let Ok(bytes) = std::fs::read(compatible_path) {
        let text = String::from_utf8_lossy(&bytes).to_ascii_lowercase();
        if text.contains("yandexmicro") || text.contains("station-micro") {
            return YANDEXMICRO;
        }
        if text.contains("cucumber") {
            return CUCUMBER;
        }
    }
    CUCUMBER
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg_attr(windows, ignore = "sysfs names hold colons")]
    fn detects_yandexmicro_from_compatible_or_sysfs_or_env() {
        let dir = std::env::temp_dir().join(format!("stationd-prof-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let compat = dir.join("compatible");
        let led = dir.join("micro:red:ring1");

        std::fs::write(&compat, b"yandex,yandexmicro\0amlogic,axg\0").unwrap();
        assert_eq!(
            detect_from(&compat, &led, None).model,
            ResolvedModel::YandexMicro
        );

        std::fs::write(&compat, b"yandex,cucumber\0").unwrap();
        assert_eq!(
            detect_from(&compat, &led, None).model,
            ResolvedModel::Cucumber
        );

        assert_eq!(
            detect_from(&compat, &led, Some("yandexmicro")).model,
            ResolvedModel::YandexMicro
        );
        assert_eq!(
            detect_from(&compat, &led, Some("cucumber")).model,
            ResolvedModel::Cucumber
        );

        std::fs::create_dir_all(&led).unwrap();
        assert_eq!(
            detect_from(&compat, &led, None).model,
            ResolvedModel::YandexMicro
        );

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn explicit_models_resolve_deterministically() {
        let micro = resolve(HardwareModel::YandexMicro);
        assert_eq!(micro.direct_device, "dmix_spk_plug");
        assert_eq!((micro.direct_rate, micro.direct_channels), (48_000, 2));
        assert!(!micro.has_clock);
        assert_eq!(micro.led_kind, LedKind::SysfsAw9110);

        let midi = resolve(HardwareModel::Cucumber);
        assert_eq!(midi.direct_device, "plug:mixer");
        assert_eq!((midi.direct_rate, midi.direct_channels), (96_000, 4));
        assert!(midi.has_clock);
        assert_eq!(midi.led_kind, LedKind::Framebuffer);
    }
}
