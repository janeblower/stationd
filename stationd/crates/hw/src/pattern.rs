//! The stock `.led` files: a line per frame, a colour for each LED and the
//! frame's length in ms; frames after a `loop` line repeat.

use std::time::Duration;

/// Red, green, blue.
pub type Color = [u8; 3];
pub type Frame = Vec<Color>;

const GAMMA: f64 = 2.2;
/// The stock patterns draw no faster, and each frame is a write to the LEDs.
const SHORTEST_STEP: Duration = Duration::from_millis(20);

#[derive(Debug, PartialEq)]
pub struct Pattern {
    frames: Vec<(Frame, Duration)>,
    looped: Option<usize>,
}

impl Pattern {
    pub fn parse(text: &str, leds: usize) -> Option<Self> {
        let mut frames = Vec::new();
        let mut looped = None;
        let mut gamma = false;
        let mut smooth: u8 = 0;
        for line in text.lines() {
            let words: Vec<&str> = line.split_whitespace().collect();
            match words.as_slice() {
                [] | ["no_size_optimization"] => {}
                [comment, ..] if comment.starts_with('#') => {}
                ["gammacorrection"] => gamma = true,
                ["smooth", n] => smooth = n.parse().unwrap_or(0),
                ["loop"] => looped = Some(frames.len()),
                ["rotate", colors @ .., ms] => {
                    let mut frame = still(colors, leds, gamma)?;
                    let dur = millis(ms)?;
                    for _ in 0..leds {
                        push_smoothed(&mut frames, frame.clone(), dur, smooth);
                        frame.rotate_right(1);
                    }
                }
                ["gradient", led1, color1, led2, color2, ms] => {
                    let from = (led1.parse().ok()?, color(color1, gamma)?);
                    let to = (led2.parse().ok()?, color(color2, gamma)?);
                    push_smoothed(&mut frames, gradient(leds, from, to), millis(ms)?, smooth);
                }
                [colors @ .., ms] => {
                    push_smoothed(
                        &mut frames,
                        still(colors, leds, gamma)?,
                        millis(ms)?,
                        smooth,
                    );
                }
            }
        }
        let looped = looped.filter(|at| *at < frames.len());
        (!frames.is_empty()).then_some(Self { frames, looped })
    }

    pub fn frames(&self) -> &[(Frame, Duration)] {
        &self.frames
    }

    /// The frame `n` steps in, `None` past the end of one that does not loop.
    pub fn frame(&self, n: usize) -> Option<&(Frame, Duration)> {
        let len = self.frames.len();
        let at = match self.looped {
            Some(from) if n >= len => from + (n - len) % (len - from),
            _ => n,
        };
        self.frames.get(at)
    }
}

/// `RRGGBB`.
pub fn color(text: &str, gamma: bool) -> Option<Color> {
    if text.len() != 6 {
        return None;
    }
    let [_, rgb @ ..] = u32::from_str_radix(text, 16).ok()?.to_be_bytes();
    let corrected = |v: u8| ((f64::from(v) / 255.0).powf(GAMMA) * 255.0).round() as u8;
    Some(if gamma { rgb.map(corrected) } else { rgb })
}

fn still(colors: &[&str], leds: usize, gamma: bool) -> Option<Frame> {
    if colors.len() != leds {
        return None;
    }
    colors.iter().map(|c| color(c, gamma)).collect()
}

fn millis(text: &str) -> Option<Duration> {
    text.parse().ok().map(Duration::from_millis)
}

/// Appends `target`, reached from the frame before it in `smooth` even steps
/// that together last as long as it.
fn push_smoothed(frames: &mut Vec<(Frame, Duration)>, target: Frame, dur: Duration, smooth: u8) {
    let fitting = dur.as_millis() / SHORTEST_STEP.as_millis();
    let steps = u32::from(smooth).min(u32::try_from(fitting).unwrap_or(u32::MAX));
    let Some((prev, _)) = frames.last().filter(|_| steps > 1).cloned() else {
        frames.push((target, dur));
        return;
    };
    for step in 1..=steps {
        let t = f64::from(step) / f64::from(steps);
        let mixed = prev.iter().zip(&target).map(|(a, b)| mix(*a, *b, t));
        frames.push((mixed.collect(), dur / steps));
    }
}

fn mix(a: Color, b: Color, t: f64) -> Color {
    std::array::from_fn(|i| (f64::from(a[i]) * (1.0 - t) + f64::from(b[i]) * t).round() as u8)
}

/// Flat outside of the two LEDs, linear between them.
fn gradient(leds: usize, from: (usize, Color), to: (usize, Color)) -> Frame {
    let (first, last) = if from.0 <= to.0 {
        (from, to)
    } else {
        (to, from)
    };
    let span = (last.0 - first.0).max(1) as f64;
    (0..leds)
        .map(|led| {
            let t = (led.clamp(first.0, last.0) - first.0) as f64 / span;
            mix(first.1, last.1, t)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pattern_goes_round_from_its_loop_line() {
        let text = "no_size_optimization\nsmooth 1\n000000 000000 20\nloop\n370fff 0000ff 20\nbf0000 000000 40\n";
        let p = Pattern::parse(text, 2).unwrap();
        let ms = Duration::from_millis;
        assert_eq!(p.frame(0).unwrap().0, [[0; 3]; 2]);
        let second = (vec![[0x37, 0x0f, 0xff], [0, 0, 0xff]], ms(20));
        assert_eq!(p.frame(1), Some(&second));
        assert_eq!(p.frame(2), Some(&(vec![[0xbf, 0, 0], [0; 3]], ms(40))));
        assert_eq!(p.frame(3), Some(&second));

        let once = Pattern::parse("010203 20", 1).unwrap();
        assert_eq!(once.frame(1), None);
        for bad in ["loop\n", "000000 20\n", "zz0000 000000 20\n"] {
            assert_eq!(Pattern::parse(bad, 2), None, "{bad}");
        }
    }

    #[test]
    fn hints_gamma_gradients_and_rotation_are_understood() {
        let timer = "loop\r\ngammacorrection\r\n# divider\r\ngradient 0 000000 1 000000 180\r\n\
                     smooth 0\r\ngradient 0 00ff45 1 00ff45 131\r\n";
        let p = Pattern::parse(timer, 3).unwrap();
        assert_eq!(p.frame(0).unwrap().1, Duration::from_millis(180));
        assert_eq!(p.frame(1).unwrap().0, [[0, 255, 14]; 3]);
        assert_eq!(p.frame(2), p.frame(0));

        let mixed = |line| Pattern::parse(line, 3).unwrap().frame(0).unwrap().0.clone();
        let falling = [[200, 0, 0], [100, 0, 0], [0, 0, 0]];
        assert_eq!(mixed("gradient 0 c80000 2 000000 20"), falling);
        assert_eq!(mixed("gradient 2 000000 0 c80000 20"), falling);

        let r = Pattern::parse("rotate ff0000 00ff00 0000ff 200", 3).unwrap();
        let red = |n: usize| r.frame(n).unwrap().0.iter().position(|c| *c == [255, 0, 0]);
        assert_eq!([red(0), red(1), red(2)], [Some(0), Some(1), Some(2)]);
        assert_eq!(r.frames().len(), 3);

        let smooth = "000000 100\nsmooth 4\n640000 80\nsmooth 0\nc80000 40\n";
        let s = Pattern::parse(smooth, 1).unwrap();
        let reds: Vec<u8> = s.frames().iter().map(|(f, _)| f[0][0]).collect();
        assert_eq!(reds, [0, 25, 50, 75, 100, 200]);
        assert_eq!(s.frames()[1].1, Duration::from_millis(20));
        let dense = Pattern::parse("000000 20\nsmooth 200\n640000 131\n", 1).unwrap();
        assert_eq!(dense.frames().len(), 1 + 6);
    }
}
