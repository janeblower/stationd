//! The models of the speakers, by the name their device tree gives.

use std::path::Path;

/// Every model the stock firmware has a microphone preset for.
const MODELS: [&str; 63] = [
    "yandexstation",
    "yandexstation_2_rev1",
    "yandexstation_2_rev2",
    "yandexstation_2_rev3",
    "yandexstation_2_rev4",
    "yandexstation_2_rev5",
    "yandexstation_2_16kHz",
    "nebula",
    "yandexmini",
    "yandexmini_2",
    "yandexmicro",
    "blackthorn",
    "yandexmidi",
    "chiron",
    "cucumber",
    "orion",
    "magritte_rev1_43in",
    "magritte_rev1_50in",
    "magritte_rev1_55in",
    "magritte_rev1_65in",
    "magritte_rev2_43in",
    "magritte_rev2_50in",
    "magritte_rev2_55in",
    "magritte_rev2_65in",
    "malevich_55in",
    "malevich_65in",
    "malevich_75in",
    "levitan_55in",
    "levitan_65in",
    "monet_43in",
    "monet_50in",
    "monet_55in",
    "monet_65in",
    "monet_garibaldi_43in",
    "monet_garibaldi_50in",
    "monet_garibaldi_55in",
    "monet_garibaldi_65in",
    "shishkin_43in",
    "shishkin_50in",
    "shishkin_55in",
    "shishkin_65in",
    "bergamot",
    "pickle",
    "plum",
    "plum_L05050F-007-6",
    "plum_LY24092502-2",
    "plum_FD50-22F0305",
    "potato",
    "mango",
    "repa",
    "brukva",
    "starling",
    "yas_aurus",
    "yas_electro_umo8",
    "yas_gac_electro",
    "yas_gwm_cux4_de09",
    "muffin",
    "yandexstation_hdmi_yandexTv",
    "yandexstation_2_rev1_hdmi_yandexTv",
    "yandexstation_2_rev2_hdmi_yandexTv",
    "yandexstation_2_rev3_hdmi_yandexTv",
    "yandexstation_2_rev4_hdmi_yandexTv",
    "yandexstation_2_rev5_hdmi_yandexTv",
];

/// The model of the speaker this runs on, if its name is known.
pub fn model() -> Option<&'static str> {
    if Path::new("/sys/class/leds/micro:red:ring1").exists() {
        return Some("yandexmicro");
    }
    named_in(&std::fs::read("/proc/device-tree/compatible").ok()?)
}

/// The model named in a device tree's `compatible`: NUL-separated strings,
/// the most specific first, like `yandex,cucumber-dvt2`.
fn named_in(compatible: &[u8]) -> Option<&'static str> {
    compatible.split(|b| *b == 0).find_map(|entry| {
        let entry = String::from_utf8_lossy(entry).to_ascii_lowercase();
        // `yandexstation_2` is not a `yandexstation`: the name must end there.
        let named = |name: &str| {
            entry.match_indices(name).any(|(at, _)| {
                !entry[at + name.len()..]
                    .starts_with(|c: char| c == '_' || c.is_ascii_alphanumeric())
            })
        };
        if named("station-micro") {
            return Some("yandexmicro");
        }
        MODELS
            .into_iter()
            .filter(|m| named(&m.to_ascii_lowercase()))
            .max_by_key(|m| m.len())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn models_are_told_by_the_compatible_string() {
        assert_eq!(
            named_in(b"yandex,cucumber-dvt2\0yandex,cucumber\0amlogic, a5\0"),
            Some("cucumber")
        );
        assert_eq!(
            named_in(b"amlogic,station-micro\0amlogic, axg\0"),
            Some("yandexmicro")
        );
        for model in MODELS {
            let compatible = format!("yandex,{model}\0amlogic, axg\0");
            assert_eq!(named_in(compatible.as_bytes()), Some(model));
        }
        assert_eq!(named_in(b"yandex,yandexstation_2\0"), None);
        assert_eq!(named_in(b"amlogic, axg\0"), None);
        assert_eq!(named_in(b""), None);
    }
}
