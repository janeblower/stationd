use super::{
    ButtonsHw, ClockHw, Direct, LedHw, MicHw, MicStream, Profile, SmartVolume, SpeakerHw, Stock,
};
use crate::legacy::profile::{CUCUMBER, HardwareSpec, YANDEXMICRO};

pub(super) fn profile(id: &str) -> Profile {
    match id {
        "cucumber" => cucumber(),
        "yandexmicro" => yandexmicro(),
        _ => generic(id),
    }
}

fn generic(id: &str) -> Profile {
    Profile {
        id: id.into(),
        title: "Яндекс.Станция".into(),
        name: "Яндекс.Станция".into(),
        firmware: String::new(),
        verified: false,
        speaker: SpeakerHw {
            play: "default".into(),
            direct: None,
            softvol_min_db: -51.0,
        },
        mic: MicHw {
            preset: id.into(),
            period: 512,
            buffer: 2048,
            streams: vec![MicStream {
                node: "pcmC0D2c".into(),
                channels: 8,
                take: (0..8).collect(),
            }],
        },
        leds: Vec::new(),
        clock: None,
        buttons: ButtonsHw::default(),
        volume_map: vec![(0, 0), (20, 255)],
        smart_volume: None,
        stock: Stock {
            app_id: "aliced".into(),
            app_version: "1.0".into(),
            manufacturer: "Yandex".into(),
            os: "Linux".into(),
            os_version: "1.0".into(),
            ..Stock::default()
        },
    }
}

fn cucumber() -> Profile {
    let base = generic("cucumber");
    Profile {
        title: "Станция Миди".into(),
        name: "Яндекс.Станция Миди".into(),
        verified: true,
        speaker: speaker(&CUCUMBER),
        mic: MicHw {
            period: 4096,
            buffer: 16_384,
            ..base.mic
        },
        leds: vec![
            LedHw::Fb {
                fb: "/dev/fb0".into(),
                count: 24,
                patterns: "ring".into(),
                muted: None,
                skip: Vec::new(),
            },
            LedHw::Fb {
                fb: "/dev/fb1".into(),
                count: 6,
                patterns: "oknix".into(),
                muted: Some("ff0000".into()),
                skip: vec!["volume".into()],
            },
        ],
        clock: Some(ClockHw {
            currents: vec![
                "/sys/bus/i2c/devices/3-0037/current".into(),
                "/sys/bus/i2c/devices/3-0021/current".into(),
            ],
            backlights: vec!["fb0".into(), "fb1".into()],
            sensor: "ltr308als01".into(),
        }),
        volume_map: vec![(0, 0), (1, 49), (20, 255)],
        smart_volume: Some(smart_volume(&CUCUMBER)),
        ..base
    }
}

fn yandexmicro() -> Profile {
    let base = generic("yandexmicro");
    Profile {
        title: "Станция Лайт".into(),
        name: "Яндекс.Станция Лайт".into(),
        verified: true,
        speaker: speaker(&YANDEXMICRO),
        mic: MicHw {
            streams: vec![
                MicStream {
                    node: "pcmC0D1c".into(),
                    channels: 8,
                    take: vec![0, 2, 4, 6],
                },
                MicStream {
                    node: "pcmC0D0c".into(),
                    channels: 2,
                    take: vec![0, 1],
                },
            ],
            ..base.mic
        },
        leds: vec![LedHw::Sysfs {
            sysfs: "micro:{color}:ring{n}".into(),
            count: 3,
            patterns: String::new(),
            muted: Some("ff0000".into()),
            colors: Some("ledconfigs".into()),
        }],
        buttons: ButtonsHw {
            mute_is_state: true,
            mute_stops_answer: true,
            gestures: true,
        },
        smart_volume: Some(smart_volume(&YANDEXMICRO)),
        ..base
    }
}

fn speaker(spec: &HardwareSpec) -> SpeakerHw {
    SpeakerHw {
        play: spec.playback_device.into(),
        direct: Some(Direct {
            pcm: spec.direct_device.into(),
            rate: spec.direct_rate,
            channels: spec.direct_channels,
        }),
        softvol_min_db: spec.softvol_min_db,
    }
}

fn smart_volume(spec: &HardwareSpec) -> SmartVolume {
    SmartVolume {
        spl_shift: spec.smart_volume.spl_calib_shift,
        thresholds: spec
            .smart_volume
            .percent_thresholds
            .iter()
            .map(|(from, rules)| (*from, rules.to_vec()))
            .collect(),
    }
}
