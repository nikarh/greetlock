//! Drawing. The scene says what to draw as a list of `Op`s, a painter puts them on a surface: with the GPU, or without
//! one where there is none (yet), as in a VM, with a broken driver, or early at boot.
#![forbid(unsafe_code)]
#![allow(
    clippy::cast_possible_wrap,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]

pub mod cpu;
pub mod decode;
pub mod icon;
mod parallel;
pub mod style;
pub mod text;

use std::cell::{Ref, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use zeroize::Zeroize;

use crate::style::{Blur, Color, Glow, Gradient};

/// In physical pixels, from the top left corner.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Rect {
    #[must_use]
    pub const fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    /// On whole pixels, for sharp edges and text.
    #[must_use]
    pub fn round(self) -> Self {
        Self {
            x: self.x.round(),
            y: self.y.round(),
            width: self.width.round(),
            height: self.height.round(),
        }
    }

    #[must_use]
    pub fn grow(self, by: f32) -> Self {
        Self {
            x: self.x - by,
            y: self.y - by,
            width: self.width + 2.0 * by,
            height: self.height + 2.0 * by,
        }
    }

    #[must_use]
    pub fn moved(self, x: f32, y: f32) -> Self {
        Self {
            x: self.x + x,
            y: self.y + y,
            ..self
        }
    }

    #[must_use]
    pub fn contains(self, x: f32, y: f32) -> bool {
        x >= self.x && y >= self.y && x < self.x + self.width && y < self.y + self.height
    }

    /// What is in both. Its size is negative if there is nothing.
    #[must_use]
    pub fn intersection(self, other: Self) -> Self {
        let (x, y) = (self.x.max(other.x), self.y.max(other.y));
        Self {
            x,
            y,
            width: (self.x + self.width).min(other.x + other.width) - x,
            height: (self.y + self.height).min(other.y + other.height) - y,
        }
    }

    /// Where something of this size goes to fill all of `self`, centered, with its proportions kept.
    #[must_use]
    pub fn cover(self, width: f32, height: f32) -> Self {
        self.cover_from(width, height, 0.5)
    }

    /// Larger, around a place on it.
    #[must_use]
    pub fn zoomed(self, by: f32, (x, y): (f32, f32)) -> Self {
        Self {
            x: x + (self.x - x) * by,
            y: y + (self.y - y) * by,
            width: self.width * by,
            height: self.height * by,
        }
    }

    /// As `cover`, with this part of what sticks out on the left.
    #[must_use]
    pub fn cover_from(self, width: f32, height: f32, left: f32) -> Self {
        let scale = (self.width / width).max(self.height / height);
        let (width, height) = (width * scale, height * scale);
        Self {
            x: self.x + (self.width - width) * left,
            y: self.y + (self.height - height) / 2.0,
            width,
            height,
        }
    }
}

/// The place of a background that stays where it is when it gets larger, as a part of the surface from the top left corner.
/// Below the middle, as landscapes have their horizon there.
pub const ZOOMED_AROUND: (f32, f32) = (0.5, 0.75);

/// An image in memory, from the top left corner.
pub struct Bitmap {
    /// Painters remember what they made of it by this
    id: u64,
    width: u32,
    height: u32,
    /// It is drawn smaller than it is, not pixel by pixel
    scaled: bool,
    /// Wiped in the end
    private: bool,
    pixels: RefCell<Memory>,
}

impl PartialEq for Bitmap {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

/// The bytes of a `Bitmap`.
pub enum Memory {
    /// RGBA with 8 bits each, premultiplied
    Rgba(Vec<u8>),
    /// Of the compositor, opaque and only for the GPU: 4 bytes per pixel, and which of them are red, green and blue
    Shared(Box<dyn AsRef<[u8]>>, [usize; 3]),
}

/// What another thread can hand over.
pub struct Pixels {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

impl Pixels {
    /// The square in the middle, no larger than this.
    #[must_use]
    pub fn square(&self, most: u32) -> Self {
        let side = self.width.min(self.height);
        let (left, top) = ((self.width - side) / 2, (self.height - side) / 2);
        let size = side.min(most);
        let step = f64::from(side) / f64::from(size.max(1));
        // Which pixels go into one of the new ones, and how much of each
        let parts = |i: u32, offset: u32| {
            let (from, to) = (f64::from(i) * step, f64::from(i + 1) * step);
            let last = (to.ceil() as u32).min(side);
            (from as u32..last).map(move |at| {
                let part = to.min(f64::from(at) + 1.0) - from.max(f64::from(at));
                ((at + offset) as usize, (part / step) as f32)
            })
        };
        let mut data = vec![0; size as usize * size as usize * 4];
        let threads = parallel::threads_for(side as usize * side as usize);
        let line = size.max(1) as usize * 4;
        parallel::in_parts(&mut data, line * 8, threads, |i, rows| {
            let mut sums = vec![[0.0_f32; 4]; side as usize];
            for (y, out) in (i as u32 * 8..).zip(rows.chunks_mut(line)) {
                // First down, along whole rows, and then along the sums
                sums.fill([0.0; 4]);
                for (row, high) in parts(y, top) {
                    let start = (row * self.width as usize + left as usize) * 4;
                    let pixels = self.data.get(start..start + side as usize * 4);
                    let pixels = pixels.unwrap_or_default().as_chunks::<4>().0;
                    for (sum, pixel) in sums.iter_mut().zip(pixels) {
                        for (sum, channel) in sum.iter_mut().zip(pixel) {
                            *sum += f32::from(*channel) * high;
                        }
                    }
                }
                for (x, out) in (0..size).zip(out.as_chunks_mut::<4>().0) {
                    let mut all = [0.0_f32; 4];
                    for (column, wide) in parts(x, 0) {
                        let sum = sums.get(column).copied().unwrap_or_default();
                        for (all, sum) in all.iter_mut().zip(sum) {
                            *all += sum * wide;
                        }
                    }
                    *out = all.map(|c| c.round().min(255.0) as u8);
                }
            }
        });
        Self {
            width: size,
            height: size,
            data,
        }
    }

    /// Colors that run over all of it, and lights on them. With so few steps between the colors that they would show as
    /// stripes, so each pixel is a bit off.
    #[must_use]
    pub fn gradient((width, height): (u32, u32), gradient: &Gradient, glow: &[Glow]) -> Self {
        /// It is worked out for every so many pixels, and even in between
        const CELL: u32 = 8;
        /// In an order that the eye doesn't find
        const OFF: [[f32; 4]; 4] = [
            [0.0, 8.0, 2.0, 10.0],
            [12.0, 4.0, 14.0, 6.0],
            [3.0, 11.0, 1.0, 9.0],
            [15.0, 7.0, 13.0, 5.0],
        ];
        let colors = Mixed::new(gradient, glow, height as f32 / width.max(1) as f32);
        let line = |row: u32| -> Vec<[f32; 4]> {
            let y = (row * CELL) as f32 / height as f32;
            let columns = 0..=width.div_ceil(CELL);
            let at = |column| {
                let [r, g, b] = colors.at((column * CELL) as f32 / width as f32, y);
                [r, g, b, 255.0]
            };
            columns.map(at).collect()
        };
        let part = |i: u32| (i as f32 + 0.5) / CELL as f32;
        let mut data = vec![0; width as usize * height as usize * 4];
        let threads = parallel::threads_for(width as usize * height as usize);
        let line_length = width.max(1) as usize * 4;
        let cells = 4;
        let part_length = line_length * (CELL * cells) as usize;
        parallel::in_parts(&mut data, part_length, threads, |i, rows| {
            let first = i as u32 * cells;
            let mut above = line(first);
            for (row, rows) in (first + 1..).zip(rows.chunks_mut(line_length * CELL as usize)) {
                let below = line(row);
                let lines = rows.chunks_mut(line_length).zip(OFF.iter().cycle());
                for (y, (out, off)) in lines.enumerate() {
                    let across = above.iter().zip(&below);
                    let across: Vec<_> = across.map(|(a, b)| mix(*a, *b, part(y as u32))).collect();
                    // Where in the cell a pixel is, and how much it is off. It is rounded, not cut
                    let places: [(f32, [f32; 4]); CELL as usize] = std::array::from_fn(|x| {
                        let off = off.get(x % off.len()).copied().unwrap_or_default();
                        let off = (off + 0.5) / 16.0 - 0.5;
                        (part(x as u32), [off, off, off, 0.0])
                    });
                    let ends = across.iter().zip(across.iter().skip(1));
                    for (pixels, (from, to)) in out.chunks_mut(4 * CELL as usize).zip(ends) {
                        // Always all of the cell, whose length the compiler knows
                        let mut cell = [[0; 4]; CELL as usize];
                        for (pixel, (part, off)) in cell.iter_mut().zip(&places) {
                            let color = mix(*from, *to, *part);
                            for ((out, color), off) in pixel.iter_mut().zip(color).zip(off) {
                                *out = to_byte(color + off);
                            }
                        }
                        if let Some(cell) = cell.as_flattened().get(..pixels.len()) {
                            pixels.copy_from_slice(cell);
                        }
                    }
                }
                above = below;
            }
        });
        Self {
            width,
            height,
            data,
        }
    }
}

/// What color is where in `Pixels::gradient`. Places are parts of the width and height.
struct Mixed<'a> {
    stops: Vec<[f32; 4]>,
    sin: f32,
    cos: f32,
    glow: Vec<(&'a Glow, [f32; 4])>,
    /// The height in parts of the width
    height: f32,
}

impl<'a> Mixed<'a> {
    fn new(gradient: &Gradient, glow: &'a [Glow], height: f32) -> Self {
        let (sin, cos) = gradient.angle.to_radians().sin_cos();
        Self {
            stops: gradient.colors().iter().map(|c| to_oklab(*c)).collect(),
            sin,
            cos,
            glow: glow.iter().map(|g| (g, to_oklab(g.color))).collect(),
            height,
        }
    }

    fn at(&self, x: f32, y: f32) -> [f32; 3] {
        let mix = |[l, a, b, _]: [f32; 4], [l2, a2, b2, _]: [f32; 4], t: f32| {
            [l + (l2 - l) * t, a + (a2 - a) * t, b + (b2 - b) * t, 1.0]
        };
        let along = (x - 0.5) * self.cos + (y - 0.5) * self.sin;
        let position = along / (self.cos.abs() + self.sin.abs()) + 0.5;
        let position = position.clamp(0.0, 1.0) * self.stops.len().saturating_sub(1) as f32;
        let stop = |i: usize| {
            let stop = self.stops.get(i).or(self.stops.last());
            stop.copied().unwrap_or_default()
        };
        let first = position as usize;
        let mut color = mix(stop(first), stop(first + 1), position.fract());
        for (glow, light) in &self.glow {
            let (dx, dy) = (x - glow.x / 100.0, (y - glow.y / 100.0) * self.height);
            let distance = dx.hypot(dy) / (glow.size / 100.0).max(0.001);
            let inside = (1.0 - distance * distance).max(0.0);
            color = mix(color, *light, inside * inside * glow.color.a);
        }
        let color = from_oklab(color);
        [color.r * 255.0, color.g * 255.0, color.b * 255.0]
    }
}

impl From<Pixels> for Bitmap {
    fn from(
        Pixels {
            width,
            height,
            mut data,
        }: Pixels,
    ) -> Self {
        data.resize(width as usize * height as usize * 4, 0);
        Self::new((width, height), Memory::Rgba(data))
    }
}

impl Bitmap {
    fn new((width, height): (u32, u32), pixels: Memory) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        Self {
            id: NEXT.fetch_add(1, Ordering::Relaxed),
            width,
            height,
            scaled: false,
            private: false,
            pixels: RefCell::new(pixels),
        }
    }

    /// Goes to the GPU as it is, without a copy on the way. None if there are too few bytes.
    #[must_use]
    pub fn shared(
        size: (u32, u32),
        pixels: Box<dyn AsRef<[u8]>>,
        channels: [usize; 3],
    ) -> Option<Self> {
        let length = size.0 as usize * size.1 as usize * 4;
        let enough = (*pixels).as_ref().len() >= length && channels.iter().all(|c| *c < 4);
        enough.then(|| Self::new(size, Memory::Shared(pixels, channels)))
    }

    /// Without pixels, for one that is on the GPU already.
    #[must_use]
    pub fn on_gpu(size: (u32, u32)) -> Self {
        Self::new(size, Memory::Rgba(Vec::new()))
    }

    /// Different for each.
    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn is_scaled(&self) -> bool {
        self.scaled
    }

    pub fn memory(&self) -> Ref<'_, Memory> {
        self.pixels.borrow()
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    /// For one that is drawn in other sizes.
    #[must_use]
    pub fn scaled(mut self) -> Self {
        self.scaled = true;
        self
    }

    /// For one of something that nobody else may see. Nothing stays in memory when it is gone.
    #[must_use]
    pub fn private(mut self) -> Self {
        self.private = true;
        self
    }

    pub fn is_private(&self) -> bool {
        self.private
    }

    pub fn size(&self) -> (f32, f32) {
        (self.width as f32, self.height as f32)
    }

    /// RGBA. Empty if only the GPU has it.
    pub fn pixels(&self) -> Ref<'_, [u8]> {
        Ref::map(self.pixels.borrow(), |pixels| match pixels {
            Memory::Rgba(data) => data.as_slice(),
            Memory::Shared(..) => &[],
        })
    }

    /// Overwrites them, if they are ours.
    pub fn wipe(&self) {
        if let Memory::Rgba(data) = &mut *self.pixels.borrow_mut() {
            data.zeroize();
        }
    }

    /// Frees the memory once a painter has its own copy, a wallpaper is large.
    pub fn forget_pixels(&self) {
        self.pixels.replace(Memory::Rgba(Vec::new()));
    }
}

impl Drop for Bitmap {
    fn drop(&mut self) {
        if let (true, Memory::Rgba(data)) = (self.private, self.pixels.get_mut()) {
            data.zeroize();
        }
    }
}

/// The fragment shader of a background, in the form of Shadertoy.
#[derive(Debug, PartialEq, Eq)]
pub struct Shader {
    /// For errors
    pub name: String,
    pub source: String,
    /// It has an alpha, so what is behind it can be seen
    pub overlay: bool,
}

/// A background of colors that run into each other, with lights on them.
#[derive(Debug, Clone, PartialEq)]
pub struct Colors {
    pub gradient: Gradient,
    pub glow: Vec<Glow>,
}

#[derive(Clone, PartialEq)]
pub enum Op {
    /// An image, scaled to a place
    Image {
        bitmap: Rc<Bitmap>,
        rect: Rect,
        radius: f32,
        opacity: f32,
        clip: Option<Rect>,
    },
    /// An image over the whole surface, blurred
    Blurred { bitmap: Rc<Bitmap>, blur: Blur },
    /// All of the surface
    Colors(Rc<Colors>),
    /// All of the surface, drawn by a program on the GPU. The CPU leaves what is behind it
    Shader {
        shader: Rc<Shader>,
        seconds: f32,
        /// Of the surface, from 0 to 1. Less is less work
        resolution: f32,
        /// From 1, where all of it is on the surface
        zoom: f32,
    },
    /// What is behind a box with rounded corners, blurred. Only the GPU does it, the CPU leaves it as it is
    Glass {
        rect: Rect,
        radius: f32,
        blur: Blur,
        opacity: f32,
    },
    /// A box with rounded corners and a border inside of its edge
    Box {
        rect: Rect,
        radius: f32,
        color: Color,
        border: f32,
        border_color: Gradient,
    },
    /// The shadow of such a box
    Shadow {
        rect: Rect,
        radius: f32,
        color: Color,
        size: f32,
    },
}

impl Op {
    /// Nothing outside of it changes. `None` if that is everything.
    fn area(&self) -> Option<Rect> {
        match self {
            Self::Image { rect, clip, .. } => {
                Some(clip.map_or(*rect, |clip| rect.intersection(clip)))
            }
            Self::Box { rect, .. } => Some(rect.grow(1.0)),
            Self::Shadow { rect, size, .. } => Some(rect.grow(*size + 1.0)),
            Self::Blurred { .. } | Self::Colors(_) => None,
            // Not on the CPU, and only that asks
            Self::Shader { .. } | Self::Glass { .. } => Some(Rect::default()),
        }
    }

    /// Whether it shows something that must not stay in memory for longer than on the screen.
    #[must_use]
    pub fn is_private(&self) -> bool {
        matches!(self, Self::Image { bitmap, .. } | Self::Blurred { bitmap, .. } if bitmap.is_private())
    }

    /// Lets what is behind it through. Not for `Blurred`, `Colors` and `Shader`, which are what is behind.
    #[must_use]
    pub fn faded(self, by: f32) -> Self {
        match self {
            Self::Image {
                bitmap,
                rect,
                radius,
                opacity,
                clip,
            } => Self::Image {
                bitmap,
                rect,
                radius,
                opacity: opacity * by,
                clip,
            },
            Self::Glass {
                rect,
                radius,
                blur,
                opacity,
            } => Self::Glass {
                rect,
                radius,
                blur,
                opacity: opacity * by,
            },
            Self::Box {
                rect,
                radius,
                color,
                border,
                border_color,
            } => Self::Box {
                rect,
                radius,
                color: color.fade(by),
                border,
                border_color: border_color.fade(by),
            },
            Self::Shadow {
                rect,
                radius,
                color,
                size,
            } => Self::Shadow {
                rect,
                radius,
                color: color.fade(by),
                size,
            },
            Self::Blurred { .. } | Self::Colors(_) | Self::Shader { .. } => self,
        }
    }

    #[must_use]
    pub fn fill(rect: Rect, color: Color) -> Self {
        Self::Box {
            rect,
            radius: 0.0,
            color,
            border: 0.0,
            border_color: Gradient::solid(color),
        }
    }

    /// Whether nothing of what is behind it can be seen, on a surface of that size. A shader isn't one here: only who
    /// draws knows whether it works.
    #[must_use]
    pub fn covers(&self, (width, height): (u32, u32)) -> bool {
        match self {
            Self::Box {
                rect,
                radius,
                color,
                border,
                ..
            } => {
                let all = rect.x <= 0.0
                    && rect.y <= 0.0
                    && rect.x + rect.width >= width as f32
                    && rect.y + rect.height >= height as f32;
                all && *radius <= 0.0 && *border <= 0.0 && color.a >= 1.0
            }
            Self::Colors(colors) => colors.gradient.colors().iter().all(|c| c.a >= 1.0),
            _ => false,
        }
    }
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct Error(pub String);

/// Of four channels.
fn mix(from: [f32; 4], to: [f32; 4], part: f32) -> [f32; 4] {
    let mut mixed = from;
    for (mixed, to) in mixed.iter_mut().zip(to) {
        *mixed += (to - *mixed) * part;
    }
    mixed
}

/// Rounds, for what is between 0 and 255. The usual conversion has to think of all other numbers too, and takes far longer.
fn to_byte(channel: f32) -> u8 {
    /// From here on a float has no room for a fraction, and the lowest bits are the number
    const WHOLE: f32 = 12_582_912.0;
    (channel + WHOLE).to_bits() as u8
}

/// The distance to the edge of a box with rounded corners, negative inside. `x` and `y` are from its center.
fn distance(x: f32, y: f32, half_width: f32, half_height: f32, radius: f32) -> f32 {
    let (x, y) = (
        x.abs() - half_width + radius,
        y.abs() - half_height + radius,
    );
    x.max(y).min(0.0) + x.max(0.0).hypot(y.max(0.0)) - radius
}

#[allow(clippy::many_single_char_names)]
/// `OkLab`, where gradients look even. <https://bottosson.github.io/posts/oklab/>
#[must_use]
pub fn to_oklab(color: Color) -> [f32; 4] {
    let linear = |c: f32| {
        if c >= 0.04045 {
            ((c + 0.055) / 1.055).powf(2.4)
        } else {
            c / 12.92
        }
    };
    let (r, g, b) = (linear(color.r), linear(color.g), linear(color.b));
    let l = (0.412_221_46 * r + 0.536_332_55 * g + 0.051_445_995 * b).cbrt();
    let m = (0.211_903_5 * r + 0.680_699_5 * g + 0.107_396_96 * b).cbrt();
    let s = (0.088_302_46 * r + 0.281_718_85 * g + 0.629_978_7 * b).cbrt();
    [
        0.210_454_26 * l + 0.793_617_8 * m - 0.004_072_047 * s,
        1.977_998_5 * l - 2.428_592_2 * m + 0.450_593_7 * s,
        0.025_904_037 * l + 0.782_771_77 * m - 0.808_675_77 * s,
        color.a,
    ]
}

fn from_oklab([l, a, b, alpha]: [f32; 4]) -> Color {
    let cube = |x: f32| x * x * x;
    let long = cube(l + 0.396_337_78 * a + 0.215_803_76 * b);
    let medium = cube(l - 0.105_561_346 * a - 0.063_854_17 * b);
    let short = cube(l - 0.089_484_18 * a - 1.291_485_5 * b);
    let gamma = |c: f32| {
        let c = c.clamp(0.0, 1.0);
        if c >= 0.003_130_8 {
            1.055 * c.powf(1.0 / 2.4) - 0.055
        } else {
            12.92 * c
        }
    };
    Color {
        r: gamma(4.076_741_7 * long - 3.307_711_6 * medium + 0.230_969_94 * short),
        g: gamma(-1.268_438 * long + 2.609_757_4 * medium - 0.341_319_38 * short),
        b: gamma(-0.004_196_086_3 * long - 0.703_418_6 * medium + 1.707_614_7 * short),
        a: alpha,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn squares() {
        // Two rows of a white, two gray and a black pixel
        let row = [[255; 4], [100; 4], [200; 4], [0; 4]].concat();
        let pixels = Pixels {
            width: 4,
            height: 2,
            data: [row.clone(), row].concat(),
        };
        let small = pixels.square(1);
        assert_eq!((small.width, small.height), (1, 1));
        assert_eq!(small.data, [150; 4]);
        let same = pixels.square(100);
        assert_eq!((same.width, same.height), (2, 2));
        assert_eq!(same.data[..8], [[100; 4], [200; 4]].concat());
        let third = Pixels {
            width: 3,
            height: 3,
            data: vec![90; 36],
        };
        assert_eq!(third.square(2).data, [90; 16]);
    }

    #[test]
    fn a_gradient_goes_from_one_to_the_other() {
        let (black, white) = (Color::new(0, 0, 0, 255), Color::new(255, 255, 255, 255));
        let mut gradient = Gradient::solid(black).mix(&Gradient::solid(white), 0.0);
        assert!(
            Pixels::gradient((3, 3), &gradient, &[])
                .data
                .chunks(4)
                .all(|p| p == [0, 0, 0, 255])
        );
        gradient = Gradient::new([black, white], 90.0);
        let Pixels { data, .. } = Pixels::gradient((8, 200), &gradient, &[]);
        assert_eq!(data.len(), 8 * 200 * 4);
        let row = |y: usize| data[y * 32];
        assert!(row(0) < 10 && row(199) > 245);
        assert!((0..190).step_by(10).all(|y| row(y) <= row(y + 10)));
    }

    #[test]
    fn a_light_is_brightest_in_the_middle_and_ends() {
        let black = Gradient::solid(Color::new(0, 0, 0, 255));
        let glow = Glow {
            color: Color::new(255, 0, 0, 255),
            x: 50.0,
            y: 50.0,
            size: 25.0,
        };
        let Pixels { data, .. } = Pixels::gradient((101, 203), &black, &[glow]);
        assert_eq!(data.len(), 101 * 203 * 4);
        let red = |x: usize, y: usize| data[(y * 101 + x) * 4];
        assert!(red(50, 101) > 220, "{}", red(50, 101));
        assert!(red(62, 101) < red(56, 101) && red(56, 101) < red(50, 101));
        // As far down as to the side
        assert!(red(50, 113).abs_diff(red(62, 101)) < 12);
        for (x, y) in [(10, 101), (90, 101), (50, 60), (50, 140), (0, 0)] {
            assert_eq!(red(x, y), 0, "{x} {y}");
        }
    }

    #[test]
    fn covers() {
        let screen = Rect::new(0.0, 0.0, 200.0, 100.0);
        assert_eq!(
            screen.cover(100.0, 100.0),
            Rect::new(0.0, -50.0, 200.0, 200.0)
        );
        assert_eq!(
            screen.cover(400.0, 100.0),
            Rect::new(-100.0, 0.0, 400.0, 100.0)
        );
    }

    #[test]
    fn oklab_goes_both_ways() {
        for color in [
            Color::new(0, 0, 0, 255),
            Color::new(255, 255, 255, 0),
            Color::new(189, 147, 249, 128),
        ] {
            let back = from_oklab(to_oklab(color));
            for (a, b) in [
                (color.r, back.r),
                (color.g, back.g),
                (color.b, back.b),
                (color.a, back.a),
            ] {
                assert!((a - b).abs() < 0.005, "{color:?} {back:?}");
            }
        }
    }

    #[test]
    fn distances() {
        assert!((distance(0.0, 0.0, 10.0, 5.0, 0.0) - -5.0).abs() < 0.001);
        assert!((distance(12.0, 0.0, 10.0, 5.0, 5.0) - 2.0).abs() < 0.001);
        assert!(
            distance(10.0, 5.0, 10.0, 5.0, 5.0) > 1.0,
            "the corner is cut off"
        );
    }
}
