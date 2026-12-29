//! The volume of an answer by the noise in the room, as the stock firmware does
//! it (`smart_volume` in `quasar.cfg`).

use stationd_core::profile::SmartVolume;

const SPL_QUANTILE: f64 = 0.15;
const WINDOW: usize = 256;
/// The windows before the answer that are measured, about a second.
const WINDOWS: usize = 64;
/// A window of zeroes, instead of minus infinity.
const SILENCE_DB: f64 = -150.0;

/// The level, 0–10, for the noise in `pcm`, the phrase just said; `None` keeps
/// the present one.
pub(crate) fn advise(spec: &SmartVolume, level: u8, pcm: &[i16]) -> Option<u8> {
    let target = by_table(spec, level, ambient(spec, pcm)?)?;
    (target != level).then_some(target)
}

fn ambient(spec: &SmartVolume, pcm: &[i16]) -> Option<f64> {
    let (windows, _) = pcm.as_chunks::<WINDOW>();
    let last = &windows[windows.len().saturating_sub(WINDOWS)..];
    let mut spls: Vec<f64> = last.iter().map(|w| spl(spec, w)).collect();
    spls.sort_by(f64::total_cmp);
    let at = (spls.len().saturating_sub(1) as f64 * SPL_QUANTILE).round() as usize;
    spls.get(at).copied()
}

fn spl(spec: &SmartVolume, window: &[i16]) -> f64 {
    let square = |s: &i16| (f64::from(*s) / 32_768.0).powi(2);
    let power = window.iter().map(square).sum::<f64>() / window.len() as f64;
    let dbfs = match power > 0.0 {
        true => 10.0 * power.log10(),
        false => SILENCE_DB,
    };
    (dbfs + spec.spl_shift).max(0.0)
}

fn by_table(spec: &SmartVolume, level: u8, spl: f64) -> Option<u8> {
    let percent = f64::from(level) * 10.0;
    let (_, rules) = spec
        .thresholds
        .iter()
        .find(|(upto, _)| percent <= *upto)
        .or_else(|| spec.thresholds.last())?;
    let (_, target) = rules
        .iter()
        .find(|(loudest, _)| loudest.is_none_or(|l| spl <= l))?;
    target.map(|percent| (percent / 10).min(10))
}

#[cfg(test)]
mod tests {
    use super::*;
    use stationd_core::testing::profile;

    fn spec(model: &str) -> SmartVolume {
        profile(model).smart_volume.clone().unwrap()
    }

    #[test]
    fn the_table_of_the_lite_matches_its_quasar_cfg() {
        let advise = |level, spl| by_table(&spec("yandexmicro"), level, spl);
        assert_eq!(advise(0, 20.0), Some(1));
        assert_eq!(advise(1, 20.0), None);
        assert_eq!(advise(1, 35.0), Some(3));
        assert_eq!(advise(10, 40.0), Some(8));
        assert_eq!(advise(10, 70.0), None);
    }

    #[test]
    fn the_midi_goes_by_its_own_calibration() {
        let midi = spec("cucumber");
        let advise = |level, spl| by_table(&midi, level, spl);
        assert_eq!(advise(1, 35.0), None);
        assert_eq!(advise(1, 37.0), Some(3));
        assert_eq!(advise(8, 55.0), Some(6));
        assert_eq!(advise(10, 69.0), Some(8));
        assert_eq!(advise(10, 70.0), None);
        let full_scale = [i16::MIN; WINDOW];
        assert_eq!(spl(&midi, &full_scale), 121.8);
        assert_eq!(spl(&spec("yandexmicro"), &full_scale), 125.3);
    }

    #[test]
    fn a_quiet_room_softens_a_loud_answer() {
        let lite = spec("yandexmicro");
        assert_eq!(advise(&lite, 10, &[2; WINDOW * 4]), Some(8));
        assert_eq!(advise(&lite, 8, &[2; WINDOW * 4]), None);
        assert_eq!(advise(&lite, 10, &[]), None);
    }
}
