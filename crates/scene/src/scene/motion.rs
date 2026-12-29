//! How things move.

use std::time::{Duration, Instant};

use crate::config::{Animation, Gradient};

/// A value on its way to another one.
#[derive(Debug, Clone)]
pub struct Tween<T> {
    from: T,
    to: T,
    start: Option<Instant>,
}

pub trait Mix: Copy + PartialEq {
    fn mix(&self, other: &Self, t: f32) -> Self;
}

impl Mix for f32 {
    fn mix(&self, other: &Self, t: f32) -> Self {
        self + (other - self) * t
    }
}

impl Mix for Gradient {
    fn mix(&self, other: &Self, t: f32) -> Self {
        Gradient::mix(self, other, t)
    }
}

impl<T: Mix> Tween<T> {
    pub fn new(value: T) -> Self {
        Self {
            from: value,
            to: value,
            start: None,
        }
    }

    /// Starts from where it is now when there is a new target. The second value says whether it is still moving.
    pub fn to(&mut self, target: T, animation: Animation, now: Instant) -> (T, bool) {
        if self.to != target {
            self.from = self.value(animation, now).0;
            self.to = target;
            self.start = Some(now);
        }
        let (value, moving) = self.value(animation, now);
        if !moving {
            self.start = None;
        }
        (value, moving)
    }

    fn value(&self, animation: Animation, now: Instant) -> (T, bool) {
        let Some(start) = self.start else {
            return (self.to, false);
        };
        let progress = progress(animation, now.saturating_duration_since(start));
        if progress >= 1.0 {
            (self.to, false)
        } else {
            (
                self.from.mix(&self.to, ease(animation.curve, progress)),
                true,
            )
        }
    }
}

/// A number that changes again before it got there, as with a key that is held down. Each change goes its own way from start
/// to end, and they add up: starting over with each of them would never get past the slow start.
#[derive(Debug, Clone)]
pub struct Steps {
    to: f32,
    /// By how much it changed, and when. Only those that are still on their way
    changes: Vec<(f32, Instant)>,
}

impl Steps {
    pub fn new(value: f32) -> Self {
        Self {
            to: value,
            changes: Vec::new(),
        }
    }

    /// Where it is now, and whether it is still moving.
    pub fn to(&mut self, target: f32, animation: Animation, now: Instant) -> (f32, bool) {
        let change = target - self.to;
        if change != 0.0 {
            self.changes.push((change, now));
            self.to = target;
        }
        let done = |start| progress(animation, now.saturating_duration_since(start));
        self.changes.retain(|(_, start)| done(*start) < 1.0);
        let left =
            |(change, start): &(f32, Instant)| change * (1.0 - ease(animation.curve, done(*start)));
        let left: f32 = self.changes.iter().map(left).sum();
        (self.to - left, !self.changes.is_empty())
    }
}

/// How much of the time of an animation is over, from 0 to 1.
#[must_use]
pub fn progress(animation: Animation, elapsed: Duration) -> f32 {
    if animation.ms == 0 {
        return 1.0;
    }
    (elapsed.as_secs_f32() * 1000.0 / animation.ms as f32).min(1.0)
}

/// How far an animation is at a time: y at x of the cubic Bézier curve from (0, 0) to (1, 1).
#[must_use]
pub fn ease([x1, y1, x2, y2]: [f32; 4], x: f32) -> f32 {
    let at = |a: f32, b: f32, t: f32| {
        let u = 1.0 - t;
        3.0 * u * u * t * a + 3.0 * u * t * t * b + t * t * t
    };
    let (mut low, mut high) = (0.0, 1.0);
    for _ in 0..16 {
        let middle = f32::midpoint(low, high);
        if at(x1, x2, middle) < x {
            low = middle;
        } else {
            high = middle;
        }
    }
    at(y1, y2, f32::midpoint(low, high))
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOTS: Animation = Animation {
        ms: 100,
        curve: [0.25, 0.1, 0.25, 1.0],
    };

    /// Where the dots are in each frame while a key is held, which comes again 60 times a second.
    fn held(hertz: u32, frames: u32) -> Vec<(f32, f32)> {
        let start = Instant::now();
        let mut dots = Steps::new(0.0);
        (0..frames)
            .map(|frame| {
                let passed = Duration::from_secs(1) * frame / hertz;
                // Not just when a frame is drawn, where rounding would decide in which one it is
                let typed = 1.0 + (passed.as_secs_f32() * 60.0 + 0.3).floor();
                (typed, dots.to(typed, DOTS, start + passed).0)
            })
            .collect()
    }

    #[test]
    fn a_held_key_moves_evenly() {
        for hertz in [60_u16, 90, 120, 165] {
            let frames = held(hertz.into(), 200);
            for (typed, dots) in &frames {
                assert!(typed - dots < 3.5, "{hertz} Hz: at {dots} of {typed}");
            }
            // It has got going
            let after = usize::from(hertz / 8);
            let even = 60.0 / f32::from(hertz);
            for pair in frames.windows(2).skip(after) {
                let step = pair[1].1 - pair[0].1;
                assert!(
                    (step - even).abs() < even * 0.35,
                    "{hertz} Hz: a step of {step} instead of {even}"
                );
            }
        }
    }

    #[test]
    fn steps_end_where_they_should() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut dots = Steps::new(2.0);
        assert_eq!(dots.to(2.0, DOTS, start), (2.0, false));
        let (first, moving) = dots.to(3.0, DOTS, start);
        assert!((first - 2.0).abs() < 0.001 && moving);
        let (before, _) = dots.to(3.0, DOTS, at(50));
        // All of it is deleted on the way
        let (after, _) = dots.to(0.0, DOTS, at(50));
        assert!((before - after).abs() < 0.001, "it jumps");
        assert_eq!(dots.to(0.0, DOTS, at(150)), (0.0, false));
        let none = Animation { ms: 0, ..DOTS };
        assert_eq!(dots.to(5.0, none, at(151)), (5.0, false));
    }
}
