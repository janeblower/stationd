use std::sync::Arc;
use std::time::{Duration, Instant};

use stationd_helpers::journal::log;

use super::duck::{self, Ducker};
use super::playback;

/// A ring at the speaker's volume, but never quieter than level 1: it must wake
/// a speaker turned down. An alarm rises whatever
/// the volume: level 1 to `max_level` (default 7) in 2 min (`alarmd` in
/// quasar.cfg: steps of 20 s, `finishAlarmUserVolume`).
pub fn ring_gain(ducker: Arc<Ducker>, alarm: bool) -> playback::Gain {
    ring_gain_max(ducker, alarm, 7)
}

pub fn ring_gain_max(ducker: Arc<Ducker>, alarm: bool, max_level: u8) -> playback::Gain {
    let max_level = max_level.clamp(1, 10);
    let steps = u64::from(max_level.saturating_sub(1));
    let start = Instant::now();
    let mut level = None;
    let mut logged = None;
    Box::new(move || {
        level = ducker.level().or(level);
        let rise = alarm.then(|| alarm_rise(start.elapsed()));
        let reached = rise.map(|r| ALARM_START + (r * steps as f32) as u64);
        if reached.is_some() && reached != logged {
            logged = reached;
            log(format_args!(
                "own: alarm at level {}",
                reached.unwrap_or(ALARM_START)
            ));
        }
        ring_level_max(rise, level.map(duck::gain), max_level)
    })
}

const ALARM_START: u64 = 1;
/// maind's six steps of 20 s, made smooth.
const ALARM_RISE: Duration = Duration::from_secs(120);

/// How far an alarm has risen, 0 to 1.
fn alarm_rise(rung: Duration) -> f32 {
    (rung.as_secs_f32() / ALARM_RISE.as_secs_f32()).min(1.0)
}

/// The gain of a ring `rise` into an alarm's, or of a timer's. Even in
/// dB, so that it is heard to grow evenly.
#[cfg(test)]
fn ring_level(rise: Option<f32>, maind: Option<f32>) -> f32 {
    ring_level_max(rise, maind, 7)
}

fn ring_level_max(rise: Option<f32>, maind: Option<f32>, max_level: u8) -> f32 {
    // In dB of the levels' `volumeDbLevels` below level 10: level 1..10.
    const START_DB: f32 = 33.9 - 73.6;
    const LEVEL_DB: [f32; 11] = [
        21.8 - 73.6,
        33.9 - 73.6,
        38.1 - 73.6,
        42.3 - 73.6,
        46.5 - 73.6,
        50.8 - 73.6,
        55.0 - 73.6,
        59.2 - 73.6,
        64.0 - 73.6,
        68.8 - 73.6,
        0.0,
    ];
    let end_db = LEVEL_DB[usize::from(max_level.clamp(1, 10))];
    let db = START_DB + (end_db - START_DB) * rise.unwrap_or_default();
    let ramp = 10f32.powf(db / 20.0);
    match rise {
        Some(_) => ramp,
        None => maind.map_or(ramp, |gain| gain.max(ramp)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_alarm_grows_smoothly_from_level_1_and_a_timer_does_not() {
        let loud = Some(0.5);
        let db = |ms| {
            let rise = alarm_rise(Duration::from_millis(ms));
            20.0 * ring_level(Some(rise), loud).log10()
        };
        assert!(
            (db(0) - -39.7).abs() < 0.01,
            "level 1 even when maind is louder"
        );
        assert!((db(119_999) - -14.4).abs() < 0.01);
        // Looked at every 250 ms as it plays.
        for ms in (0..120_000).step_by(250) {
            let up = db(ms + 250) - db(ms);
            assert!(up > 0.0 && up < 0.1, "{ms} ms: {up} dB");
        }
        assert!((db(600_000) - -14.4).abs() < 0.01, "then stays at level 7");
        assert_eq!(ring_level(None, loud), 0.5);
        assert!((20.0 * ring_level(None, Some(0.0)).log10() - -39.7).abs() < 0.01);
    }
}
