//! The pointer: where it is, and its picture.
#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]

use std::rc::Rc;

use greetlock_render::{Bitmap, Op, Pixels, Rect};
use greetlock_scene::scene::Size;

/// The outline of the arrow in a square of 24, its tip at the top left. Around it is a white edge.
const ARROW: [(f32, f32); 7] = [
    (1.5, 1.5),
    (1.5, 18.5),
    (5.6, 14.8),
    (8.4, 21.2),
    (11.2, 20.0),
    (8.5, 13.8),
    (14.0, 13.6),
];
const SIZE: u32 = 24;
const EDGE: f32 = 1.2;

pub struct Cursor {
    screens: Vec<Size>,
    /// The number of the screen, and where on it
    at: (usize, f32, f32),
    visible: bool,
    /// For each scale that was needed
    pictures: Vec<(f32, Rc<Bitmap>)>,
}

impl Cursor {
    pub fn new() -> Self {
        Self {
            screens: Vec::new(),
            at: (0, 0.0, 0.0),
            visible: false,
            pictures: Vec::new(),
        }
    }

    /// From left to right.
    pub fn set_screens(&mut self, screens: Vec<Size>) {
        let first = self.screens.is_empty();
        self.screens = screens;
        let known = self.screens.get(self.at.0);
        match (known, self.screens.first()) {
            (Some(size), _) if !first => {
                self.at.1 = self.at.1.min(size.width as f32 - 1.0);
                self.at.2 = self.at.2.min(size.height as f32 - 1.0);
            }
            (_, Some(size)) => {
                self.at = (0, size.width as f32 / 2.0, size.height as f32 / 2.0);
            }
            (_, None) => self.at = (0, 0.0, 0.0),
        }
    }

    pub fn at(&self) -> (usize, f32, f32) {
        self.at
    }

    /// The place on the first screen for one between 0 and 1.
    pub fn place(&self, (x, y): (f32, f32)) -> (usize, f32, f32) {
        let size = self.screens.first();
        let (width, height) = size.map_or((0.0, 0.0), |s| (s.width as f32, s.height as f32));
        (0, x * width, y * height)
    }

    pub fn moved_to(&mut self, to: (f32, f32)) {
        self.at = self.place(to);
    }

    pub fn moved(&mut self, (x, y): (f32, f32)) {
        let Some(size) = self.screens.get(self.at.0) else {
            return;
        };
        let (number, old_x, old_y) = self.at;
        let to = (old_x + x * size.scale, old_y + y * size.scale);
        let width = size.width as f32;
        let beside = if to.0 < 0.0 {
            number.checked_sub(1)
        } else if to.0 >= width {
            Some(number + 1)
        } else {
            None
        };
        let beside = beside.and_then(|number| Some((number, *self.screens.get(number)?)));
        let (number, size, x) = match beside {
            // In at the side where it went out, as high as it was
            Some((next, size)) if next < number => (next, size, size.width as f32 - 1.0),
            Some((next, size)) => (next, size, 0.0),
            None => (number, *size, to.0),
        };
        self.at = (
            number,
            x.clamp(0.0, size.width as f32 - 1.0),
            to.1.clamp(0.0, size.height as f32 - 1.0),
        );
    }

    pub fn show(&mut self) {
        self.visible = true;
    }

    pub fn hide(&mut self) {
        self.visible = false;
    }

    /// Its picture, if it is on this screen.
    pub fn on(&mut self, screen: usize) -> Option<Op> {
        let (number, x, y) = self.at;
        if !self.visible || number != screen {
            return None;
        }
        let scale = self.screens.get(screen)?.scale;
        let same = |(s, _): &&(f32, Rc<Bitmap>)| (*s - scale).abs() < f32::EPSILON;
        let bitmap = if let Some((_, bitmap)) = self.pictures.iter().find(same) {
            bitmap.clone()
        } else {
            let bitmap = Rc::new(Bitmap::from(arrow(scale)));
            self.pictures.push((scale, bitmap.clone()));
            bitmap
        };
        let (width, height) = bitmap.size();
        // The tip is where it points
        let (x, y) = (x - ARROW[0].0 * scale, y - ARROW[0].1 * scale);
        Some(Op::Image {
            bitmap,
            rect: Rect::new(x.round(), y.round(), width, height),
            radius: 0.0,
            opacity: 1.0,
            clip: None,
        })
    }
}

/// Black, with a white edge.
fn arrow(scale: f32) -> Pixels {
    let size = (SIZE as f32 * scale).ceil() as u32;
    let mut data = Vec::with_capacity(size as usize * size as usize * 4);
    for y in 0..size {
        for x in 0..size {
            let at = ((x as f32 + 0.5) / scale, (y as f32 + 0.5) / scale);
            let distance = distance(at);
            // How much of the pixel is inside of an outline this far out
            let inside = |edge: f32| ((edge - distance) * scale + 0.5).clamp(0.0, 1.0);
            let (all, black) = (inside(EDGE), inside(0.0));
            let byte = |part: f32| (part * 255.0).round() as u8;
            let light = byte((all - black).max(0.0));
            data.extend([light, light, light, byte(all)]);
        }
    }
    Pixels {
        width: size,
        height: size,
        data,
    }
}

/// To the outline of the arrow, negative inside of it.
fn distance((x, y): (f32, f32)) -> f32 {
    let ends = ARROW.iter().zip(ARROW.iter().cycle().skip(1));
    let mut nearest = f32::MAX;
    let mut inside = false;
    for ((ax, ay), (bx, by)) in ends {
        let (dx, dy) = (bx - ax, by - ay);
        let along = ((x - ax) * dx + (y - ay) * dy) / (dx * dx + dy * dy);
        let along = along.clamp(0.0, 1.0);
        let (px, py) = (x - (ax + dx * along), y - (ay + dy * along));
        nearest = nearest.min(px.hypot(py));
        if (*ay > y) != (*by > y) && x < dx * (y - ay) / dy + ax {
            inside = !inside;
        }
    }
    if inside { -nearest } else { nearest }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn size(width: u32, height: u32, scale: f32) -> Size {
        Size {
            width,
            height,
            scale,
        }
    }

    #[test]
    fn moves_from_screen_to_screen() {
        let mut cursor = Cursor::new();
        cursor.moved((5.0, 5.0));
        cursor.set_screens(vec![size(100, 100, 1.0), size(400, 50, 2.0)]);
        assert_eq!(cursor.at(), (0, 50.0, 50.0));
        cursor.moved((40.0, 40.0));
        assert_eq!(cursor.at(), (0, 90.0, 90.0));
        cursor.moved((20.0, 0.0));
        // Lower than the other one is high
        assert_eq!(cursor.at(), (1, 0.0, 49.0));
        cursor.moved((10.0, -10.0));
        assert_eq!(cursor.at(), (1, 20.0, 29.0));
        cursor.moved((-20.0, 0.0));
        assert_eq!(cursor.at(), (0, 99.0, 29.0));
        cursor.moved((-500.0, -500.0));
        assert_eq!(cursor.at(), (0, 0.0, 0.0));
        cursor.moved((5000.0, 0.0));
        cursor.set_screens(vec![size(100, 100, 1.0)]);
        assert_eq!(cursor.at(), (0, 50.0, 50.0), "its screen is gone");
    }

    #[test]
    fn an_arrow() {
        for scale in [1.0, 1.5, 2.0] {
            let Pixels { width, data, .. } = arrow(scale);
            let pixel = |x: f32, y: f32| {
                let at = ((y * scale) as usize * width as usize + (x * scale) as usize) * 4;
                [data[at], data[at + 3]]
            };
            assert_eq!(pixel(4.0, 10.0), [0, 255], "inside at {scale}");
            assert_eq!(pixel(20.0, 4.0), [0, 0], "outside at {scale}");
            assert!(data.chunks(4).all(|p| p[0] <= p[3]), "premultiplied");
            assert!(data.chunks(4).any(|p| p[0] > 200), "a white edge");
        }
    }
}
