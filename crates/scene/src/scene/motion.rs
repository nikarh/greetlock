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
