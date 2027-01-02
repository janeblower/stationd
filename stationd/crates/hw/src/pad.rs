//! What touches of the pad mean. Pure: the time comes with each touch, and
//! what is due later is done by [`Pad::tick`].

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use crate::Act;

/// A held volume key repeats after this, then every [`REPEAT_EVERY`].
const REPEAT_DELAY: Duration = Duration::from_millis(400);
const REPEAT_EVERY: Duration = Duration::from_millis(150);
/// Enough to go from silent to loudest; a lost release stops there.
const REPEATS: usize = 10;
/// The action button held this long asks for the setup network, as on the
/// stock speaker.
const SETUP_HOLD: Duration = Duration::from_secs(5);
/// More touches than this within the window are noise of the sensor.
const FLOOD: usize = 10;
const FLOOD_WINDOW: Duration = Duration::from_secs(1);
const BOUNCE: Duration = Duration::from_millis(50);
/// The longest pause between the touches of one gesture.
const NEXT_TOUCH: Duration = Duration::from_millis(250);
/// Longer than a gesture waits for its next touch.
const TAP_WAIT: Duration = Duration::from_millis(300);
/// Touches this soon after a swipe are its end.
const AFTER_SWIPE: Duration = Duration::from_millis(300);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Touch {
    /// One step up or down.
    Volume(i8),
    VolumeReleased,
    Action,
    ActionReleased,
}

struct Repeat {
    at: Instant,
    step: i8,
    left: usize,
}

#[derive(Default)]
pub struct Pad {
    gestures: bool,
    recent: VecDeque<Instant>,
    /// Last accepted press per physical key (Vol-, Action, Vol+), so brisk
    /// swipes across adjacent keys are not dropped as single-key bounce.
    accepted: [Option<Instant>; 3],
    /// The touches of what may become a gesture, and when the last one came.
    touches: Vec<Touch>,
    touched: Option<Instant>,
    quiet_until: Option<Instant>,
    repeat: Option<Repeat>,
    setup: Option<Instant>,
    /// A tap that takes effect only once no gesture came of it.
    tap: Option<Instant>,
}

impl Pad {
    pub fn new(gestures: bool) -> Self {
        Self {
            gestures,
            ..Self::default()
        }
    }

    pub fn event(&mut self, touch: Touch, playing: bool, now: Instant) -> Vec<Act> {
        match touch {
            Touch::VolumeReleased => self.repeat = None,
            Touch::ActionReleased => self.setup = None,
            Touch::Volume(_) | Touch::Action if self.real(touch, now) => {
                return self.press(touch, self.gestures && playing, now);
            }
            Touch::Volume(_) | Touch::Action => {}
        }
        Vec::new()
    }

    fn press(&mut self, touch: Touch, gestures: bool, now: Instant) -> Vec<Act> {
        if gestures && let Some(acts) = self.gesture(touch, now) {
            (self.repeat, self.setup, self.tap) = (None, None, None);
            return acts;
        }
        if let Touch::Volume(step) = touch {
            self.repeat = Some(Repeat {
                at: now + REPEAT_DELAY,
                step,
                left: REPEATS,
            });
            return vec![Act::Volume(step)];
        }
        self.setup = Some(now + SETUP_HOLD);
        if gestures {
            self.tap = Some(now + TAP_WAIT);
            return Vec::new();
        }
        vec![Act::Action]
    }

    /// What `touch` completes: a swipe over the three keys or a double tap.
    fn gesture(&mut self, touch: Touch, now: Instant) -> Option<Vec<Act>> {
        let last = self.touched.replace(now);
        if last.is_none_or(|at| now.saturating_duration_since(at) > NEXT_TOUCH) {
            self.touches.clear();
        }
        self.touches.push(touch);
        let (acts, swipe) = match self.touches[..] {
            [.., Touch::Volume(-1), Touch::Action, Touch::Volume(1)] => {
                (vec![Act::VolumeBack, Act::Next], true)
            }
            [.., Touch::Volume(1), Touch::Action, Touch::Volume(-1)] => {
                (vec![Act::VolumeBack, Act::Previous], true)
            }
            [.., Touch::Action, Touch::Action] => (vec![Act::Next], false),
            _ => return None,
        };
        self.touches.clear();
        if swipe {
            self.quiet_until = Some(now + AFTER_SWIPE);
        }
        Some(acts)
    }

    /// When [`Pad::tick`] has something to do.
    pub fn due(&self) -> Option<Instant> {
        let repeat = self.repeat.as_ref().map(|r| r.at);
        [repeat, self.setup, self.tap].into_iter().flatten().min()
    }

    pub fn tick(&mut self, now: Instant) -> Vec<Act> {
        let mut acts = Vec::new();
        if let Some(repeat) = self.repeat.take_if(|r| r.at <= now) {
            acts.push(Act::Volume(repeat.step));
            self.repeat = (repeat.left > 1).then(|| Repeat {
                at: now + REPEAT_EVERY,
                left: repeat.left - 1,
                ..repeat
            });
        }
        if self.tap.take_if(|at| *at <= now).is_some() {
            acts.push(Act::Action);
        }
        if self.setup.take_if(|at| *at <= now).is_some() {
            acts.push(Act::SetupHeld);
        }
        acts
    }

    /// Whether a person touched the pad, and not a bounce, a flood or the end
    /// of a swipe.
    fn real(&mut self, touch: Touch, now: Instant) -> bool {
        let within = |at: Instant, span| now.saturating_duration_since(at) < span;
        self.recent.retain(|at| within(*at, FLOOD_WINDOW));
        self.recent.push_back(now);
        if self.quiet_until.is_some_and(|until| now < until) {
            return false;
        }
        let slot = match touch {
            Touch::Volume(step) if step < 0 => 0,
            Touch::Action => 1,
            _ => 2,
        };
        let noise =
            self.recent.len() > FLOOD || self.accepted[slot].is_some_and(|at| within(at, BOUNCE));
        if !noise {
            self.accepted[slot] = Some(now);
        }
        !noise
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const UP: Touch = Touch::Volume(1);
    const DOWN: Touch = Touch::Volume(-1);

    /// Does the touches and what is due between them; `(ms, act)` of each act.
    fn play(gestures: bool, playing: bool, touches: &[(u64, Touch)], till: u64) -> Vec<(u64, Act)> {
        let start = Instant::now();
        let mut pad = Pad::new(gestures);
        let mut touches = touches.iter().peekable();
        let mut done = Vec::new();
        loop {
            let due = pad.due().map(|at| (at - start).as_millis() as u64);
            let next = touches.peek().map(|(at, _)| *at);
            let Some(ms) = due.into_iter().chain(next).min().filter(|ms| *ms <= till) else {
                return done;
            };
            let now = start + Duration::from_millis(ms);
            let mut acts = pad.tick(now);
            if let Some((_, touch)) = touches.next_if(|(at, _)| *at == ms) {
                acts.extend(pad.event(*touch, playing, now));
            }
            done.extend(acts.into_iter().map(|act| (ms, act)));
        }
    }

    #[test]
    fn a_held_volume_key_repeats_until_let_go() {
        let up = Act::Volume(1);
        let held = [(0, UP), (600, Touch::VolumeReleased)];
        assert_eq!(
            play(false, true, &held, 9_000),
            [(0, up), (400, up), (550, up)]
        );
        let lost = play(false, false, &[(0, DOWN)], 9_000);
        assert_eq!(lost.len(), 1 + REPEATS, "a lost release");
    }

    #[test]
    fn the_action_button_acts_at_once_and_held_asks_for_the_setup() {
        let held = play(true, false, &[(0, Touch::Action)], 9_000);
        assert_eq!(held, [(0, Act::Action), (5_000, Act::SetupHeld)]);
        let short = [(0, Touch::Action), (4_900, Touch::ActionReleased)];
        assert_eq!(play(true, false, &short, 9_000), [(0, Act::Action)]);
    }

    #[test]
    fn swipes_and_double_taps_change_the_track_and_nothing_else() {
        let swipe = [(0, DOWN), (80, Touch::Action), (160, UP), (300, UP)];
        let next = [
            (0, Act::Volume(-1)),
            (160, Act::VolumeBack),
            (160, Act::Next),
        ];
        assert_eq!(
            play(true, true, &swipe, 9_000),
            next,
            "its end is not a touch"
        );

        let back = [(0, UP), (70, Touch::Action), (140, DOWN)];
        let acts = play(true, true, &back, 9_000);
        assert_eq!(acts[1..], [(140, Act::VolumeBack), (140, Act::Previous)]);

        // A brisk swipe (<50 ms between adjacent keys) is not dropped as bounce,
        // and a touch suppressed during AFTER_SWIPE does not poison the next touch.
        let brisk = [
            (0, DOWN),
            (30, Touch::Action),
            (60, UP),
            (340, UP),
            (365, UP),
            (380, Touch::VolumeReleased),
        ];
        assert_eq!(
            play(true, true, &brisk, 9_000),
            [
                (0, Act::Volume(-1)),
                (60, Act::VolumeBack),
                (60, Act::Next),
                (365, Act::Volume(1)),
            ]
        );

        let twice = [(0, Touch::Action), (180, Touch::Action)];
        assert_eq!(play(true, true, &twice, 9_000), [(180, Act::Next)]);
        let slow = [
            (0, Touch::Action),
            (260, Touch::Action),
            (270, Touch::ActionReleased),
        ];
        assert_eq!(play(true, true, &slow, 9_000), [(560, Act::Action)]);
    }

    #[test]
    fn a_tap_over_music_waits_for_the_gesture_it_may_begin() {
        let tap = [(0, Touch::Action), (100, Touch::ActionReleased)];
        assert_eq!(play(true, true, &tap, 9_000), [(300, Act::Action)]);
        assert_eq!(play(false, true, &tap, 9_000), [(0, Act::Action)]);
        let quiet = [
            (0, Touch::Action),
            (180, Touch::Action),
            (200, Touch::ActionReleased),
        ];
        let acts = play(true, false, &quiet, 9_000);
        assert_eq!(
            acts,
            [(0, Act::Action), (180, Act::Action)],
            "no music, no gestures"
        );
    }

    #[test]
    fn bounces_and_floods_are_dropped() {
        let tap = |ms| [(ms, UP), (ms + 1, Touch::VolumeReleased)];
        let bounce: Vec<_> = [0, 20, 100].into_iter().flat_map(tap).collect();
        let up = Act::Volume(1);
        assert_eq!(play(false, false, &bounce, 9_000), [(0, up), (100, up)]);

        let flood: Vec<_> = (0..20)
            .map(|i| i * 60)
            .chain([3_000])
            .flat_map(tap)
            .collect();
        let acts = play(false, false, &flood, 9_000);
        assert_eq!(acts.len(), FLOOD + 1);
        assert_eq!(acts.last(), Some(&(3_000, up)));
    }
}
