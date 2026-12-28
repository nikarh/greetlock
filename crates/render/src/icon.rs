//! A few icons, made of lines and circles, so that they are sharp in all sizes and there are no files to read.

use std::f32::consts::PI;

use serde::{Deserialize, Serialize};

use crate::style::Color;
use crate::{Bitmap, Pixels};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Icon {
    PowerOff,
    Reboot,
    Suspend,
    Submit,
    CapsLock,
    Check,
    Previous,
    Next,
    Lock,
    Keyboard,
}

/// In a square of 24. Angles are in turns, clockwise from the right.
enum Part {
    Line((f32, f32), (f32, f32)),
    /// Center, radius, where it starts and how far it goes
    Arc((f32, f32), f32, f32, f32),
    /// What is in the first circle, but not in the second one
    Moon((f32, f32), f32, (f32, f32), f32),
    /// Filled, between two corners. The thickness of the lines goes around it and makes it round.
    Block((f32, f32), (f32, f32)),
}

const SIZE: f32 = 24.0;

impl Icon {
    /// And how thick the lines are.
    fn parts(self) -> (&'static [Part], f32) {
        use Part::{Arc, Block, Line, Moon};
        match self {
            Self::PowerOff => (
                &[
                    Line((12.0, 3.0), (12.0, 11.5)),
                    Arc((12.0, 12.8), 8.0, -0.135, 0.77),
                ],
                2.0,
            ),
            Self::Reboot => (
                &[
                    Arc((12.0, 12.5), 8.2, 0.055, 0.885),
                    Line((19.8, 4.4), (19.8, 9.4)),
                    Line((19.8, 9.4), (14.8, 9.4)),
                ],
                2.0,
            ),
            Self::Suspend => (&[Moon((11.5, 12.5), 8.6, (16.0, 8.6), 7.4)], 0.0),
            Self::Submit => (
                &[
                    Line((4.5, 12.0), (19.0, 12.0)),
                    Line((13.0, 6.0), (19.0, 12.0)),
                    Line((13.0, 18.0), (19.0, 12.0)),
                ],
                2.6,
            ),
            Self::CapsLock => (
                &[
                    Line((12.0, 3.0), (4.0, 11.0)),
                    Line((4.0, 11.0), (8.5, 11.0)),
                    Line((8.5, 11.0), (8.5, 15.5)),
                    Line((8.5, 15.5), (15.5, 15.5)),
                    Line((15.5, 15.5), (15.5, 11.0)),
                    Line((15.5, 11.0), (20.0, 11.0)),
                    Line((20.0, 11.0), (12.0, 3.0)),
                    Line((8.5, 20.0), (15.5, 20.0)),
                ],
                1.8,
            ),
            Self::Check => (
                &[
                    Line((5.5, 12.8), (10.2, 17.4)),
                    Line((10.2, 17.4), (18.5, 7.2)),
                ],
                3.2,
            ),
            Self::Lock => (
                &[
                    Arc((12.0, 7.6), 4.2, 0.5, 0.5),
                    Line((7.8, 7.6), (7.8, 11.0)),
                    Line((16.2, 7.6), (16.2, 11.0)),
                    Block((6.2, 11.8), (17.8, 19.0)),
                ],
                2.2,
            ),
            Self::Keyboard => (
                &[
                    Line((3.0, 5.8), (21.0, 5.8)),
                    Line((21.0, 5.8), (21.0, 18.2)),
                    Line((21.0, 18.2), (3.0, 18.2)),
                    Line((3.0, 18.2), (3.0, 5.8)),
                    Line((6.9, 9.9), (7.1, 9.9)),
                    Line((10.2, 9.9), (10.4, 9.9)),
                    Line((13.6, 9.9), (13.8, 9.9)),
                    Line((16.9, 9.9), (17.1, 9.9)),
                    Line((8.4, 14.2), (15.6, 14.2)),
                ],
                1.7,
            ),
            Self::Previous => (
                &[
                    Line((14.5, 5.5), (8.0, 12.0)),
                    Line((8.0, 12.0), (14.5, 18.5)),
                ],
                2.8,
            ),
            Self::Next => (
                &[
                    Line((9.5, 5.5), (16.0, 12.0)),
                    Line((16.0, 12.0), (9.5, 18.5)),
                ],
                2.8,
            ),
        }
    }

    /// In a square of so many pixels.
    #[must_use]
    pub fn draw(self, size: u32, color: Color) -> Bitmap {
        let (parts, thickness) = self.parts();
        let scale = size as f32 / SIZE;
        let mut data = Vec::with_capacity(size as usize * size as usize * 4);
        for y in 0..size {
            for x in 0..size {
                let at = ((x as f32 + 0.5) / scale, (y as f32 + 0.5) / scale);
                let nearest = parts
                    .iter()
                    .map(|part| part.distance(at))
                    .fold(f32::MAX, f32::min);
                let inside = ((thickness / 2.0 - nearest) * scale + 0.5).clamp(0.0, 1.0);
                let alpha = inside * color.a;
                let byte = |part: f32| (part * alpha * 255.0).round() as u8;
                data.extend([byte(color.r), byte(color.g), byte(color.b), byte(1.0)]);
            }
        }
        Bitmap::from(Pixels {
            width: size,
            height: size,
            data,
        })
    }
}

impl Part {
    /// To its middle for lines, to its edge for what is filled: negative inside.
    fn distance(&self, (x, y): (f32, f32)) -> f32 {
        match *self {
            Self::Line((ax, ay), (bx, by)) => {
                let (dx, dy) = (bx - ax, by - ay);
                let along = ((x - ax) * dx + (y - ay) * dy) / (dx * dx + dy * dy);
                let along = along.clamp(0.0, 1.0);
                (x - ax - dx * along).hypot(y - ay - dy * along)
            }
            Self::Arc((cx, cy), radius, start, length) => {
                let turn = ((y - cy).atan2(x - cx) / (2.0 * PI) - start).rem_euclid(1.0);
                if turn <= length {
                    return ((x - cx).hypot(y - cy) - radius).abs();
                }
                let end = |turn: f32| {
                    let (sin, cos) = (turn * 2.0 * PI).sin_cos();
                    (x - cx - radius * cos).hypot(y - cy - radius * sin)
                };
                end(start).min(end(start + length))
            }
            Self::Moon((ax, ay), a, (bx, by), b) => {
                let (all, cut) = ((x - ax).hypot(y - ay) - a, (x - bx).hypot(y - by) - b);
                all.max(-cut)
            }
            Self::Block((left, top), (right, bottom)) => {
                let (dx, dy) = ((left - x).max(x - right), (top - y).max(y - bottom));
                dx.max(0.0).hypot(dy.max(0.0)) + dx.max(dy).min(0.0)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn are_inside_of_their_square() {
        let white = Color::new(255, 255, 255, 255);
        for icon in [
            Icon::PowerOff,
            Icon::Reboot,
            Icon::Suspend,
            Icon::Submit,
            Icon::CapsLock,
            Icon::Check,
            Icon::Previous,
            Icon::Next,
            Icon::Lock,
            Icon::Keyboard,
        ] {
            for size in [12_usize, 24, 61] {
                let bitmap = icon.draw(size as u32, white);
                let pixels = bitmap.pixels();
                let alpha = |x: usize, y: usize| pixels[(y * size + x) * 4 + 3];
                let edge = (0..size).flat_map(|i| [(i, 0), (0, i), (i, size - 1), (size - 1, i)]);
                assert!(edge.clone().all(|(x, y)| alpha(x, y) < 128), "{icon:?}");
                let full = pixels.chunks(4).filter(|p| p[3] > 100).count();
                assert!(full > size, "{icon:?} at {size}: {full}");
            }
        }
    }

    #[test]
    fn the_lock_has_no_gaps() {
        let white = Color::new(255, 255, 255, 255);
        for size in 12..100_usize {
            let bitmap = Icon::Lock.draw(size as u32, white);
            let pixels = bitmap.pixels();
            for y in size * 12 / 24 + 1..size * 19 / 24 {
                for x in size * 7 / 24 + 1..size * 17 / 24 {
                    assert_eq!(pixels[(y * size + x) * 4 + 3], 255, "{x} {y} of {size}");
                }
            }
        }
    }
}
