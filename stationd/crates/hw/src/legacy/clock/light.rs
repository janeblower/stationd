//! Brightness by the light sensor, as maind's brightness_control does it:
//! the lux is read every 250 ms, smoothed (`ambient_light_estimate`) and
//! looked up in a curve; the chips' current or the backlight then fades to
//! the new value at 60 steps a second.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use stationd_helpers::journal::log;

const IIO: &str = "/sys/bus/iio/devices";
const SENSOR_NAME: &str = "ltr308als01";
const BACKLIGHTS: [&str; 2] = [
    "/sys/class/backlight/fb0/brightness",
    "/sys/class/backlight/fb1/brightness",
];
const READ_EVERY: Duration = Duration::from_millis(250);
const FADE_TICK: Duration = Duration::from_millis(40);
const FADE_PER_SECOND: f32 = 60.0;
const WINDOW: Duration = Duration::from_secs(10);
const HOLD: Duration = Duration::from_secs(5);

/// maind's built-in clock curve: lux → current.
const CLOCK_CURVE: [(f32, u32); 7] = [
    (0.0, 5),
    (9.0, 12),
    (12.0, 48),
    (33.0, 106),
    (40.0, 165),
    (100.0, 180),
    (160.0, 255),
];

/// The lux the brightness follows: it moves only when both the 10 s and the
/// 2 s averages left a ±10% band around it and every sample stayed out of
/// the band for 5 s.
#[derive(Default)]
pub struct Estimate {
    samples: VecDeque<(Duration, f32)>,
    lux: f32,
    brighter: f32,
    darker: f32,
}

impl Estimate {
    pub fn lux(&self) -> f32 {
        self.lux
    }

    /// Adds a reading taken `now` after an arbitrary start.
    pub fn add(&mut self, now: Duration, lux: f32) {
        let first = self.samples.is_empty();
        while self
            .samples
            .front()
            .is_some_and(|&(at, _)| at + WINDOW < now)
        {
            self.samples.pop_front();
        }
        self.samples.push_back((now, lux));
        let long = self.average(now, Duration::from_secs(10));
        let short = self.average(now, Duration::from_secs(2));
        let (up_from, down_from) = self.runs(now);
        let up = long >= self.brighter && short >= self.brighter && now >= up_from + HOLD;
        let down =
            long <= self.darker && short <= self.darker && (first || now >= down_from + HOLD);
        if up || down || first {
            self.lux = short;
            self.brighter = short * 1.1;
            self.darker = short * 0.9;
        }
    }

    /// Weighted by how long each sample held, newer time weighing a little more.
    fn average(&self, now: Duration, window: Duration) -> f32 {
        let since = now.saturating_sub(window);
        let (mut sum, mut weights) = (0.0, 0.0);
        let mut later = 100.0f32;
        for &(at, lux) in self.samples.iter().rev() {
            if at < since {
                break;
            }
            let ms = -((now - at).as_millis() as f32);
            let weight = (10_000.0 + 0.5 * later) * later - (10_000.0 + 0.5 * ms) * ms;
            weights += weight;
            sum += lux * weight;
            later = ms;
        }
        if weights == 0.0 { 0.0 } else { sum / weights }
    }

    /// Since when the latest samples are all above, and all below, the band.
    fn runs(&self, now: Duration) -> (Duration, Duration) {
        let (mut up, mut down) = (Some(now), Some(now));
        let (mut up_from, mut down_from) = (now, now);
        for &(at, lux) in self.samples.iter().rev() {
            up = up.filter(|_| lux > self.brighter).map(|_| at);
            down = down.filter(|_| lux < self.darker).map(|_| at);
            up_from = up.unwrap_or(up_from);
            down_from = down.unwrap_or(down_from);
        }
        (up_from, down_from)
    }
}

/// Piecewise linear in `curve`, flat past its ends.
fn lookup(curve: &[(f32, u32)], lux: f32) -> u32 {
    let next = curve.partition_point(|&(at, _)| at <= lux);
    let Some(&(hi_at, hi)) = curve.get(next) else {
        return curve.last().map_or(0, |&(_, v)| v);
    };
    let Some(&(lo_at, lo)) = next.checked_sub(1).and_then(|i| curve.get(i)) else {
        return hi;
    };
    let t = ((lux - lo_at) / (hi_at - lo_at)).clamp(0.0, 1.0);
    (hi as f32 * t + lo as f32 * (1.0 - t)) as u32
}

/// maind's default curve `158.244 + 93.9729·ln(lux)` sampled from 0.2 to
/// 4.9 lux, within quasar.cfg's `maind.brightness` 127–255.
pub fn ring_curve() -> Vec<(f32, u32)> {
    let mut curve = Vec::new();
    let mut lux = 0.2f32;
    while lux < 5.0 {
        let level = (158.244f32 + 93.9729 * lux.ln()).clamp(127.0, 255.0);
        curve.push((lux, level as u32));
        lux += 0.1;
    }
    curve
}

/// Moves toward its target at a fixed speed, like maind's brightness_animator.
pub struct Fade {
    at: f32,
    shown: u32,
    target: u32,
}

impl Fade {
    pub fn new(shown: u32) -> Self {
        Self {
            at: shown as f32,
            shown,
            target: shown,
        }
    }

    pub fn aim(&mut self, target: u32) {
        if target != self.target {
            self.target = target;
            self.at = self.shown as f32;
        }
    }

    pub fn moving(&self) -> bool {
        self.shown != self.target
    }

    /// The value to show `elapsed` later.
    pub fn step(&mut self, elapsed: Duration) -> u32 {
        let step = elapsed.as_secs_f32() * FADE_PER_SECOND;
        let target = self.target as f32;
        self.at = if target < self.at {
            (self.at - step).max(target)
        } else {
            (self.at + step).min(target)
        };
        self.shown = self.at.round() as u32;
        self.shown
    }
}

struct Output {
    paths: &'static [&'static str],
    fade: Fade,
    curve: Vec<(f32, u32)>,
    failing: bool,
}

impl Output {
    fn new(paths: &'static [&'static str], shown: Option<u32>, curve: Vec<(f32, u32)>) -> Self {
        let shown = shown
            .or_else(|| {
                let s = std::fs::read_to_string(paths[0]).ok()?;
                s.trim().parse().ok()
            })
            .unwrap_or(255);
        Self {
            paths,
            fade: Fade::new(shown),
            curve,
            failing: false,
        }
    }

    fn step(&mut self, elapsed: Duration) {
        if !self.fade.moving() {
            return;
        }
        let before = self.fade.shown;
        let value = self.fade.step(elapsed);
        if value == before {
            return;
        }
        let value = value.to_string();
        let mut failed = None;
        for path in self.paths {
            if let Err(err) = std::fs::write(path, &value) {
                failed = Some((path, err));
            }
        }
        if let Some((path, err)) = &failed
            && !self.failing
        {
            log(format_args!("clock: {path}: {err}"));
        }
        self.failing = failed.is_some();
    }
}

/// The sensor's lux file: its iio number can change between boots.
fn find_sensor(iio: &Path) -> Option<PathBuf> {
    std::fs::read_dir(iio)
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .find(|dir| {
            std::fs::read_to_string(dir.join("name")).is_ok_and(|n| n.trim() == SENSOR_NAME)
        })
        .map(|dir| dir.join("in_intensity_input"))
}

fn read_lux(sensor: &mut Option<PathBuf>) -> Result<f32, String> {
    if sensor.is_none() {
        *sensor = find_sensor(Path::new(IIO));
    }
    let path = sensor
        .as_ref()
        .ok_or_else(|| format!("no {SENSOR_NAME} in {IIO}"))?;
    let lux = std::fs::read_to_string(path)
        .map_err(|e| e.to_string())
        .and_then(|s| s.trim().parse::<f32>().map_err(|e| e.to_string()))
        .map_err(|e| format!("{}: {e}", path.display()));
    if lux.is_err() {
        *sensor = None;
    }
    lux
}

/// Follows the sensor forever: the ring always, the clock's currents when
/// given, starting from the given current or the one they hold.
pub async fn run(clock: Option<(&'static [&'static str], Option<u32>)>) {
    let mut outputs = vec![Output::new(&BACKLIGHTS, None, ring_curve())];
    if let Some((currents, shown)) = clock {
        outputs.push(Output::new(currents, shown, CLOCK_CURVE.to_vec()));
    }
    let start = Instant::now();
    let mut estimate = Estimate::default();
    let mut read_at: Option<Duration> = None;
    let mut ticked = start.elapsed();
    let mut unreadable = false;
    let mut sensor = None;
    loop {
        let now = start.elapsed();
        if read_at.is_none_or(|at| now >= at + READ_EVERY) {
            read_at = Some(now);
            match read_lux(&mut sensor) {
                Ok(lux) => {
                    estimate.add(now, lux);
                    unreadable = false;
                }
                Err(err) => {
                    if !unreadable {
                        log(format_args!("clock: {err}"));
                    }
                    unreadable = true;
                }
            }
            if !estimate.samples.is_empty() {
                for out in &mut outputs {
                    out.fade.aim(lookup(&out.curve, estimate.lux()));
                }
            }
        }
        for out in &mut outputs {
            out.step(now - ticked);
        }
        ticked = now;
        let wait = if outputs.iter().any(|o| o.fade.moving()) {
            FADE_TICK
        } else {
            READ_EVERY
        };
        tokio::time::sleep(wait).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(ms: u64) -> Duration {
        Duration::from_millis(ms)
    }

    fn clock(lux: f32) -> u32 {
        lookup(&CLOCK_CURVE, lux)
    }

    #[test]
    fn the_clock_curve_matches_the_speaker() {
        assert_eq!(clock(0.0), 5);
        assert_eq!(clock(10.5), 30);
        assert_eq!(clock(40.0), 165);
        // 46 lux with maind's 165–167 mA seen on the speaker.
        assert!((165..=167).contains(&clock(46.5)));
        assert_eq!(clock(1000.0), 255);
        assert_eq!(clock(-1.0), 5);
    }

    #[test]
    fn the_ring_dims_only_in_the_dark() {
        let curve = ring_curve();
        // Summed in f32 like maind, the last key lands just under 5.
        assert_eq!(curve.len(), 49);
        assert_eq!(lookup(&curve, 0.0), 127);
        assert_eq!(lookup(&curve, 1.0), 158);
        assert_eq!(lookup(&curve, 2.0), 222);
        assert_eq!(lookup(&curve, 46.5), 255);
        assert!(curve.windows(2).all(|w| w[0].1 <= w[1].1));
    }

    #[test]
    fn the_estimate_waits_out_a_change() {
        let mut e = Estimate::default();
        e.add(at(0), 40.0);
        assert_eq!(e.lux(), 40.0);
        // Small wobble stays inside the band.
        for i in 1..40 {
            e.add(at(i * 250), if i % 2 == 0 { 43.0 } else { 37.0 });
        }
        assert_eq!(e.lux(), 40.0);
        // Lights off: nothing for the first seconds, then down.
        let off = 10_000;
        for i in 0..20 {
            e.add(at(off + i * 250), 0.5);
            assert_eq!(e.lux(), 40.0, "moved at {i}");
        }
        for i in 20..=24 {
            e.add(at(off + i * 250), 0.5);
        }
        assert!(e.lux() < 1.0, "{}", e.lux());
    }

    #[test]
    fn a_flash_does_not_move_it() {
        let mut e = Estimate::default();
        e.add(at(0), 2.0);
        for i in 1..12 {
            e.add(at(i * 250), if i < 8 { 300.0 } else { 2.0 });
        }
        for i in 12..60 {
            e.add(at(i * 250), 2.0);
        }
        assert_eq!(e.lux(), 2.0);
    }

    #[test]
    fn the_sensor_is_found_by_name() {
        let iio = std::env::temp_dir().join(format!("stationd-iio-{}", uuid::Uuid::new_v4()));
        for (dir, name) in [("device0", "adc\n"), ("device3", "ltr308als01\n")] {
            std::fs::create_dir_all(iio.join(dir)).unwrap();
            std::fs::write(iio.join(dir).join("name"), name).unwrap();
        }
        let found = find_sensor(&iio);
        std::fs::remove_dir_all(&iio).unwrap();
        assert_eq!(found, Some(iio.join("device3").join("in_intensity_input")));
        assert_eq!(find_sensor(&iio), None);
    }

    #[test]
    fn the_fade_moves_sixty_a_second() {
        let mut f = Fade::new(165);
        f.aim(5);
        assert_eq!(f.step(at(40)), 163);
        let mut shown = 0;
        for _ in 0..100 {
            shown = f.step(at(40));
        }
        assert_eq!(shown, 5);
        assert!(!f.moving());
        f.aim(255);
        assert_eq!(f.step(at(1000)), 65);
    }
}
