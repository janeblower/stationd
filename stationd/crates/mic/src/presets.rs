//! The calibrations of the stock library, `libyandex_evil.so`, for all 63
//! speakers it knows.

use stationd_core::MIC_RATE;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Preset {
    /// The models with this calibration.
    pub names: &'static [&'static str],
    pub mics: usize,
    pub rate: u32,
    pub hpf_hz: f32,
    pub gain: f32,
    /// The canceller learns only while a reference is louder.
    pub feedback_threshold: f32,
    /// The channels after the microphones, by the reference each is summed
    /// into; -1 is a silent one.
    pub speakers: &'static [i8],
    /// The library's RC high-pass on the microphones and the references, and
    /// its postfilter window; otherwise Butterworth on the microphones and a sine.
    pub library_dsp: bool,
    /// `useNewKalman`: the expected error counts as noise of the observation.
    pub new_kalman: bool,
    /// When `Some(idx)`, uses `HealthiestMicChooser` starting at microphone
    /// `idx` instead of averaging all microphones (avoids off-axis comb filter).
    pub default_omni_mic: Option<usize>,
    /// Static acoustic/loopback alignment shift in 16 kHz samples (`hwStaticShift`):
    /// delays speaker references relative to the microphone before AEC.
    pub hw_static_shift: usize,
    /// Uses 16th-order Chebyshev Type I (`0.1 dB` ripple) anti-aliasing IIR
    /// decimation matching `libyandex_evil.so`.
    pub chebyshev_decimate: bool,
}

impl Preset {
    pub fn named(name: &str) -> Option<&'static Self> {
        PRESETS
            .iter()
            .find(|p| p.names.iter().any(|n| n.eq_ignore_ascii_case(name)))
    }

    /// For a speaker nobody described: Station Midi's.
    pub fn fallback() -> &'static Self {
        &PRESETS[0]
    }

    #[cfg(test)]
    pub fn all() -> &'static [Self] {
        PRESETS
    }

    /// Of an interleaved input frame: the microphones, then the speakers.
    pub fn channels(&self) -> usize {
        self.mics + self.speakers.len()
    }

    /// How many times the input is faster than the output: 1, 3 or 6.
    pub fn factor(&self) -> usize {
        (self.rate / MIC_RATE) as usize
    }

    pub fn refs(&self) -> usize {
        self.speakers.iter().max().map_or(0, |id| *id as usize + 1)
    }
}

const fn row(
    names: &'static [&'static str],
    mics: usize,
    rate: u32,
    hpf_hz: f32,
    gain: f32,
    feedback_threshold: f32,
    speakers: &'static [i8],
) -> Preset {
    Preset {
        names,
        mics,
        rate,
        hpf_hz,
        gain,
        feedback_threshold,
        speakers,
        library_dsp: true,
        new_kalman: true,
        default_omni_mic: None,
        hw_static_shift: 0,
        chebyshev_decimate: false,
    }
}

#[rustfmt::skip]
const PRESETS: &[Preset] = &[
    // names, microphones, rate, high-pass, gain, threshold, speakers
    Preset { library_dsp: false, new_kalman: false, ..row(&["cucumber"], 4, 96_000, 200.0, 50.0, 0.0, &[-1, 0, 0, 1]) },
    row(&["yandexstation", "yandexstation_hdmi_yandexTv"],
        7, 16_000, 198.0, 50.0, 1e-4, &[0, 0, 1, 2, 3]),
    row(&[
            "yandexstation_2_rev1", "yandexstation_2_rev2", "yandexstation_2_rev3",
            "yandexstation_2_rev4", "yandexstation_2_rev5",
            "yandexstation_2_rev1_hdmi_yandexTv", "yandexstation_2_rev2_hdmi_yandexTv",
            "yandexstation_2_rev3_hdmi_yandexTv", "yandexstation_2_rev4_hdmi_yandexTv",
            "yandexstation_2_rev5_hdmi_yandexTv",
        ],
        7, 48_000, 192.0, 30.0, 1e-4, &[0, 0, 1, 2, 3, 4]),
    row(&["yandexstation_2_16kHz"], 7, 16_000, 192.0, 30.0, 1e-4, &[0, 0, 1, 2, 3, 4]),
    row(&["nebula"], 5, 48_000, 202.0, 30.0, 1.75989e-4, &[0, 0, 1, 1, 2, 2, 0, 1, 3, 4]),
    Preset { new_kalman: false, ..row(&["yandexmini"], 4, 48_000, 200.0, 50.0, 1e-4, &[0, 0]) },
    row(&["yandexmini_2", "blackthorn"],
        4, 48_000, 196.0, 1.0, 1e-4, &[0, 0]),
    Preset {
        default_omni_mic: Some(3),
        hw_static_shift: 94,
        chebyshev_decimate: true,
        ..row(&["yandexmicro"], 4, 48_000, 196.0, 1.0, 1e-4, &[0, 0])
    },
    row(&["yandexmidi"], 4, 48_000, 204.0, 50.0, 1.96373e-4, &[0, 1]),
    row(&["chiron"], 8, 48_000, 193.0, 31.622_8, 1.98455e-4, &[0, 0, 1]),
    row(&["orion"], 3, 96_000, 202.0, 50.0, 1e-4, &[0, 1, 2, 0, 1]),
    row(&[
            "magritte_rev1_43in", "magritte_rev1_50in", "magritte_rev2_43in",
            "magritte_rev2_50in",
        ],
        4, 48_000, 193.0, 30.0, 6.67711e-5, &[0, 1, 0, 1]),
    row(&[
            "magritte_rev1_55in", "magritte_rev1_65in", "magritte_rev2_55in",
            "magritte_rev2_65in",
        ],
        4, 48_000, 146.0, 30.0, 8.93943e-5, &[0, 1, 0, 1]),
    row(&["malevich_55in", "malevich_65in", "malevich_75in"],
        4, 48_000, 188.0, 30.0, 1.14822e-4, &[0, 0, 1]),
    row(&["levitan_55in", "levitan_65in"],
        4, 48_000, 188.0, 30.0, 1.14822e-4, &[0, 1, 0, 1]),
    row(&["monet_43in", "monet_50in"], 4, 48_000, 193.0, 30.0, 1e-4, &[0, 1]),
    row(&[
            "monet_55in", "monet_65in", "monet_garibaldi_55in", "monet_garibaldi_65in",
            "shishkin_55in", "shishkin_65in",
        ],
        4, 48_000, 146.0, 30.0, 1e-4, &[0, 1]),
    row(&[
            "monet_garibaldi_43in", "monet_garibaldi_50in", "shishkin_43in", "shishkin_50in",
        ],
        4, 48_000, 123.0, 30.0, 1.98102e-4, &[0, 1]),
    row(&["bergamot", "pickle"], 3, 48_000, 178.0, 50.0, 1e-4, &[0]),
    row(&[
            "plum", "plum_L05050F-007-6", "plum_LY24092502-2", "plum_FD50-22F0305",
        ],
        2, 48_000, 167.0, 50.0, 1.063e-4, &[0]),
    row(&["potato"], 3, 48_000, 193.0, 31.622_8, 1e-4, &[0, 1, 1]),
    row(&["mango"], 3, 16_000, 196.0, 30.0, 1e-7, &[0, 0]),
    row(&["repa"], 2, 16_000, 196.0, 30.0, 1e-7, &[0]),
    row(&["brukva"], 2, 16_000, 196.0, 30.0, 1e-7, &[0, 0]),
    row(&["starling"], 3, 48_000, 193.0, 30.0, 6.12683e-5, &[0]),
    row(&["yas_aurus"], 4, 16_000, 100.0, 50.0, 1e-4, &[0, 1, 2, 3, 4, 5]),
    row(&["yas_electro_umo8"], 4, 16_000, 100.0, 50.0, 1e-4, &[0, 1, -1, 2, -1, 3, 4, 5]),
    row(&["yas_gac_electro"], 2, 16_000, 167.0, 50.0, 1e-4, &[0, 0, 1, 2, 3, 3]),
    row(&["yas_gwm_cux4_de09"], 6, 16_000, 100.0, 50.0, 1e-4, &[0, 1, 2, 3, 4, 5]),
    row(&["muffin"], 2, 48_000, 196.0, 1.0, 1e-7, &[0, 0]),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_model_has_one_valid_preset() {
        let names: Vec<_> = PRESETS.iter().flat_map(|p| p.names).collect();
        assert_eq!(names.len(), 63);
        for name in names {
            let found = PRESETS.iter().filter(|p| p.names.contains(name));
            assert_eq!(found.count(), 1, "{name}");
        }
        for p in PRESETS {
            assert!((2..=8).contains(&p.mics) && p.refs() >= 1, "{p:?}");
            assert!(matches!(p.rate, 16_000 | 48_000 | 96_000), "{p:?}");
        }
        assert_eq!(Preset::fallback().names, ["cucumber"]);
        assert_eq!(Preset::named("Plum_LY24092502-2").unwrap().mics, 2);
        assert_eq!(Preset::named("station"), None);
    }
}
