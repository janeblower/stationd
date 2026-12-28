//! All 63 device VQE presets extracted from stock `libyandex_evil.so`.
//!
//! Each entry carries the exact hardware capture geometry, speaker feedback
//! grouping (`speakerDescr`), 4th-order high-pass cutoff, echo canceller
//! adaptation switches, omni output gain, and call-mode AGC/limiter parameters.

use super::OUT_RATE;
use crate::journal::log;

/// One speaker loopback channel from `speakerDescr`.
///
/// Channels with `feedback_id < 0` are silent/unused (e.g. channel 4 on
/// `cucumber`). Channels sharing the same non-negative `feedback_id` are
/// summed with their `weight` into one AEC reference stream.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpeakerChannel {
    pub feedback_id: i8,
    pub weight: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputChannel {
    /// `AUDIO_INPUT_CHANNEL_TYPE_VQE_OMNI` (`ch_type = 6`, `vqe_0`, 0 dB).
    Vqe0,
    /// `AUDIO_INPUT_CHANNEL_TYPE_VQE_OMNI_WITH_GAIN` (`ch_type = 9`, `vqe_gain`,
    /// applies `preset.omni_gain`).
    VqeGain,
}

impl OutputChannel {
    pub fn parse(name: &str) -> Option<Self> {
        match name.to_ascii_lowercase().as_str() {
            "vqe_0" | "omni" | "0db" => Some(Self::Vqe0),
            "vqe_gain" | "gain" => Some(Self::VqeGain),
            _ => None,
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Vqe0 => "vqe_0",
            Self::VqeGain => "vqe_gain",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AecPreset {
    pub use_new_kalman: bool,
    pub feedback_threshold: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AgcPreset {
    pub pre_amplify_gain: f32,
    pub target_rms_db: f32,
    pub min_gain_db: f32,
    pub max_gain_db: f32,
    pub attack_frames: usize,
    pub release_frames: usize,
    pub noise_init_db: f32,
    pub noise_alpha_attack: f32,
    pub noise_alpha_release: f32,
    pub noise_db_min: f32,
    pub noise_db_max: f32,
    pub speech_margin_db: f32,
    pub limiter_enabled: bool,
    pub limiter_threshold: f32,
    pub limiter_attack_frames: usize,
    pub limiter_release_frames: usize,
    pub hard_clip: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Preset {
    pub name: &'static str,
    pub mics: usize,
    pub speakers: &'static [SpeakerChannel],
    pub in_rate: u32,
    pub hpf_hz: f32,
    pub hpf_order: u8,
    pub default_omni_mic: usize,
    pub omni_gain: f32,
    pub default_output: OutputChannel,
    /// The library's RC high-pass on the microphones and the references, and
    /// its postfilter window; otherwise Butterworth on the microphones and a sine.
    pub library_dsp: bool,
    pub aec: AecPreset,
    pub call_agc: AgcPreset,
}

impl Preset {
    /// Total interleaved input channels (`mics + speakers.len()`).
    pub const fn channels(&self) -> usize {
        self.mics + self.speakers.len()
    }

    /// Integer decimation factor from `in_rate` to `OUT_RATE` (1, 3, or 6).
    pub const fn factor(&self) -> usize {
        (self.in_rate / OUT_RATE) as usize
    }

    /// Kaiser-windowed sinc FIR length for the decimation factor.
    pub const fn fir_taps(&self) -> usize {
        match self.factor() {
            1 => 1,
            3 => 109,
            _ => 217,
        }
    }

    /// Number of distinct active AEC reference groups (`feedback_id >= 0`).
    pub fn ref_count(&self) -> usize {
        let mut max_id: i8 = -1;
        for s in self.speakers {
            if s.feedback_id > max_id {
                max_id = s.feedback_id;
            }
        }
        (max_id + 1).max(0) as usize
    }

    /// Output gain multiplier for `channel`.
    pub const fn gain_for(&self, channel: OutputChannel) -> f32 {
        match channel {
            OutputChannel::Vqe0 => 1.0,
            OutputChannel::VqeGain => self.omni_gain,
        }
    }

    /// All 63 built-in presets.
    pub const fn all() -> &'static [Self] {
        PRESETS
    }

    /// Looks up a preset by exact stock name (case-insensitive) or common short alias.
    pub fn by_name(name: &str) -> Option<&'static Self> {
        let lower = name.to_ascii_lowercase();
        let canonical = match lower.as_str() {
            "midi" => "cucumber",
            "micro" | "lite" => "yandexmicro",
            "mini" => "yandexmini",
            "mini2" => "yandexmini_2",
            "max" => "yandexstation_2_rev5",
            "duo" => "chiron",
            "lite2" => "plum",
            "street" => "bergamot",
            _ => lower.as_str(),
        };
        PRESETS
            .iter()
            .find(|p| p.name.eq_ignore_ascii_case(canonical))
    }

    /// The preset named in a device tree's `compatible`: NUL-separated strings,
    /// the most specific first, like `yandex,cucumber-dvt2`.
    fn from_compatible(compatible: &[u8]) -> Option<&'static Self> {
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
                return Some(&YANDEXMICRO_PRESET);
            }
            PRESETS
                .iter()
                .filter(|p| named(&p.name.to_ascii_lowercase()))
                .max_by_key(|p| p.name.len())
        })
    }

    /// Detects the active speaker hardware preset, defaulting to `cucumber`.
    pub fn detect() -> &'static Self {
        if std::path::Path::new("/sys/class/leds/micro:red:ring1").exists() {
            return &YANDEXMICRO_PRESET;
        }
        let compatible = std::fs::read("/proc/device-tree/compatible").unwrap_or_default();
        Self::from_compatible(&compatible).unwrap_or_else(|| {
            log(format_args!(
                "capture: unknown model {:?}, running as cucumber; choose a preset with -P",
                String::from_utf8_lossy(&compatible)
            ));
            &CUCUMBER_PRESET
        })
    }

    /// Best-effort preset inference from a raw capture WAV's `(channels, rate)`.
    pub fn from_wav(channels: u16, rate: u32) -> Option<&'static Self> {
        let ch = usize::from(channels);
        match (ch, rate) {
            (8, 96_000) => Self::by_name("cucumber"),
            (6, 48_000) => Self::by_name("yandexmicro"),
            (13, 48_000) => Self::by_name("yandexstation_2_rev5"),
            (13, 16_000) => Self::by_name("yandexstation_2_16kHz"),
            (12, 16_000) => Self::by_name("yandexstation"),
            (11, 48_000) => Self::by_name("chiron"),
            (4, 48_000) => Self::by_name("bergamot"),
            (3, 48_000) => Self::by_name("plum"),
            _ => PRESETS
                .iter()
                .find(|p| p.channels() == ch && p.in_rate == rate),
        }
    }
}

pub const CUCUMBER_PRESET: Preset = PRESETS[14];
pub const YANDEXMICRO_PRESET: Preset = PRESETS[10];

pub const PRESETS: &[Preset] = &[
    // [0] yandexstation
    Preset {
        name: "yandexstation",
        mics: 7,
        speakers: &[
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 1,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 2,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 3,
                weight: 1.0,
            },
        ],
        in_rate: 16000,
        hpf_hz: 198.0,
        hpf_order: 4,
        default_omni_mic: 6,
        omni_gain: 50.0,
        default_output: OutputChannel::VqeGain,
        library_dsp: true,
        aec: AecPreset {
            use_new_kalman: true,
            feedback_threshold: 0.0001,
        },
        call_agc: AgcPreset {
            pre_amplify_gain: 50.0,
            target_rms_db: -18.0,
            min_gain_db: -12.0,
            max_gain_db: 50.0,
            attack_frames: 1600,
            release_frames: 24000,
            noise_init_db: -72.0,
            noise_alpha_attack: 0.05,
            noise_alpha_release: 0.005,
            noise_db_min: -90.0,
            noise_db_max: -50.0,
            speech_margin_db: 6.0,
            limiter_enabled: false,
            limiter_threshold: 0.89,
            limiter_attack_frames: 80,
            limiter_release_frames: 1600,
            hard_clip: false,
        },
    },
    // [1] yandexstation_2_rev1
    Preset {
        name: "yandexstation_2_rev1",
        mics: 7,
        speakers: &[
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 1,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 2,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 3,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 4,
                weight: 1.0,
            },
        ],
        in_rate: 48000,
        hpf_hz: 192.0,
        hpf_order: 4,
        default_omni_mic: 6,
        omni_gain: 30.0,
        default_output: OutputChannel::VqeGain,
        library_dsp: true,
        aec: AecPreset {
            use_new_kalman: true,
            feedback_threshold: 0.0001,
        },
        call_agc: AgcPreset {
            pre_amplify_gain: 72.0,
            target_rms_db: -18.0,
            min_gain_db: -12.0,
            max_gain_db: 10.0,
            attack_frames: 1600,
            release_frames: 24000,
            noise_init_db: -60.0,
            noise_alpha_attack: 0.01,
            noise_alpha_release: 0.001,
            noise_db_min: -72.0,
            noise_db_max: -50.0,
            speech_margin_db: 6.0,
            limiter_enabled: true,
            limiter_threshold: 0.89,
            limiter_attack_frames: 80,
            limiter_release_frames: 1600,
            hard_clip: true,
        },
    },
    // [2] yandexstation_2_rev2
    Preset {
        name: "yandexstation_2_rev2",
        mics: 7,
        speakers: &[
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 1,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 2,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 3,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 4,
                weight: 1.0,
            },
        ],
        in_rate: 48000,
        hpf_hz: 192.0,
        hpf_order: 4,
        default_omni_mic: 6,
        omni_gain: 30.0,
        default_output: OutputChannel::VqeGain,
        library_dsp: true,
        aec: AecPreset {
            use_new_kalman: true,
            feedback_threshold: 0.0001,
        },
        call_agc: AgcPreset {
            pre_amplify_gain: 72.0,
            target_rms_db: -18.0,
            min_gain_db: -12.0,
            max_gain_db: 10.0,
            attack_frames: 1600,
            release_frames: 24000,
            noise_init_db: -60.0,
            noise_alpha_attack: 0.01,
            noise_alpha_release: 0.001,
            noise_db_min: -72.0,
            noise_db_max: -50.0,
            speech_margin_db: 6.0,
            limiter_enabled: true,
            limiter_threshold: 0.89,
            limiter_attack_frames: 80,
            limiter_release_frames: 1600,
            hard_clip: true,
        },
    },
    // [3] yandexstation_2_rev3
    Preset {
        name: "yandexstation_2_rev3",
        mics: 7,
        speakers: &[
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 1,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 2,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 3,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 4,
                weight: 1.0,
            },
        ],
        in_rate: 48000,
        hpf_hz: 192.0,
        hpf_order: 4,
        default_omni_mic: 6,
        omni_gain: 30.0,
        default_output: OutputChannel::VqeGain,
        library_dsp: true,
        aec: AecPreset {
            use_new_kalman: true,
            feedback_threshold: 0.0001,
        },
        call_agc: AgcPreset {
            pre_amplify_gain: 72.0,
            target_rms_db: -18.0,
            min_gain_db: -12.0,
            max_gain_db: 10.0,
            attack_frames: 1600,
            release_frames: 24000,
            noise_init_db: -60.0,
            noise_alpha_attack: 0.01,
            noise_alpha_release: 0.001,
            noise_db_min: -72.0,
            noise_db_max: -50.0,
            speech_margin_db: 6.0,
            limiter_enabled: true,
            limiter_threshold: 0.89,
            limiter_attack_frames: 80,
            limiter_release_frames: 1600,
            hard_clip: true,
        },
    },
    // [4] yandexstation_2_rev4
    Preset {
        name: "yandexstation_2_rev4",
        mics: 7,
        speakers: &[
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 1,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 2,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 3,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 4,
                weight: 1.0,
            },
        ],
        in_rate: 48000,
        hpf_hz: 192.0,
        hpf_order: 4,
        default_omni_mic: 6,
        omni_gain: 30.0,
        default_output: OutputChannel::VqeGain,
        library_dsp: true,
        aec: AecPreset {
            use_new_kalman: true,
            feedback_threshold: 0.0001,
        },
        call_agc: AgcPreset {
            pre_amplify_gain: 72.0,
            target_rms_db: -18.0,
            min_gain_db: -12.0,
            max_gain_db: 10.0,
            attack_frames: 1600,
            release_frames: 24000,
            noise_init_db: -60.0,
            noise_alpha_attack: 0.01,
            noise_alpha_release: 0.001,
            noise_db_min: -72.0,
            noise_db_max: -50.0,
            speech_margin_db: 6.0,
            limiter_enabled: true,
            limiter_threshold: 0.89,
            limiter_attack_frames: 80,
            limiter_release_frames: 1600,
            hard_clip: true,
        },
    },
    // [5] yandexstation_2_rev5
    Preset {
        name: "yandexstation_2_rev5",
        mics: 7,
        speakers: &[
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 1,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 2,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 3,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 4,
                weight: 1.0,
            },
        ],
        in_rate: 48000,
        hpf_hz: 192.0,
        hpf_order: 4,
        default_omni_mic: 6,
        omni_gain: 30.0,
        default_output: OutputChannel::VqeGain,
        library_dsp: true,
        aec: AecPreset {
            use_new_kalman: true,
            feedback_threshold: 0.0001,
        },
        call_agc: AgcPreset {
            pre_amplify_gain: 72.0,
            target_rms_db: -18.0,
            min_gain_db: -12.0,
            max_gain_db: 10.0,
            attack_frames: 1600,
            release_frames: 24000,
            noise_init_db: -60.0,
            noise_alpha_attack: 0.01,
            noise_alpha_release: 0.001,
            noise_db_min: -72.0,
            noise_db_max: -50.0,
            speech_margin_db: 6.0,
            limiter_enabled: true,
            limiter_threshold: 0.89,
            limiter_attack_frames: 80,
            limiter_release_frames: 1600,
            hard_clip: true,
        },
    },
    // [6] yandexstation_2_16kHz
    Preset {
        name: "yandexstation_2_16kHz",
        mics: 7,
        speakers: &[
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 1,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 2,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 3,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 4,
                weight: 1.0,
            },
        ],
        in_rate: 16000,
        hpf_hz: 192.0,
        hpf_order: 4,
        default_omni_mic: 6,
        omni_gain: 30.0,
        default_output: OutputChannel::VqeGain,
        library_dsp: true,
        aec: AecPreset {
            use_new_kalman: true,
            feedback_threshold: 0.0001,
        },
        call_agc: AgcPreset {
            pre_amplify_gain: 72.0,
            target_rms_db: -18.0,
            min_gain_db: -12.0,
            max_gain_db: 10.0,
            attack_frames: 1600,
            release_frames: 24000,
            noise_init_db: -60.0,
            noise_alpha_attack: 0.01,
            noise_alpha_release: 0.001,
            noise_db_min: -72.0,
            noise_db_max: -50.0,
            speech_margin_db: 6.0,
            limiter_enabled: true,
            limiter_threshold: 0.89,
            limiter_attack_frames: 80,
            limiter_release_frames: 1600,
            hard_clip: true,
        },
    },
    // [7] nebula
    Preset {
        name: "nebula",
        mics: 5,
        speakers: &[
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 1,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 1,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 2,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 2,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 1,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 3,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 4,
                weight: 1.0,
            },
        ],
        in_rate: 48000,
        hpf_hz: 202.0,
        hpf_order: 4,
        default_omni_mic: 1,
        omni_gain: 30.0,
        default_output: OutputChannel::VqeGain,
        library_dsp: true,
        aec: AecPreset {
            use_new_kalman: true,
            feedback_threshold: 0.000175989,
        },
        call_agc: AgcPreset {
            pre_amplify_gain: 50.0,
            target_rms_db: -18.0,
            min_gain_db: -12.0,
            max_gain_db: 50.0,
            attack_frames: 1600,
            release_frames: 24000,
            noise_init_db: -72.0,
            noise_alpha_attack: 0.05,
            noise_alpha_release: 0.005,
            noise_db_min: -90.0,
            noise_db_max: -50.0,
            speech_margin_db: 6.0,
            limiter_enabled: false,
            limiter_threshold: 0.89,
            limiter_attack_frames: 80,
            limiter_release_frames: 1600,
            hard_clip: false,
        },
    },
    // [8] yandexmini
    Preset {
        name: "yandexmini",
        mics: 4,
        speakers: &[
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
        ],
        in_rate: 48000,
        hpf_hz: 200.0,
        hpf_order: 4,
        default_omni_mic: 3,
        omni_gain: 50.0,
        default_output: OutputChannel::VqeGain,
        library_dsp: true,
        aec: AecPreset {
            use_new_kalman: false,
            feedback_threshold: 0.0001,
        },
        call_agc: AgcPreset {
            pre_amplify_gain: 50.0,
            target_rms_db: -18.0,
            min_gain_db: -12.0,
            max_gain_db: 50.0,
            attack_frames: 1600,
            release_frames: 24000,
            noise_init_db: -72.0,
            noise_alpha_attack: 0.05,
            noise_alpha_release: 0.005,
            noise_db_min: -90.0,
            noise_db_max: -50.0,
            speech_margin_db: 6.0,
            limiter_enabled: false,
            limiter_threshold: 0.89,
            limiter_attack_frames: 80,
            limiter_release_frames: 1600,
            hard_clip: false,
        },
    },
    // [9] yandexmini_2
    Preset {
        name: "yandexmini_2",
        mics: 4,
        speakers: &[
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
        ],
        in_rate: 48000,
        hpf_hz: 196.0,
        hpf_order: 4,
        default_omni_mic: 3,
        omni_gain: 50.0,
        default_output: OutputChannel::Vqe0,
        library_dsp: true,
        aec: AecPreset {
            use_new_kalman: true,
            feedback_threshold: 0.0001,
        },
        call_agc: AgcPreset {
            pre_amplify_gain: 72.0,
            target_rms_db: -18.0,
            min_gain_db: -12.0,
            max_gain_db: 10.0,
            attack_frames: 1600,
            release_frames: 24000,
            noise_init_db: -60.0,
            noise_alpha_attack: 0.01,
            noise_alpha_release: 0.001,
            noise_db_min: -72.0,
            noise_db_max: -50.0,
            speech_margin_db: 6.0,
            limiter_enabled: true,
            limiter_threshold: 0.89,
            limiter_attack_frames: 80,
            limiter_release_frames: 1600,
            hard_clip: true,
        },
    },
    // [10] yandexmicro
    Preset {
        name: "yandexmicro",
        mics: 4,
        speakers: &[
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
        ],
        in_rate: 48000,
        hpf_hz: 196.0,
        hpf_order: 4,
        default_omni_mic: 3,
        omni_gain: 50.0,
        default_output: OutputChannel::Vqe0,
        library_dsp: true,
        aec: AecPreset {
            use_new_kalman: true,
            feedback_threshold: 0.0001,
        },
        call_agc: AgcPreset {
            pre_amplify_gain: 72.0,
            target_rms_db: -18.0,
            min_gain_db: -12.0,
            max_gain_db: 10.0,
            attack_frames: 1600,
            release_frames: 24000,
            noise_init_db: -60.0,
            noise_alpha_attack: 0.01,
            noise_alpha_release: 0.001,
            noise_db_min: -72.0,
            noise_db_max: -50.0,
            speech_margin_db: 6.0,
            limiter_enabled: true,
            limiter_threshold: 0.89,
            limiter_attack_frames: 80,
            limiter_release_frames: 1600,
            hard_clip: true,
        },
    },
    // [11] blackthorn
    Preset {
        name: "blackthorn",
        mics: 4,
        speakers: &[
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
        ],
        in_rate: 48000,
        hpf_hz: 196.0,
        hpf_order: 4,
        default_omni_mic: 3,
        omni_gain: 50.0,
        default_output: OutputChannel::Vqe0,
        library_dsp: true,
        aec: AecPreset {
            use_new_kalman: true,
            feedback_threshold: 0.0001,
        },
        call_agc: AgcPreset {
            pre_amplify_gain: 50.0,
            target_rms_db: -18.0,
            min_gain_db: -12.0,
            max_gain_db: 50.0,
            attack_frames: 1600,
            release_frames: 24000,
            noise_init_db: -72.0,
            noise_alpha_attack: 0.05,
            noise_alpha_release: 0.005,
            noise_db_min: -90.0,
            noise_db_max: -50.0,
            speech_margin_db: 6.0,
            limiter_enabled: false,
            limiter_threshold: 0.89,
            limiter_attack_frames: 80,
            limiter_release_frames: 1600,
            hard_clip: false,
        },
    },
    // [12] yandexmidi
    Preset {
        name: "yandexmidi",
        mics: 4,
        speakers: &[
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 1,
                weight: 1.0,
            },
        ],
        in_rate: 48000,
        hpf_hz: 204.0,
        hpf_order: 4,
        default_omni_mic: 3,
        omni_gain: 50.0,
        default_output: OutputChannel::VqeGain,
        library_dsp: true,
        aec: AecPreset {
            use_new_kalman: true,
            feedback_threshold: 0.000196373,
        },
        call_agc: AgcPreset {
            pre_amplify_gain: 72.0,
            target_rms_db: -18.0,
            min_gain_db: -12.0,
            max_gain_db: 10.0,
            attack_frames: 1600,
            release_frames: 24000,
            noise_init_db: -60.0,
            noise_alpha_attack: 0.01,
            noise_alpha_release: 0.001,
            noise_db_min: -72.0,
            noise_db_max: -50.0,
            speech_margin_db: 6.0,
            limiter_enabled: true,
            limiter_threshold: 0.89,
            limiter_attack_frames: 80,
            limiter_release_frames: 1600,
            hard_clip: true,
        },
    },
    // [13] chiron
    Preset {
        name: "chiron",
        mics: 8,
        speakers: &[
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 1,
                weight: 1.0,
            },
        ],
        in_rate: 48000,
        hpf_hz: 193.0,
        hpf_order: 4,
        default_omni_mic: 1,
        omni_gain: 31.6228,
        default_output: OutputChannel::VqeGain,
        library_dsp: true,
        aec: AecPreset {
            use_new_kalman: true,
            feedback_threshold: 0.000198455,
        },
        call_agc: AgcPreset {
            pre_amplify_gain: 50.0,
            target_rms_db: -18.0,
            min_gain_db: -12.0,
            max_gain_db: 50.0,
            attack_frames: 1600,
            release_frames: 24000,
            noise_init_db: -72.0,
            noise_alpha_attack: 0.05,
            noise_alpha_release: 0.005,
            noise_db_min: -90.0,
            noise_db_max: -50.0,
            speech_margin_db: 6.0,
            limiter_enabled: false,
            limiter_threshold: 0.89,
            limiter_attack_frames: 80,
            limiter_release_frames: 1600,
            hard_clip: false,
        },
    },
    // [14] cucumber
    // Unlike the library's (202 Hz, new Kalman, threshold 0.000102): the chain
    // was tuned and compared on recordings from a Midi with these.
    Preset {
        name: "cucumber",
        mics: 4,
        speakers: &[
            SpeakerChannel {
                feedback_id: -1,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 1,
                weight: 1.0,
            },
        ],
        in_rate: 96000,
        hpf_hz: 200.0,
        hpf_order: 4,
        default_omni_mic: 3,
        omni_gain: 50.0,
        default_output: OutputChannel::VqeGain,
        library_dsp: false,
        aec: AecPreset {
            use_new_kalman: false,
            feedback_threshold: 0.0,
        },
        call_agc: AgcPreset {
            pre_amplify_gain: 72.0,
            target_rms_db: -18.0,
            min_gain_db: -12.0,
            max_gain_db: 10.0,
            attack_frames: 1600,
            release_frames: 24000,
            noise_init_db: -60.0,
            noise_alpha_attack: 0.01,
            noise_alpha_release: 0.001,
            noise_db_min: -72.0,
            noise_db_max: -50.0,
            speech_margin_db: 6.0,
            limiter_enabled: true,
            limiter_threshold: 0.89,
            limiter_attack_frames: 80,
            limiter_release_frames: 1600,
            hard_clip: true,
        },
    },
    // [15] orion
    Preset {
        name: "orion",
        mics: 3,
        speakers: &[
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 1,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 2,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 1,
                weight: 1.0,
            },
        ],
        in_rate: 96000,
        hpf_hz: 202.0,
        hpf_order: 4,
        default_omni_mic: 0,
        omni_gain: 50.0,
        default_output: OutputChannel::VqeGain,
        library_dsp: true,
        aec: AecPreset {
            use_new_kalman: true,
            feedback_threshold: 0.0001,
        },
        call_agc: AgcPreset {
            pre_amplify_gain: 72.0,
            target_rms_db: -18.0,
            min_gain_db: -12.0,
            max_gain_db: 10.0,
            attack_frames: 1600,
            release_frames: 24000,
            noise_init_db: -60.0,
            noise_alpha_attack: 0.01,
            noise_alpha_release: 0.001,
            noise_db_min: -72.0,
            noise_db_max: -50.0,
            speech_margin_db: 6.0,
            limiter_enabled: true,
            limiter_threshold: 0.89,
            limiter_attack_frames: 80,
            limiter_release_frames: 1600,
            hard_clip: true,
        },
    },
    // [16] magritte_rev1_43in
    Preset {
        name: "magritte_rev1_43in",
        mics: 4,
        speakers: &[
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 1,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 1,
                weight: 1.0,
            },
        ],
        in_rate: 48000,
        hpf_hz: 193.0,
        hpf_order: 4,
        default_omni_mic: 3,
        omni_gain: 30.0,
        default_output: OutputChannel::VqeGain,
        library_dsp: true,
        aec: AecPreset {
            use_new_kalman: true,
            feedback_threshold: 6.67711e-05,
        },
        call_agc: AgcPreset {
            pre_amplify_gain: 50.0,
            target_rms_db: -18.0,
            min_gain_db: -12.0,
            max_gain_db: 50.0,
            attack_frames: 1600,
            release_frames: 24000,
            noise_init_db: -72.0,
            noise_alpha_attack: 0.05,
            noise_alpha_release: 0.005,
            noise_db_min: -90.0,
            noise_db_max: -50.0,
            speech_margin_db: 6.0,
            limiter_enabled: false,
            limiter_threshold: 0.89,
            limiter_attack_frames: 80,
            limiter_release_frames: 1600,
            hard_clip: false,
        },
    },
    // [17] magritte_rev1_50in
    Preset {
        name: "magritte_rev1_50in",
        mics: 4,
        speakers: &[
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 1,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 1,
                weight: 1.0,
            },
        ],
        in_rate: 48000,
        hpf_hz: 193.0,
        hpf_order: 4,
        default_omni_mic: 3,
        omni_gain: 30.0,
        default_output: OutputChannel::VqeGain,
        library_dsp: true,
        aec: AecPreset {
            use_new_kalman: true,
            feedback_threshold: 6.67711e-05,
        },
        call_agc: AgcPreset {
            pre_amplify_gain: 50.0,
            target_rms_db: -18.0,
            min_gain_db: -12.0,
            max_gain_db: 50.0,
            attack_frames: 1600,
            release_frames: 24000,
            noise_init_db: -72.0,
            noise_alpha_attack: 0.05,
            noise_alpha_release: 0.005,
            noise_db_min: -90.0,
            noise_db_max: -50.0,
            speech_margin_db: 6.0,
            limiter_enabled: false,
            limiter_threshold: 0.89,
            limiter_attack_frames: 80,
            limiter_release_frames: 1600,
            hard_clip: false,
        },
    },
    // [18] magritte_rev1_55in
    Preset {
        name: "magritte_rev1_55in",
        mics: 4,
        speakers: &[
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 1,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 1,
                weight: 1.0,
            },
        ],
        in_rate: 48000,
        hpf_hz: 146.0,
        hpf_order: 4,
        default_omni_mic: 3,
        omni_gain: 30.0,
        default_output: OutputChannel::VqeGain,
        library_dsp: true,
        aec: AecPreset {
            use_new_kalman: true,
            feedback_threshold: 8.93943e-05,
        },
        call_agc: AgcPreset {
            pre_amplify_gain: 50.0,
            target_rms_db: -18.0,
            min_gain_db: -12.0,
            max_gain_db: 50.0,
            attack_frames: 1600,
            release_frames: 24000,
            noise_init_db: -72.0,
            noise_alpha_attack: 0.05,
            noise_alpha_release: 0.005,
            noise_db_min: -90.0,
            noise_db_max: -50.0,
            speech_margin_db: 6.0,
            limiter_enabled: false,
            limiter_threshold: 0.89,
            limiter_attack_frames: 80,
            limiter_release_frames: 1600,
            hard_clip: false,
        },
    },
    // [19] magritte_rev1_65in
    Preset {
        name: "magritte_rev1_65in",
        mics: 4,
        speakers: &[
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 1,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 1,
                weight: 1.0,
            },
        ],
        in_rate: 48000,
        hpf_hz: 146.0,
        hpf_order: 4,
        default_omni_mic: 3,
        omni_gain: 30.0,
        default_output: OutputChannel::VqeGain,
        library_dsp: true,
        aec: AecPreset {
            use_new_kalman: true,
            feedback_threshold: 8.93943e-05,
        },
        call_agc: AgcPreset {
            pre_amplify_gain: 50.0,
            target_rms_db: -18.0,
            min_gain_db: -12.0,
            max_gain_db: 50.0,
            attack_frames: 1600,
            release_frames: 24000,
            noise_init_db: -72.0,
            noise_alpha_attack: 0.05,
            noise_alpha_release: 0.005,
            noise_db_min: -90.0,
            noise_db_max: -50.0,
            speech_margin_db: 6.0,
            limiter_enabled: false,
            limiter_threshold: 0.89,
            limiter_attack_frames: 80,
            limiter_release_frames: 1600,
            hard_clip: false,
        },
    },
    // [20] magritte_rev2_43in
    Preset {
        name: "magritte_rev2_43in",
        mics: 4,
        speakers: &[
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 1,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 1,
                weight: 1.0,
            },
        ],
        in_rate: 48000,
        hpf_hz: 193.0,
        hpf_order: 4,
        default_omni_mic: 3,
        omni_gain: 30.0,
        default_output: OutputChannel::VqeGain,
        library_dsp: true,
        aec: AecPreset {
            use_new_kalman: true,
            feedback_threshold: 6.67711e-05,
        },
        call_agc: AgcPreset {
            pre_amplify_gain: 50.0,
            target_rms_db: -18.0,
            min_gain_db: -12.0,
            max_gain_db: 50.0,
            attack_frames: 1600,
            release_frames: 24000,
            noise_init_db: -72.0,
            noise_alpha_attack: 0.05,
            noise_alpha_release: 0.005,
            noise_db_min: -90.0,
            noise_db_max: -50.0,
            speech_margin_db: 6.0,
            limiter_enabled: false,
            limiter_threshold: 0.89,
            limiter_attack_frames: 80,
            limiter_release_frames: 1600,
            hard_clip: false,
        },
    },
    // [21] magritte_rev2_50in
    Preset {
        name: "magritte_rev2_50in",
        mics: 4,
        speakers: &[
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 1,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 1,
                weight: 1.0,
            },
        ],
        in_rate: 48000,
        hpf_hz: 193.0,
        hpf_order: 4,
        default_omni_mic: 3,
        omni_gain: 30.0,
        default_output: OutputChannel::VqeGain,
        library_dsp: true,
        aec: AecPreset {
            use_new_kalman: true,
            feedback_threshold: 6.67711e-05,
        },
        call_agc: AgcPreset {
            pre_amplify_gain: 50.0,
            target_rms_db: -18.0,
            min_gain_db: -12.0,
            max_gain_db: 50.0,
            attack_frames: 1600,
            release_frames: 24000,
            noise_init_db: -72.0,
            noise_alpha_attack: 0.05,
            noise_alpha_release: 0.005,
            noise_db_min: -90.0,
            noise_db_max: -50.0,
            speech_margin_db: 6.0,
            limiter_enabled: false,
            limiter_threshold: 0.89,
            limiter_attack_frames: 80,
            limiter_release_frames: 1600,
            hard_clip: false,
        },
    },
    // [22] magritte_rev2_55in
    Preset {
        name: "magritte_rev2_55in",
        mics: 4,
        speakers: &[
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 1,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 1,
                weight: 1.0,
            },
        ],
        in_rate: 48000,
        hpf_hz: 146.0,
        hpf_order: 4,
        default_omni_mic: 3,
        omni_gain: 30.0,
        default_output: OutputChannel::VqeGain,
        library_dsp: true,
        aec: AecPreset {
            use_new_kalman: true,
            feedback_threshold: 8.93943e-05,
        },
        call_agc: AgcPreset {
            pre_amplify_gain: 50.0,
            target_rms_db: -18.0,
            min_gain_db: -12.0,
            max_gain_db: 50.0,
            attack_frames: 1600,
            release_frames: 24000,
            noise_init_db: -72.0,
            noise_alpha_attack: 0.05,
            noise_alpha_release: 0.005,
            noise_db_min: -90.0,
            noise_db_max: -50.0,
            speech_margin_db: 6.0,
            limiter_enabled: false,
            limiter_threshold: 0.89,
            limiter_attack_frames: 80,
            limiter_release_frames: 1600,
            hard_clip: false,
        },
    },
    // [23] magritte_rev2_65in
    Preset {
        name: "magritte_rev2_65in",
        mics: 4,
        speakers: &[
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 1,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 1,
                weight: 1.0,
            },
        ],
        in_rate: 48000,
        hpf_hz: 146.0,
        hpf_order: 4,
        default_omni_mic: 3,
        omni_gain: 30.0,
        default_output: OutputChannel::VqeGain,
        library_dsp: true,
        aec: AecPreset {
            use_new_kalman: true,
            feedback_threshold: 8.93943e-05,
        },
        call_agc: AgcPreset {
            pre_amplify_gain: 50.0,
            target_rms_db: -18.0,
            min_gain_db: -12.0,
            max_gain_db: 50.0,
            attack_frames: 1600,
            release_frames: 24000,
            noise_init_db: -72.0,
            noise_alpha_attack: 0.05,
            noise_alpha_release: 0.005,
            noise_db_min: -90.0,
            noise_db_max: -50.0,
            speech_margin_db: 6.0,
            limiter_enabled: false,
            limiter_threshold: 0.89,
            limiter_attack_frames: 80,
            limiter_release_frames: 1600,
            hard_clip: false,
        },
    },
    // [24] malevich_55in
    Preset {
        name: "malevich_55in",
        mics: 4,
        speakers: &[
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 1,
                weight: 1.0,
            },
        ],
        in_rate: 48000,
        hpf_hz: 188.0,
        hpf_order: 4,
        default_omni_mic: 3,
        omni_gain: 30.0,
        default_output: OutputChannel::VqeGain,
        library_dsp: true,
        aec: AecPreset {
            use_new_kalman: true,
            feedback_threshold: 0.000114822,
        },
        call_agc: AgcPreset {
            pre_amplify_gain: 50.0,
            target_rms_db: -18.0,
            min_gain_db: -12.0,
            max_gain_db: 50.0,
            attack_frames: 1600,
            release_frames: 24000,
            noise_init_db: -72.0,
            noise_alpha_attack: 0.05,
            noise_alpha_release: 0.005,
            noise_db_min: -90.0,
            noise_db_max: -50.0,
            speech_margin_db: 6.0,
            limiter_enabled: false,
            limiter_threshold: 0.89,
            limiter_attack_frames: 80,
            limiter_release_frames: 1600,
            hard_clip: false,
        },
    },
    // [25] malevich_65in
    Preset {
        name: "malevich_65in",
        mics: 4,
        speakers: &[
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 1,
                weight: 1.0,
            },
        ],
        in_rate: 48000,
        hpf_hz: 188.0,
        hpf_order: 4,
        default_omni_mic: 3,
        omni_gain: 30.0,
        default_output: OutputChannel::VqeGain,
        library_dsp: true,
        aec: AecPreset {
            use_new_kalman: true,
            feedback_threshold: 0.000114822,
        },
        call_agc: AgcPreset {
            pre_amplify_gain: 50.0,
            target_rms_db: -18.0,
            min_gain_db: -12.0,
            max_gain_db: 50.0,
            attack_frames: 1600,
            release_frames: 24000,
            noise_init_db: -72.0,
            noise_alpha_attack: 0.05,
            noise_alpha_release: 0.005,
            noise_db_min: -90.0,
            noise_db_max: -50.0,
            speech_margin_db: 6.0,
            limiter_enabled: false,
            limiter_threshold: 0.89,
            limiter_attack_frames: 80,
            limiter_release_frames: 1600,
            hard_clip: false,
        },
    },
    // [26] malevich_75in
    Preset {
        name: "malevich_75in",
        mics: 4,
        speakers: &[
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 1,
                weight: 1.0,
            },
        ],
        in_rate: 48000,
        hpf_hz: 188.0,
        hpf_order: 4,
        default_omni_mic: 3,
        omni_gain: 30.0,
        default_output: OutputChannel::VqeGain,
        library_dsp: true,
        aec: AecPreset {
            use_new_kalman: true,
            feedback_threshold: 0.000114822,
        },
        call_agc: AgcPreset {
            pre_amplify_gain: 50.0,
            target_rms_db: -18.0,
            min_gain_db: -12.0,
            max_gain_db: 50.0,
            attack_frames: 1600,
            release_frames: 24000,
            noise_init_db: -72.0,
            noise_alpha_attack: 0.05,
            noise_alpha_release: 0.005,
            noise_db_min: -90.0,
            noise_db_max: -50.0,
            speech_margin_db: 6.0,
            limiter_enabled: false,
            limiter_threshold: 0.89,
            limiter_attack_frames: 80,
            limiter_release_frames: 1600,
            hard_clip: false,
        },
    },
    // [27] levitan_55in
    Preset {
        name: "levitan_55in",
        mics: 4,
        speakers: &[
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 1,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 1,
                weight: 1.0,
            },
        ],
        in_rate: 48000,
        hpf_hz: 188.0,
        hpf_order: 4,
        default_omni_mic: 2,
        omni_gain: 30.0,
        default_output: OutputChannel::VqeGain,
        library_dsp: true,
        aec: AecPreset {
            use_new_kalman: true,
            feedback_threshold: 0.000114822,
        },
        call_agc: AgcPreset {
            pre_amplify_gain: 50.0,
            target_rms_db: -18.0,
            min_gain_db: -12.0,
            max_gain_db: 50.0,
            attack_frames: 1600,
            release_frames: 24000,
            noise_init_db: -72.0,
            noise_alpha_attack: 0.05,
            noise_alpha_release: 0.005,
            noise_db_min: -90.0,
            noise_db_max: -50.0,
            speech_margin_db: 6.0,
            limiter_enabled: false,
            limiter_threshold: 0.89,
            limiter_attack_frames: 80,
            limiter_release_frames: 1600,
            hard_clip: false,
        },
    },
    // [28] levitan_65in
    Preset {
        name: "levitan_65in",
        mics: 4,
        speakers: &[
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 1,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 1,
                weight: 1.0,
            },
        ],
        in_rate: 48000,
        hpf_hz: 188.0,
        hpf_order: 4,
        default_omni_mic: 2,
        omni_gain: 30.0,
        default_output: OutputChannel::VqeGain,
        library_dsp: true,
        aec: AecPreset {
            use_new_kalman: true,
            feedback_threshold: 0.000114822,
        },
        call_agc: AgcPreset {
            pre_amplify_gain: 50.0,
            target_rms_db: -18.0,
            min_gain_db: -12.0,
            max_gain_db: 50.0,
            attack_frames: 1600,
            release_frames: 24000,
            noise_init_db: -72.0,
            noise_alpha_attack: 0.05,
            noise_alpha_release: 0.005,
            noise_db_min: -90.0,
            noise_db_max: -50.0,
            speech_margin_db: 6.0,
            limiter_enabled: false,
            limiter_threshold: 0.89,
            limiter_attack_frames: 80,
            limiter_release_frames: 1600,
            hard_clip: false,
        },
    },
    // [29] monet_43in
    Preset {
        name: "monet_43in",
        mics: 4,
        speakers: &[
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 1,
                weight: 1.0,
            },
        ],
        in_rate: 48000,
        hpf_hz: 193.0,
        hpf_order: 4,
        default_omni_mic: 3,
        omni_gain: 30.0,
        default_output: OutputChannel::VqeGain,
        library_dsp: true,
        aec: AecPreset {
            use_new_kalman: true,
            feedback_threshold: 0.0001,
        },
        call_agc: AgcPreset {
            pre_amplify_gain: 50.0,
            target_rms_db: -18.0,
            min_gain_db: -12.0,
            max_gain_db: 50.0,
            attack_frames: 1600,
            release_frames: 24000,
            noise_init_db: -72.0,
            noise_alpha_attack: 0.05,
            noise_alpha_release: 0.005,
            noise_db_min: -90.0,
            noise_db_max: -50.0,
            speech_margin_db: 6.0,
            limiter_enabled: false,
            limiter_threshold: 0.89,
            limiter_attack_frames: 80,
            limiter_release_frames: 1600,
            hard_clip: false,
        },
    },
    // [30] monet_50in
    Preset {
        name: "monet_50in",
        mics: 4,
        speakers: &[
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 1,
                weight: 1.0,
            },
        ],
        in_rate: 48000,
        hpf_hz: 193.0,
        hpf_order: 4,
        default_omni_mic: 3,
        omni_gain: 30.0,
        default_output: OutputChannel::VqeGain,
        library_dsp: true,
        aec: AecPreset {
            use_new_kalman: true,
            feedback_threshold: 0.0001,
        },
        call_agc: AgcPreset {
            pre_amplify_gain: 50.0,
            target_rms_db: -18.0,
            min_gain_db: -12.0,
            max_gain_db: 50.0,
            attack_frames: 1600,
            release_frames: 24000,
            noise_init_db: -72.0,
            noise_alpha_attack: 0.05,
            noise_alpha_release: 0.005,
            noise_db_min: -90.0,
            noise_db_max: -50.0,
            speech_margin_db: 6.0,
            limiter_enabled: false,
            limiter_threshold: 0.89,
            limiter_attack_frames: 80,
            limiter_release_frames: 1600,
            hard_clip: false,
        },
    },
    // [31] monet_55in
    Preset {
        name: "monet_55in",
        mics: 4,
        speakers: &[
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 1,
                weight: 1.0,
            },
        ],
        in_rate: 48000,
        hpf_hz: 146.0,
        hpf_order: 4,
        default_omni_mic: 3,
        omni_gain: 30.0,
        default_output: OutputChannel::VqeGain,
        library_dsp: true,
        aec: AecPreset {
            use_new_kalman: true,
            feedback_threshold: 0.0001,
        },
        call_agc: AgcPreset {
            pre_amplify_gain: 50.0,
            target_rms_db: -18.0,
            min_gain_db: -12.0,
            max_gain_db: 50.0,
            attack_frames: 1600,
            release_frames: 24000,
            noise_init_db: -72.0,
            noise_alpha_attack: 0.05,
            noise_alpha_release: 0.005,
            noise_db_min: -90.0,
            noise_db_max: -50.0,
            speech_margin_db: 6.0,
            limiter_enabled: false,
            limiter_threshold: 0.89,
            limiter_attack_frames: 80,
            limiter_release_frames: 1600,
            hard_clip: false,
        },
    },
    // [32] monet_65in
    Preset {
        name: "monet_65in",
        mics: 4,
        speakers: &[
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 1,
                weight: 1.0,
            },
        ],
        in_rate: 48000,
        hpf_hz: 146.0,
        hpf_order: 4,
        default_omni_mic: 3,
        omni_gain: 30.0,
        default_output: OutputChannel::VqeGain,
        library_dsp: true,
        aec: AecPreset {
            use_new_kalman: true,
            feedback_threshold: 0.0001,
        },
        call_agc: AgcPreset {
            pre_amplify_gain: 50.0,
            target_rms_db: -18.0,
            min_gain_db: -12.0,
            max_gain_db: 50.0,
            attack_frames: 1600,
            release_frames: 24000,
            noise_init_db: -72.0,
            noise_alpha_attack: 0.05,
            noise_alpha_release: 0.005,
            noise_db_min: -90.0,
            noise_db_max: -50.0,
            speech_margin_db: 6.0,
            limiter_enabled: false,
            limiter_threshold: 0.89,
            limiter_attack_frames: 80,
            limiter_release_frames: 1600,
            hard_clip: false,
        },
    },
    // [33] monet_garibaldi_43in
    Preset {
        name: "monet_garibaldi_43in",
        mics: 4,
        speakers: &[
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 1,
                weight: 1.0,
            },
        ],
        in_rate: 48000,
        hpf_hz: 123.0,
        hpf_order: 4,
        default_omni_mic: 3,
        omni_gain: 30.0,
        default_output: OutputChannel::VqeGain,
        library_dsp: true,
        aec: AecPreset {
            use_new_kalman: true,
            feedback_threshold: 0.000198102,
        },
        call_agc: AgcPreset {
            pre_amplify_gain: 50.0,
            target_rms_db: -18.0,
            min_gain_db: -12.0,
            max_gain_db: 50.0,
            attack_frames: 1600,
            release_frames: 24000,
            noise_init_db: -72.0,
            noise_alpha_attack: 0.05,
            noise_alpha_release: 0.005,
            noise_db_min: -90.0,
            noise_db_max: -50.0,
            speech_margin_db: 6.0,
            limiter_enabled: false,
            limiter_threshold: 0.89,
            limiter_attack_frames: 80,
            limiter_release_frames: 1600,
            hard_clip: false,
        },
    },
    // [34] monet_garibaldi_50in
    Preset {
        name: "monet_garibaldi_50in",
        mics: 4,
        speakers: &[
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 1,
                weight: 1.0,
            },
        ],
        in_rate: 48000,
        hpf_hz: 123.0,
        hpf_order: 4,
        default_omni_mic: 3,
        omni_gain: 30.0,
        default_output: OutputChannel::VqeGain,
        library_dsp: true,
        aec: AecPreset {
            use_new_kalman: true,
            feedback_threshold: 0.000198102,
        },
        call_agc: AgcPreset {
            pre_amplify_gain: 50.0,
            target_rms_db: -18.0,
            min_gain_db: -12.0,
            max_gain_db: 50.0,
            attack_frames: 1600,
            release_frames: 24000,
            noise_init_db: -72.0,
            noise_alpha_attack: 0.05,
            noise_alpha_release: 0.005,
            noise_db_min: -90.0,
            noise_db_max: -50.0,
            speech_margin_db: 6.0,
            limiter_enabled: false,
            limiter_threshold: 0.89,
            limiter_attack_frames: 80,
            limiter_release_frames: 1600,
            hard_clip: false,
        },
    },
    // [35] monet_garibaldi_55in
    Preset {
        name: "monet_garibaldi_55in",
        mics: 4,
        speakers: &[
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 1,
                weight: 1.0,
            },
        ],
        in_rate: 48000,
        hpf_hz: 146.0,
        hpf_order: 4,
        default_omni_mic: 3,
        omni_gain: 30.0,
        default_output: OutputChannel::VqeGain,
        library_dsp: true,
        aec: AecPreset {
            use_new_kalman: true,
            feedback_threshold: 0.0001,
        },
        call_agc: AgcPreset {
            pre_amplify_gain: 50.0,
            target_rms_db: -18.0,
            min_gain_db: -12.0,
            max_gain_db: 50.0,
            attack_frames: 1600,
            release_frames: 24000,
            noise_init_db: -72.0,
            noise_alpha_attack: 0.05,
            noise_alpha_release: 0.005,
            noise_db_min: -90.0,
            noise_db_max: -50.0,
            speech_margin_db: 6.0,
            limiter_enabled: false,
            limiter_threshold: 0.89,
            limiter_attack_frames: 80,
            limiter_release_frames: 1600,
            hard_clip: false,
        },
    },
    // [36] monet_garibaldi_65in
    Preset {
        name: "monet_garibaldi_65in",
        mics: 4,
        speakers: &[
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 1,
                weight: 1.0,
            },
        ],
        in_rate: 48000,
        hpf_hz: 146.0,
        hpf_order: 4,
        default_omni_mic: 3,
        omni_gain: 30.0,
        default_output: OutputChannel::VqeGain,
        library_dsp: true,
        aec: AecPreset {
            use_new_kalman: true,
            feedback_threshold: 0.0001,
        },
        call_agc: AgcPreset {
            pre_amplify_gain: 50.0,
            target_rms_db: -18.0,
            min_gain_db: -12.0,
            max_gain_db: 50.0,
            attack_frames: 1600,
            release_frames: 24000,
            noise_init_db: -72.0,
            noise_alpha_attack: 0.05,
            noise_alpha_release: 0.005,
            noise_db_min: -90.0,
            noise_db_max: -50.0,
            speech_margin_db: 6.0,
            limiter_enabled: false,
            limiter_threshold: 0.89,
            limiter_attack_frames: 80,
            limiter_release_frames: 1600,
            hard_clip: false,
        },
    },
    // [37] shishkin_43in
    Preset {
        name: "shishkin_43in",
        mics: 4,
        speakers: &[
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 1,
                weight: 1.0,
            },
        ],
        in_rate: 48000,
        hpf_hz: 123.0,
        hpf_order: 4,
        default_omni_mic: 3,
        omni_gain: 30.0,
        default_output: OutputChannel::VqeGain,
        library_dsp: true,
        aec: AecPreset {
            use_new_kalman: true,
            feedback_threshold: 0.000198102,
        },
        call_agc: AgcPreset {
            pre_amplify_gain: 50.0,
            target_rms_db: -18.0,
            min_gain_db: -12.0,
            max_gain_db: 50.0,
            attack_frames: 1600,
            release_frames: 24000,
            noise_init_db: -72.0,
            noise_alpha_attack: 0.05,
            noise_alpha_release: 0.005,
            noise_db_min: -90.0,
            noise_db_max: -50.0,
            speech_margin_db: 6.0,
            limiter_enabled: false,
            limiter_threshold: 0.89,
            limiter_attack_frames: 80,
            limiter_release_frames: 1600,
            hard_clip: false,
        },
    },
    // [38] shishkin_50in
    Preset {
        name: "shishkin_50in",
        mics: 4,
        speakers: &[
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 1,
                weight: 1.0,
            },
        ],
        in_rate: 48000,
        hpf_hz: 123.0,
        hpf_order: 4,
        default_omni_mic: 3,
        omni_gain: 30.0,
        default_output: OutputChannel::VqeGain,
        library_dsp: true,
        aec: AecPreset {
            use_new_kalman: true,
            feedback_threshold: 0.000198102,
        },
        call_agc: AgcPreset {
            pre_amplify_gain: 50.0,
            target_rms_db: -18.0,
            min_gain_db: -12.0,
            max_gain_db: 50.0,
            attack_frames: 1600,
            release_frames: 24000,
            noise_init_db: -72.0,
            noise_alpha_attack: 0.05,
            noise_alpha_release: 0.005,
            noise_db_min: -90.0,
            noise_db_max: -50.0,
            speech_margin_db: 6.0,
            limiter_enabled: false,
            limiter_threshold: 0.89,
            limiter_attack_frames: 80,
            limiter_release_frames: 1600,
            hard_clip: false,
        },
    },
    // [39] shishkin_55in
    Preset {
        name: "shishkin_55in",
        mics: 4,
        speakers: &[
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 1,
                weight: 1.0,
            },
        ],
        in_rate: 48000,
        hpf_hz: 146.0,
        hpf_order: 4,
        default_omni_mic: 3,
        omni_gain: 30.0,
        default_output: OutputChannel::VqeGain,
        library_dsp: true,
        aec: AecPreset {
            use_new_kalman: true,
            feedback_threshold: 0.0001,
        },
        call_agc: AgcPreset {
            pre_amplify_gain: 50.0,
            target_rms_db: -18.0,
            min_gain_db: -12.0,
            max_gain_db: 50.0,
            attack_frames: 1600,
            release_frames: 24000,
            noise_init_db: -72.0,
            noise_alpha_attack: 0.05,
            noise_alpha_release: 0.005,
            noise_db_min: -90.0,
            noise_db_max: -50.0,
            speech_margin_db: 6.0,
            limiter_enabled: false,
            limiter_threshold: 0.89,
            limiter_attack_frames: 80,
            limiter_release_frames: 1600,
            hard_clip: false,
        },
    },
    // [40] shishkin_65in
    Preset {
        name: "shishkin_65in",
        mics: 4,
        speakers: &[
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 1,
                weight: 1.0,
            },
        ],
        in_rate: 48000,
        hpf_hz: 146.0,
        hpf_order: 4,
        default_omni_mic: 3,
        omni_gain: 30.0,
        default_output: OutputChannel::VqeGain,
        library_dsp: true,
        aec: AecPreset {
            use_new_kalman: true,
            feedback_threshold: 0.0001,
        },
        call_agc: AgcPreset {
            pre_amplify_gain: 50.0,
            target_rms_db: -18.0,
            min_gain_db: -12.0,
            max_gain_db: 50.0,
            attack_frames: 1600,
            release_frames: 24000,
            noise_init_db: -72.0,
            noise_alpha_attack: 0.05,
            noise_alpha_release: 0.005,
            noise_db_min: -90.0,
            noise_db_max: -50.0,
            speech_margin_db: 6.0,
            limiter_enabled: false,
            limiter_threshold: 0.89,
            limiter_attack_frames: 80,
            limiter_release_frames: 1600,
            hard_clip: false,
        },
    },
    // [41] bergamot
    Preset {
        name: "bergamot",
        mics: 3,
        speakers: &[SpeakerChannel {
            feedback_id: 0,
            weight: 1.0,
        }],
        in_rate: 48000,
        hpf_hz: 178.0,
        hpf_order: 4,
        default_omni_mic: 0,
        omni_gain: 50.0,
        default_output: OutputChannel::VqeGain,
        library_dsp: true,
        aec: AecPreset {
            use_new_kalman: true,
            feedback_threshold: 0.0001,
        },
        call_agc: AgcPreset {
            pre_amplify_gain: 72.0,
            target_rms_db: -18.0,
            min_gain_db: -12.0,
            max_gain_db: 10.0,
            attack_frames: 1600,
            release_frames: 24000,
            noise_init_db: -60.0,
            noise_alpha_attack: 0.01,
            noise_alpha_release: 0.001,
            noise_db_min: -72.0,
            noise_db_max: -50.0,
            speech_margin_db: 6.0,
            limiter_enabled: true,
            limiter_threshold: 0.89,
            limiter_attack_frames: 80,
            limiter_release_frames: 1600,
            hard_clip: true,
        },
    },
    // [42] pickle
    Preset {
        name: "pickle",
        mics: 3,
        speakers: &[SpeakerChannel {
            feedback_id: 0,
            weight: 1.0,
        }],
        in_rate: 48000,
        hpf_hz: 178.0,
        hpf_order: 4,
        default_omni_mic: 0,
        omni_gain: 50.0,
        default_output: OutputChannel::VqeGain,
        library_dsp: true,
        aec: AecPreset {
            use_new_kalman: true,
            feedback_threshold: 0.0001,
        },
        call_agc: AgcPreset {
            pre_amplify_gain: 72.0,
            target_rms_db: -18.0,
            min_gain_db: -12.0,
            max_gain_db: 10.0,
            attack_frames: 1600,
            release_frames: 24000,
            noise_init_db: -60.0,
            noise_alpha_attack: 0.01,
            noise_alpha_release: 0.001,
            noise_db_min: -72.0,
            noise_db_max: -50.0,
            speech_margin_db: 6.0,
            limiter_enabled: true,
            limiter_threshold: 0.89,
            limiter_attack_frames: 80,
            limiter_release_frames: 1600,
            hard_clip: true,
        },
    },
    // [43] plum
    Preset {
        name: "plum",
        mics: 2,
        speakers: &[SpeakerChannel {
            feedback_id: 0,
            weight: 1.0,
        }],
        in_rate: 48000,
        hpf_hz: 167.0,
        hpf_order: 4,
        default_omni_mic: 0,
        omni_gain: 50.0,
        default_output: OutputChannel::VqeGain,
        library_dsp: true,
        aec: AecPreset {
            use_new_kalman: true,
            feedback_threshold: 0.0001063,
        },
        call_agc: AgcPreset {
            pre_amplify_gain: 72.0,
            target_rms_db: -18.0,
            min_gain_db: -12.0,
            max_gain_db: 10.0,
            attack_frames: 1600,
            release_frames: 24000,
            noise_init_db: -60.0,
            noise_alpha_attack: 0.01,
            noise_alpha_release: 0.001,
            noise_db_min: -72.0,
            noise_db_max: -50.0,
            speech_margin_db: 6.0,
            limiter_enabled: true,
            limiter_threshold: 0.89,
            limiter_attack_frames: 80,
            limiter_release_frames: 1600,
            hard_clip: true,
        },
    },
    // [44] plum_L05050F-007-6
    Preset {
        name: "plum_L05050F-007-6",
        mics: 2,
        speakers: &[SpeakerChannel {
            feedback_id: 0,
            weight: 1.0,
        }],
        in_rate: 48000,
        hpf_hz: 167.0,
        hpf_order: 4,
        default_omni_mic: 0,
        omni_gain: 50.0,
        default_output: OutputChannel::VqeGain,
        library_dsp: true,
        aec: AecPreset {
            use_new_kalman: true,
            feedback_threshold: 0.0001063,
        },
        call_agc: AgcPreset {
            pre_amplify_gain: 72.0,
            target_rms_db: -18.0,
            min_gain_db: -12.0,
            max_gain_db: 10.0,
            attack_frames: 1600,
            release_frames: 24000,
            noise_init_db: -60.0,
            noise_alpha_attack: 0.01,
            noise_alpha_release: 0.001,
            noise_db_min: -72.0,
            noise_db_max: -50.0,
            speech_margin_db: 6.0,
            limiter_enabled: true,
            limiter_threshold: 0.89,
            limiter_attack_frames: 80,
            limiter_release_frames: 1600,
            hard_clip: true,
        },
    },
    // [45] plum_LY24092502-2
    Preset {
        name: "plum_LY24092502-2",
        mics: 2,
        speakers: &[SpeakerChannel {
            feedback_id: 0,
            weight: 1.0,
        }],
        in_rate: 48000,
        hpf_hz: 167.0,
        hpf_order: 4,
        default_omni_mic: 0,
        omni_gain: 50.0,
        default_output: OutputChannel::VqeGain,
        library_dsp: true,
        aec: AecPreset {
            use_new_kalman: true,
            feedback_threshold: 0.0001063,
        },
        call_agc: AgcPreset {
            pre_amplify_gain: 72.0,
            target_rms_db: -18.0,
            min_gain_db: -12.0,
            max_gain_db: 10.0,
            attack_frames: 1600,
            release_frames: 24000,
            noise_init_db: -60.0,
            noise_alpha_attack: 0.01,
            noise_alpha_release: 0.001,
            noise_db_min: -72.0,
            noise_db_max: -50.0,
            speech_margin_db: 6.0,
            limiter_enabled: true,
            limiter_threshold: 0.89,
            limiter_attack_frames: 80,
            limiter_release_frames: 1600,
            hard_clip: true,
        },
    },
    // [46] plum_FD50-22F0305
    Preset {
        name: "plum_FD50-22F0305",
        mics: 2,
        speakers: &[SpeakerChannel {
            feedback_id: 0,
            weight: 1.0,
        }],
        in_rate: 48000,
        hpf_hz: 167.0,
        hpf_order: 4,
        default_omni_mic: 0,
        omni_gain: 50.0,
        default_output: OutputChannel::VqeGain,
        library_dsp: true,
        aec: AecPreset {
            use_new_kalman: true,
            feedback_threshold: 0.0001063,
        },
        call_agc: AgcPreset {
            pre_amplify_gain: 72.0,
            target_rms_db: -18.0,
            min_gain_db: -12.0,
            max_gain_db: 10.0,
            attack_frames: 1600,
            release_frames: 24000,
            noise_init_db: -60.0,
            noise_alpha_attack: 0.01,
            noise_alpha_release: 0.001,
            noise_db_min: -72.0,
            noise_db_max: -50.0,
            speech_margin_db: 6.0,
            limiter_enabled: true,
            limiter_threshold: 0.89,
            limiter_attack_frames: 80,
            limiter_release_frames: 1600,
            hard_clip: true,
        },
    },
    // [47] potato
    Preset {
        name: "potato",
        mics: 3,
        speakers: &[
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 1,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 1,
                weight: 1.0,
            },
        ],
        in_rate: 48000,
        hpf_hz: 193.0,
        hpf_order: 4,
        default_omni_mic: 0,
        omni_gain: 31.6228,
        default_output: OutputChannel::VqeGain,
        library_dsp: true,
        aec: AecPreset {
            use_new_kalman: true,
            feedback_threshold: 0.0001,
        },
        call_agc: AgcPreset {
            pre_amplify_gain: 50.0,
            target_rms_db: -18.0,
            min_gain_db: -12.0,
            max_gain_db: 50.0,
            attack_frames: 1600,
            release_frames: 24000,
            noise_init_db: -72.0,
            noise_alpha_attack: 0.05,
            noise_alpha_release: 0.005,
            noise_db_min: -90.0,
            noise_db_max: -50.0,
            speech_margin_db: 6.0,
            limiter_enabled: false,
            limiter_threshold: 0.89,
            limiter_attack_frames: 80,
            limiter_release_frames: 1600,
            hard_clip: false,
        },
    },
    // [48] mango
    Preset {
        name: "mango",
        mics: 3,
        speakers: &[
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
        ],
        in_rate: 16000,
        hpf_hz: 196.0,
        hpf_order: 4,
        default_omni_mic: 1,
        omni_gain: 30.0,
        default_output: OutputChannel::VqeGain,
        library_dsp: true,
        aec: AecPreset {
            use_new_kalman: true,
            feedback_threshold: 1e-07,
        },
        call_agc: AgcPreset {
            pre_amplify_gain: 50.0,
            target_rms_db: -18.0,
            min_gain_db: -12.0,
            max_gain_db: 50.0,
            attack_frames: 1600,
            release_frames: 24000,
            noise_init_db: -72.0,
            noise_alpha_attack: 0.05,
            noise_alpha_release: 0.005,
            noise_db_min: -90.0,
            noise_db_max: -50.0,
            speech_margin_db: 6.0,
            limiter_enabled: false,
            limiter_threshold: 0.89,
            limiter_attack_frames: 80,
            limiter_release_frames: 1600,
            hard_clip: false,
        },
    },
    // [49] repa
    Preset {
        name: "repa",
        mics: 2,
        speakers: &[SpeakerChannel {
            feedback_id: 0,
            weight: 1.0,
        }],
        in_rate: 16000,
        hpf_hz: 196.0,
        hpf_order: 4,
        default_omni_mic: 0,
        omni_gain: 30.0,
        default_output: OutputChannel::VqeGain,
        library_dsp: true,
        aec: AecPreset {
            use_new_kalman: true,
            feedback_threshold: 1e-07,
        },
        call_agc: AgcPreset {
            pre_amplify_gain: 50.0,
            target_rms_db: -18.0,
            min_gain_db: -12.0,
            max_gain_db: 50.0,
            attack_frames: 1600,
            release_frames: 24000,
            noise_init_db: -72.0,
            noise_alpha_attack: 0.05,
            noise_alpha_release: 0.005,
            noise_db_min: -90.0,
            noise_db_max: -50.0,
            speech_margin_db: 6.0,
            limiter_enabled: false,
            limiter_threshold: 0.89,
            limiter_attack_frames: 80,
            limiter_release_frames: 1600,
            hard_clip: false,
        },
    },
    // [50] brukva
    Preset {
        name: "brukva",
        mics: 2,
        speakers: &[
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
        ],
        in_rate: 16000,
        hpf_hz: 196.0,
        hpf_order: 4,
        default_omni_mic: 0,
        omni_gain: 30.0,
        default_output: OutputChannel::VqeGain,
        library_dsp: true,
        aec: AecPreset {
            use_new_kalman: true,
            feedback_threshold: 1e-07,
        },
        call_agc: AgcPreset {
            pre_amplify_gain: 50.0,
            target_rms_db: -18.0,
            min_gain_db: -12.0,
            max_gain_db: 50.0,
            attack_frames: 1600,
            release_frames: 24000,
            noise_init_db: -72.0,
            noise_alpha_attack: 0.05,
            noise_alpha_release: 0.005,
            noise_db_min: -90.0,
            noise_db_max: -50.0,
            speech_margin_db: 6.0,
            limiter_enabled: false,
            limiter_threshold: 0.89,
            limiter_attack_frames: 80,
            limiter_release_frames: 1600,
            hard_clip: false,
        },
    },
    // [51] starling
    Preset {
        name: "starling",
        mics: 3,
        speakers: &[SpeakerChannel {
            feedback_id: 0,
            weight: 1.0,
        }],
        in_rate: 48000,
        hpf_hz: 193.0,
        hpf_order: 4,
        default_omni_mic: 0,
        omni_gain: 30.0,
        default_output: OutputChannel::VqeGain,
        library_dsp: true,
        aec: AecPreset {
            use_new_kalman: true,
            feedback_threshold: 6.12683e-05,
        },
        call_agc: AgcPreset {
            pre_amplify_gain: 50.0,
            target_rms_db: -18.0,
            min_gain_db: -12.0,
            max_gain_db: 50.0,
            attack_frames: 1600,
            release_frames: 24000,
            noise_init_db: -72.0,
            noise_alpha_attack: 0.05,
            noise_alpha_release: 0.005,
            noise_db_min: -90.0,
            noise_db_max: -50.0,
            speech_margin_db: 6.0,
            limiter_enabled: false,
            limiter_threshold: 0.89,
            limiter_attack_frames: 80,
            limiter_release_frames: 1600,
            hard_clip: false,
        },
    },
    // [52] yas_aurus
    Preset {
        name: "yas_aurus",
        mics: 4,
        speakers: &[
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 1,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 2,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 3,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 4,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 5,
                weight: 1.0,
            },
        ],
        in_rate: 16000,
        hpf_hz: 100.0,
        hpf_order: 4,
        default_omni_mic: 0,
        omni_gain: 50.0,
        default_output: OutputChannel::VqeGain,
        library_dsp: true,
        aec: AecPreset {
            use_new_kalman: true,
            feedback_threshold: 0.0001,
        },
        call_agc: AgcPreset {
            pre_amplify_gain: 50.0,
            target_rms_db: -18.0,
            min_gain_db: -12.0,
            max_gain_db: 50.0,
            attack_frames: 1600,
            release_frames: 24000,
            noise_init_db: -72.0,
            noise_alpha_attack: 0.05,
            noise_alpha_release: 0.005,
            noise_db_min: -90.0,
            noise_db_max: -50.0,
            speech_margin_db: 6.0,
            limiter_enabled: false,
            limiter_threshold: 0.89,
            limiter_attack_frames: 80,
            limiter_release_frames: 1600,
            hard_clip: false,
        },
    },
    // [53] yas_electro_umo8
    Preset {
        name: "yas_electro_umo8",
        mics: 4,
        speakers: &[
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 1,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: -1,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 2,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: -1,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 3,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 4,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 5,
                weight: 1.0,
            },
        ],
        in_rate: 16000,
        hpf_hz: 100.0,
        hpf_order: 4,
        default_omni_mic: 0,
        omni_gain: 50.0,
        default_output: OutputChannel::VqeGain,
        library_dsp: true,
        aec: AecPreset {
            use_new_kalman: true,
            feedback_threshold: 0.0001,
        },
        call_agc: AgcPreset {
            pre_amplify_gain: 50.0,
            target_rms_db: -18.0,
            min_gain_db: -12.0,
            max_gain_db: 50.0,
            attack_frames: 1600,
            release_frames: 24000,
            noise_init_db: -72.0,
            noise_alpha_attack: 0.05,
            noise_alpha_release: 0.005,
            noise_db_min: -90.0,
            noise_db_max: -50.0,
            speech_margin_db: 6.0,
            limiter_enabled: false,
            limiter_threshold: 0.89,
            limiter_attack_frames: 80,
            limiter_release_frames: 1600,
            hard_clip: false,
        },
    },
    // [54] yas_gac_electro
    Preset {
        name: "yas_gac_electro",
        mics: 2,
        speakers: &[
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 1,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 2,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 3,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 3,
                weight: 1.0,
            },
        ],
        in_rate: 16000,
        hpf_hz: 167.0,
        hpf_order: 4,
        default_omni_mic: 0,
        omni_gain: 50.0,
        default_output: OutputChannel::VqeGain,
        library_dsp: true,
        aec: AecPreset {
            use_new_kalman: true,
            feedback_threshold: 0.0001,
        },
        call_agc: AgcPreset {
            pre_amplify_gain: 50.0,
            target_rms_db: -18.0,
            min_gain_db: -12.0,
            max_gain_db: 50.0,
            attack_frames: 1600,
            release_frames: 24000,
            noise_init_db: -72.0,
            noise_alpha_attack: 0.05,
            noise_alpha_release: 0.005,
            noise_db_min: -90.0,
            noise_db_max: -50.0,
            speech_margin_db: 6.0,
            limiter_enabled: false,
            limiter_threshold: 0.89,
            limiter_attack_frames: 80,
            limiter_release_frames: 1600,
            hard_clip: false,
        },
    },
    // [55] yas_gwm_cux4_de09
    Preset {
        name: "yas_gwm_cux4_de09",
        mics: 6,
        speakers: &[
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 1,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 2,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 3,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 4,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 5,
                weight: 1.0,
            },
        ],
        in_rate: 16000,
        hpf_hz: 100.0,
        hpf_order: 4,
        default_omni_mic: 0,
        omni_gain: 50.0,
        default_output: OutputChannel::VqeGain,
        library_dsp: true,
        aec: AecPreset {
            use_new_kalman: true,
            feedback_threshold: 0.0001,
        },
        call_agc: AgcPreset {
            pre_amplify_gain: 50.0,
            target_rms_db: -18.0,
            min_gain_db: -12.0,
            max_gain_db: 50.0,
            attack_frames: 1600,
            release_frames: 24000,
            noise_init_db: -72.0,
            noise_alpha_attack: 0.05,
            noise_alpha_release: 0.005,
            noise_db_min: -90.0,
            noise_db_max: -50.0,
            speech_margin_db: 6.0,
            limiter_enabled: false,
            limiter_threshold: 0.89,
            limiter_attack_frames: 80,
            limiter_release_frames: 1600,
            hard_clip: false,
        },
    },
    // [56] muffin
    Preset {
        name: "muffin",
        mics: 2,
        speakers: &[
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
        ],
        in_rate: 48000,
        hpf_hz: 196.0,
        hpf_order: 4,
        default_omni_mic: 0,
        omni_gain: 1.0,
        default_output: OutputChannel::VqeGain,
        library_dsp: true,
        aec: AecPreset {
            use_new_kalman: true,
            feedback_threshold: 1e-07,
        },
        call_agc: AgcPreset {
            pre_amplify_gain: 50.0,
            target_rms_db: -18.0,
            min_gain_db: -12.0,
            max_gain_db: 50.0,
            attack_frames: 1600,
            release_frames: 24000,
            noise_init_db: -72.0,
            noise_alpha_attack: 0.05,
            noise_alpha_release: 0.005,
            noise_db_min: -90.0,
            noise_db_max: -50.0,
            speech_margin_db: 6.0,
            limiter_enabled: false,
            limiter_threshold: 0.89,
            limiter_attack_frames: 80,
            limiter_release_frames: 1600,
            hard_clip: false,
        },
    },
    // [57] yandexstation_hdmi_yandexTv
    Preset {
        name: "yandexstation_hdmi_yandexTv",
        mics: 7,
        speakers: &[
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 1,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 2,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 3,
                weight: 1.0,
            },
        ],
        in_rate: 16000,
        hpf_hz: 198.0,
        hpf_order: 4,
        default_omni_mic: 6,
        omni_gain: 50.0,
        default_output: OutputChannel::VqeGain,
        library_dsp: true,
        aec: AecPreset {
            use_new_kalman: true,
            feedback_threshold: 0.0001,
        },
        call_agc: AgcPreset {
            pre_amplify_gain: 50.0,
            target_rms_db: -18.0,
            min_gain_db: -12.0,
            max_gain_db: 50.0,
            attack_frames: 1600,
            release_frames: 24000,
            noise_init_db: -72.0,
            noise_alpha_attack: 0.05,
            noise_alpha_release: 0.005,
            noise_db_min: -90.0,
            noise_db_max: -50.0,
            speech_margin_db: 6.0,
            limiter_enabled: false,
            limiter_threshold: 0.89,
            limiter_attack_frames: 80,
            limiter_release_frames: 1600,
            hard_clip: false,
        },
    },
    // [58] yandexstation_2_rev1_hdmi_yandexTv
    Preset {
        name: "yandexstation_2_rev1_hdmi_yandexTv",
        mics: 7,
        speakers: &[
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 1,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 2,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 3,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 4,
                weight: 1.0,
            },
        ],
        in_rate: 48000,
        hpf_hz: 192.0,
        hpf_order: 4,
        default_omni_mic: 6,
        omni_gain: 30.0,
        default_output: OutputChannel::VqeGain,
        library_dsp: true,
        aec: AecPreset {
            use_new_kalman: true,
            feedback_threshold: 0.0001,
        },
        call_agc: AgcPreset {
            pre_amplify_gain: 72.0,
            target_rms_db: -18.0,
            min_gain_db: -12.0,
            max_gain_db: 10.0,
            attack_frames: 1600,
            release_frames: 24000,
            noise_init_db: -60.0,
            noise_alpha_attack: 0.01,
            noise_alpha_release: 0.001,
            noise_db_min: -72.0,
            noise_db_max: -50.0,
            speech_margin_db: 6.0,
            limiter_enabled: true,
            limiter_threshold: 0.89,
            limiter_attack_frames: 80,
            limiter_release_frames: 1600,
            hard_clip: true,
        },
    },
    // [59] yandexstation_2_rev2_hdmi_yandexTv
    Preset {
        name: "yandexstation_2_rev2_hdmi_yandexTv",
        mics: 7,
        speakers: &[
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 1,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 2,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 3,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 4,
                weight: 1.0,
            },
        ],
        in_rate: 48000,
        hpf_hz: 192.0,
        hpf_order: 4,
        default_omni_mic: 6,
        omni_gain: 30.0,
        default_output: OutputChannel::VqeGain,
        library_dsp: true,
        aec: AecPreset {
            use_new_kalman: true,
            feedback_threshold: 0.0001,
        },
        call_agc: AgcPreset {
            pre_amplify_gain: 72.0,
            target_rms_db: -18.0,
            min_gain_db: -12.0,
            max_gain_db: 10.0,
            attack_frames: 1600,
            release_frames: 24000,
            noise_init_db: -60.0,
            noise_alpha_attack: 0.01,
            noise_alpha_release: 0.001,
            noise_db_min: -72.0,
            noise_db_max: -50.0,
            speech_margin_db: 6.0,
            limiter_enabled: true,
            limiter_threshold: 0.89,
            limiter_attack_frames: 80,
            limiter_release_frames: 1600,
            hard_clip: true,
        },
    },
    // [60] yandexstation_2_rev3_hdmi_yandexTv
    Preset {
        name: "yandexstation_2_rev3_hdmi_yandexTv",
        mics: 7,
        speakers: &[
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 1,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 2,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 3,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 4,
                weight: 1.0,
            },
        ],
        in_rate: 48000,
        hpf_hz: 192.0,
        hpf_order: 4,
        default_omni_mic: 6,
        omni_gain: 30.0,
        default_output: OutputChannel::VqeGain,
        library_dsp: true,
        aec: AecPreset {
            use_new_kalman: true,
            feedback_threshold: 0.0001,
        },
        call_agc: AgcPreset {
            pre_amplify_gain: 72.0,
            target_rms_db: -18.0,
            min_gain_db: -12.0,
            max_gain_db: 10.0,
            attack_frames: 1600,
            release_frames: 24000,
            noise_init_db: -60.0,
            noise_alpha_attack: 0.01,
            noise_alpha_release: 0.001,
            noise_db_min: -72.0,
            noise_db_max: -50.0,
            speech_margin_db: 6.0,
            limiter_enabled: true,
            limiter_threshold: 0.89,
            limiter_attack_frames: 80,
            limiter_release_frames: 1600,
            hard_clip: true,
        },
    },
    // [61] yandexstation_2_rev4_hdmi_yandexTv
    Preset {
        name: "yandexstation_2_rev4_hdmi_yandexTv",
        mics: 7,
        speakers: &[
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 1,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 2,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 3,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 4,
                weight: 1.0,
            },
        ],
        in_rate: 48000,
        hpf_hz: 192.0,
        hpf_order: 4,
        default_omni_mic: 6,
        omni_gain: 30.0,
        default_output: OutputChannel::VqeGain,
        library_dsp: true,
        aec: AecPreset {
            use_new_kalman: true,
            feedback_threshold: 0.0001,
        },
        call_agc: AgcPreset {
            pre_amplify_gain: 72.0,
            target_rms_db: -18.0,
            min_gain_db: -12.0,
            max_gain_db: 10.0,
            attack_frames: 1600,
            release_frames: 24000,
            noise_init_db: -60.0,
            noise_alpha_attack: 0.01,
            noise_alpha_release: 0.001,
            noise_db_min: -72.0,
            noise_db_max: -50.0,
            speech_margin_db: 6.0,
            limiter_enabled: true,
            limiter_threshold: 0.89,
            limiter_attack_frames: 80,
            limiter_release_frames: 1600,
            hard_clip: true,
        },
    },
    // [62] yandexstation_2_rev5_hdmi_yandexTv
    Preset {
        name: "yandexstation_2_rev5_hdmi_yandexTv",
        mics: 7,
        speakers: &[
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 0,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 1,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 2,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 3,
                weight: 1.0,
            },
            SpeakerChannel {
                feedback_id: 4,
                weight: 1.0,
            },
        ],
        in_rate: 48000,
        hpf_hz: 192.0,
        hpf_order: 4,
        default_omni_mic: 6,
        omni_gain: 30.0,
        default_output: OutputChannel::VqeGain,
        library_dsp: true,
        aec: AecPreset {
            use_new_kalman: true,
            feedback_threshold: 0.0001,
        },
        call_agc: AgcPreset {
            pre_amplify_gain: 72.0,
            target_rms_db: -18.0,
            min_gain_db: -12.0,
            max_gain_db: 10.0,
            attack_frames: 1600,
            release_frames: 24000,
            noise_init_db: -60.0,
            noise_alpha_attack: 0.01,
            noise_alpha_release: 0.001,
            noise_db_min: -72.0,
            noise_db_max: -50.0,
            speech_margin_db: 6.0,
            limiter_enabled: true,
            limiter_threshold: 0.89,
            limiter_attack_frames: 80,
            limiter_release_frames: 1600,
            hard_clip: true,
        },
    },
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_63_stock_presets_are_valid() {
        assert_eq!(PRESETS.len(), 63);
        assert_eq!(CUCUMBER_PRESET.name, "cucumber");
        assert_eq!(YANDEXMICRO_PRESET.name, "yandexmicro");
        for p in PRESETS {
            assert!(p.mics >= 2 && p.mics <= 8, "{}: mics={}", p.name, p.mics);
            assert!(!p.speakers.is_empty(), "{}: no speakers", p.name);
            assert!(p.ref_count() >= 1, "{}: no active refs", p.name);
            assert!(matches!(p.in_rate, 16_000 | 48_000 | 96_000), "{}", p.name);
            assert!(p.default_omni_mic < p.mics, "{}: bad default mic", p.name);
            assert_eq!(Preset::by_name(p.name), Some(p));
        }
    }

    #[test]
    fn models_are_told_by_the_compatible_string() {
        let name = |compatible: &[u8]| Preset::from_compatible(compatible).map(|p| p.name);
        assert_eq!(
            name(b"yandex,cucumber-dvt2\0yandex,cucumber\0amlogic, a5\0"),
            Some("cucumber")
        );
        assert_eq!(
            name(b"amlogic,station-micro\0amlogic, axg\0"),
            Some("yandexmicro")
        );
        for p in PRESETS {
            let compatible = format!("yandex,{}\0amlogic, axg\0", p.name);
            assert_eq!(name(compatible.as_bytes()), Some(p.name));
        }
        assert_eq!(name(b"yandex,yandexstation_2\0"), None);
        assert_eq!(name(b"amlogic, axg\0"), None);
        assert_eq!(name(b""), None);
    }

    #[test]
    fn aliases_and_wav_detection_match_stock_layouts() {
        assert_eq!(Preset::by_name("midi").unwrap().name, "cucumber");
        assert_eq!(Preset::by_name("lite").unwrap().name, "yandexmicro");
        assert_eq!(Preset::by_name("max").unwrap().name, "yandexstation_2_rev5");
        assert_eq!(Preset::by_name("duo").unwrap().name, "chiron");
        assert_eq!(Preset::by_name("lite2").unwrap().name, "plum");
        assert_eq!(Preset::from_wav(8, 96_000).unwrap().name, "cucumber");
        assert_eq!(Preset::from_wav(6, 48_000).unwrap().name, "yandexmicro");
        assert_eq!(Preset::by_name("cucumber").unwrap().ref_count(), 2);
        assert_eq!(Preset::by_name("yandexmicro").unwrap().ref_count(), 1);
        assert_eq!(Preset::by_name("yandexmidi").unwrap().ref_count(), 2);
    }
}
