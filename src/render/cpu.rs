//! Drawing without a GPU. Slower, but it needs nothing else to work: the lock screen has to come up even when the
//! graphics driver doesn't.
//!
//! The blur is simpler than the one of the GPU: it looks about the same, without vibrancy.

use std::collections::HashMap;
use std::rc::{Rc, Weak};

use super::{Bitmap, Op, Rect, distance, from_oklab, to_oklab};
use crate::config::{Blur, Gradient};

/// Premultiplied, in parts of one.
type Pixel = [f32; 4];

/// A buffer of `wl_shm`: 4 bytes per pixel, blue first.
pub struct Target<'a> {
    pub data: &'a mut [u8],
    pub width: usize,
    pub height: usize,
}

struct BlurredImage {
    of: Weak<Bitmap>,
    blur: Blur,
    size: (usize, usize),
    bitmap: Rc<Bitmap>,
}

#[derive(Default)]
pub struct Painter {
    blurred: HashMap<u64, BlurredImage>,
}

impl Painter {
    /// Draws a frame. What is left of the last one in the target is replaced.
    pub fn draw(&mut self, target: &mut Target, ops: &[Op]) {
        self.blurred.retain(|_, image| image.of.strong_count() > 0);
        let (width, height) = (target.width, target.height);
        let ops: Vec<Op> = ops
            .iter()
            .map(|op| match op {
                Op::Blurred { bitmap, blur } => Op::Image {
                    bitmap: self.blurred(bitmap, blur, width, height),
                    rect: Rect::new(0.0, 0.0, width as f32, height as f32),
                    radius: 0.0,
                    opacity: 1.0,
                    clip: None,
                },
                op => op.clone(),
            })
            .collect();
        paint(target, &ops);
    }

    fn blurred(
        &mut self,
        bitmap: &Rc<Bitmap>,
        blur: &Blur,
        width: usize,
        height: usize,
    ) -> Rc<Bitmap> {
        if let Some(image) = self.blurred.get(&bitmap.id)
            && image.blur == *blur
            && image.size == (width, height)
        {
            return image.bitmap.clone();
        }
        let blurred = Rc::new(blurred(bitmap, blur, width, height));
        let image = BlurredImage {
            of: Rc::downgrade(bitmap),
            blur: *blur,
            size: (width, height),
            bitmap: blurred.clone(),
        };
        self.blurred.insert(bitmap.id, image);
        blurred
    }
}

/// An op with what is the same for all of its pixels.
struct Prepared<'a> {
    op: &'a Op,
    area: Rect,
    pixels: Option<std::cell::Ref<'a, Vec<u8>>>,
    gradient: Vec<Pixel>,
}

/// The same without the `Ref`, which can't go to other threads.
struct Shared<'a> {
    op: OpData<'a>,
    area: Rect,
}

enum OpData<'a> {
    Image {
        pixels: &'a [u8],
        width: usize,
        height: usize,
        rect: Rect,
        radius: f32,
        opacity: f32,
    },
    Box {
        rect: Rect,
        radius: f32,
        color: Pixel,
        border: f32,
        gradient: &'a [Pixel],
        angle: f32,
    },
    Shadow {
        rect: Rect,
        radius: f32,
        color: Pixel,
        size: f32,
    },
}

fn premultiplied(color: crate::config::Color) -> Pixel {
    [
        color.r * color.a,
        color.g * color.a,
        color.b * color.a,
        color.a,
    ]
}

fn intersect(a: Rect, b: Rect) -> Rect {
    let (x, y) = (a.x.max(b.x), a.y.max(b.y));
    Rect::new(
        x,
        y,
        (a.x + a.width).min(b.x + b.width) - x,
        (a.y + a.height).min(b.y + b.height) - y,
    )
}

fn paint(target: &mut Target, ops: &[Op]) {
    let prepared: Vec<Prepared> = ops
        .iter()
        .map(|op| match op {
            Op::Image {
                bitmap, rect, clip, ..
            } => Prepared {
                op,
                area: clip.map_or(*rect, |clip| intersect(*rect, clip)),
                pixels: Some(bitmap.pixels()),
                gradient: Vec::new(),
            },
            Op::Box {
                rect, border_color, ..
            } => Prepared {
                op,
                area: rect.grow(1.0),
                pixels: None,
                gradient: border_color.colors().iter().map(|c| to_oklab(*c)).collect(),
            },
            Op::Shadow { rect, size, .. } => Prepared {
                op,
                area: rect.grow(*size + 1.0),
                pixels: None,
                gradient: Vec::new(),
            },
            Op::Blurred { .. } => Prepared {
                op,
                area: Rect::default(),
                pixels: None,
                gradient: Vec::new(),
            },
        })
        .collect();
    let shared: Vec<Shared> = prepared.iter().filter_map(share).collect();

    let (width, height) = (target.width, target.height);
    if width == 0 || height == 0 {
        return;
    }
    let threads = std::thread::available_parallelism()
        .map_or(1, usize::from)
        .min(8);
    let rows = height.div_ceil(threads);
    std::thread::scope(|scope| {
        for (i, band) in target.data.chunks_mut(rows * width * 4).enumerate() {
            let shared = &shared;
            scope.spawn(move || {
                let mut line: Vec<Pixel> = vec![[0.0; 4]; width];
                for (j, bytes) in band.chunks_mut(width * 4).enumerate() {
                    line.fill([0.0; 4]);
                    for op in shared {
                        paint_line(op, (i * rows + j) as f32, &mut line);
                    }
                    for (bytes, [r, g, b, a]) in bytes.as_chunks_mut::<4>().0.iter_mut().zip(&line)
                    {
                        *bytes = [b, g, r, a].map(|c| (c * 255.0 + 0.5) as u8);
                    }
                }
            });
        }
    });
}

fn share<'a>(prepared: &'a Prepared) -> Option<Shared<'a>> {
    let op = match prepared.op {
        Op::Image {
            bitmap,
            rect,
            radius,
            opacity,
            ..
        } => OpData::Image {
            pixels: prepared.pixels.as_ref()?,
            width: bitmap.width as usize,
            height: bitmap.height as usize,
            rect: *rect,
            radius: *radius,
            opacity: *opacity,
        },
        Op::Box {
            rect,
            radius,
            color,
            border,
            border_color: Gradient { angle, .. },
        } => OpData::Box {
            rect: *rect,
            radius: *radius,
            color: premultiplied(*color),
            border: *border,
            gradient: &prepared.gradient,
            angle: angle.to_radians(),
        },
        Op::Shadow {
            rect,
            radius,
            color,
            size,
        } => OpData::Shadow {
            rect: *rect,
            radius: *radius,
            color: premultiplied(*color),
            size: *size,
        },
        Op::Blurred { .. } => return None,
    };
    Some(Shared {
        op,
        area: prepared.area,
    })
}

fn blend(pixel: &mut Pixel, source: Pixel, coverage: f32) {
    let rest = 1.0 - source[3] * coverage;
    for (below, above) in pixel.iter_mut().zip(source) {
        *below = above * coverage + *below * rest;
    }
}

fn paint_line(Shared { op, area }: &Shared, y: f32, line: &mut [Pixel]) {
    if y + 0.5 < area.y || y + 0.5 >= area.y + area.height {
        return;
    }
    let from = area.x.round().max(0.0) as usize;
    let to = ((area.x + area.width).round().max(0.0) as usize).min(line.len());
    let Some(line) = line.get_mut(from..to) else {
        return;
    };
    let y = y + 0.5;
    // The distance to the edge of a rounded box
    let edge = |rect: &Rect, radius: f32, x: f32| {
        let (half_width, half_height) = (rect.width / 2.0, rect.height / 2.0);
        distance(
            x - rect.x - half_width,
            y - rect.y - half_height,
            half_width,
            half_height,
            radius,
        )
    };
    let pixels = line
        .iter_mut()
        .enumerate()
        .map(|(i, pixel)| ((from + i) as f32 + 0.5, pixel));

    match op {
        OpData::Image {
            pixels: image,
            width,
            height,
            rect,
            radius,
            opacity,
        } => {
            let v = (y - rect.y) / rect.height * *height as f32 - 0.5;
            for (x, pixel) in pixels {
                let u = (x - rect.x) / rect.width * *width as f32 - 0.5;
                let source = sample(image, *width, *height, u, v);
                let corner = if *radius > 0.0 {
                    (0.5 - edge(rect, *radius, x)).clamp(0.0, 1.0)
                } else {
                    1.0
                };
                blend(pixel, source, opacity * corner);
            }
        }
        OpData::Box {
            rect,
            radius,
            color,
            border,
            gradient,
            angle,
        } => {
            let (sin, cos) = angle.sin_cos();
            for (x, pixel) in pixels {
                let distance = edge(rect, *radius, x);
                let outer = (0.5 - distance).clamp(0.0, 1.0);
                let inner = if *border > 0.0 {
                    (0.5 - distance - border).clamp(0.0, 1.0)
                } else {
                    outer
                };
                if inner > 0.0 {
                    blend(pixel, *color, inner);
                }
                if outer > inner {
                    let (u, v) = (
                        (x - rect.x) / rect.width - 0.5,
                        (y - rect.y) / rect.height - 0.5,
                    );
                    let position = (u * cos + v * sin) / (cos.abs() + sin.abs()) + 0.5;
                    blend(
                        pixel,
                        premultiplied(from_oklab(gradient_at(gradient, position))),
                        outer - inner,
                    );
                }
            }
        }
        OpData::Shadow {
            rect,
            radius,
            color,
            size,
        } => {
            for (x, pixel) in pixels {
                let t = ((edge(rect, *radius, x) + size) / (2.0 * size).max(0.001)).clamp(0.0, 1.0);
                blend(pixel, *color, 1.0 - t * t * (3.0 - 2.0 * t));
            }
        }
    }
}

fn gradient_at(colors: &[Pixel], position: f32) -> Pixel {
    let scaled = position.clamp(0.0, 1.0) * colors.len().saturating_sub(1) as f32;
    let index = scaled as usize;
    let from = colors.get(index).copied().unwrap_or_default();
    let to = colors.get(index + 1).copied().unwrap_or(from);
    std::array::from_fn(|i| {
        let (from, to) = (
            from.get(i).copied().unwrap_or(0.0),
            to.get(i).copied().unwrap_or(0.0),
        );
        from + (to - from) * scaled.fract()
    })
}

/// Between the four pixels around a place.
fn sample(image: &[u8], width: usize, height: usize, u: f32, v: f32) -> Pixel {
    let (x, y) = (u.floor(), v.floor());
    let (dx, dy) = (u - x, v - y);
    let get = |x: f32, y: f32| -> Pixel {
        let x = (x.max(0.0) as usize).min(width.saturating_sub(1));
        let y = (y.max(0.0) as usize).min(height.saturating_sub(1));
        let at = (y * width + x) * 4;
        image
            .get(at..at + 4)
            .and_then(|p| <[u8; 4]>::try_from(p).ok())
            .unwrap_or_default()
            .map(|c| f32::from(c) / 255.0)
    };
    if dx.abs() < 0.001 && dy.abs() < 0.001 {
        return get(x, y);
    }
    let mix = |a: Pixel, b: Pixel, t: f32| {
        let mut out = a;
        for (a, b) in out.iter_mut().zip(b) {
            *a += (b - *a) * t;
        }
        out
    };
    mix(
        mix(get(x, y), get(x + 1.0, y), dx),
        mix(get(x, y + 1.0), get(x + 1.0, y + 1.0), dx),
        dy,
    )
}

fn blurred(bitmap: &Bitmap, blur: &Blur, width: usize, height: usize) -> Bitmap {
    // Nobody can tell in a blurred image, and it takes a sixteenth of the time
    let (small_width, small_height) = (width.div_ceil(4), height.div_ceil(4));
    let screen = Rect::new(0.0, 0.0, small_width as f32, small_height as f32);
    let rect = screen.cover(bitmap.width as f32, bitmap.height as f32);
    let image = bitmap.pixels();
    let (columns, rows) = (bitmap.width as usize, bitmap.height as usize);
    let mut pixels = Vec::with_capacity(small_width * small_height);
    for y in 0..small_height {
        for x in 0..small_width {
            let u = (x as f32 + 0.5 - rect.x) / rect.width * columns as f32 - 0.5;
            let v = (y as f32 + 0.5 - rect.y) / rect.height * rows as f32 - 0.5;
            pixels.push(sample(&image, columns, rows, u, v));
        }
    }

    let gain = |c: f32| {
        let c = c.clamp(0.0, 1.0);
        let half = 0.5 * (2.0 * c.min(1.0 - c)).powf(blur.contrast);
        if c < 0.5 { half } else { 1.0 - half }
    };
    for pixel in &mut pixels {
        for channel in pixel.iter_mut().take(3) {
            *channel = (gain(*channel) * blur.brightness).min(1.0);
        }
    }

    let radius = ((blur.size * (1 << blur.passes.min(8)) as f32 / 8.0) as usize).clamp(1, 200);
    for _ in 0..3 {
        pixels = box_blur_transposed(&pixels, small_width, radius);
        pixels = box_blur_transposed(&pixels, small_height, radius);
    }
    let data = pixels
        .iter()
        .flat_map(|p| p.map(|c| (c.clamp(0.0, 1.0) * 255.0 + 0.5) as u8))
        .collect();
    super::Pixels {
        width: small_width as u32,
        height: small_height as u32,
        data,
    }
    .into()
}

/// Blurs along the rows and swaps rows and columns, so that doing it twice does both directions.
fn box_blur_transposed(pixels: &[Pixel], width: usize, radius: usize) -> Vec<Pixel> {
    let height = pixels.len() / width.max(1);
    let mut out = vec![[0.0; 4]; pixels.len()];
    let size = (2 * radius + 1) as f32;
    for (y, row) in pixels.chunks_exact(width).enumerate() {
        let at = |i: isize| {
            row.get(i.clamp(0, width as isize - 1) as usize)
                .copied()
                .unwrap_or_default()
        };
        let radius = radius as isize;
        let mut sum = [0.0; 4];
        for i in -radius..=radius {
            for (sum, value) in sum.iter_mut().zip(at(i)) {
                *sum += value;
            }
        }
        for x in 0..width {
            if let Some(out) = out.get_mut(x * height + y) {
                *out = sum.map(|c| c / size);
            }
            let (enters, leaves) = (at(x as isize + radius + 1), at(x as isize - radius));
            for ((sum, enters), leaves) in sum.iter_mut().zip(enters).zip(leaves) {
                *sum += enters - leaves;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Color;
    use crate::render::Pixels;

    fn draw(ops: &[Op]) -> Vec<[u8; 4]> {
        let mut data = vec![7; 10 * 10 * 4];
        Painter::default().draw(
            &mut Target {
                data: &mut data,
                width: 10,
                height: 10,
            },
            ops,
        );
        data.as_chunks::<4>().0.to_vec()
    }

    const RED: Color = Color::new(255, 0, 0, 255);

    #[test]
    fn boxes() {
        let pixels = draw(&[Op::Box {
            rect: Rect::new(2.0, 2.0, 6.0, 6.0),
            radius: 0.0,
            color: RED,
            border: 1.0,
            border_color: Gradient::solid(Color::new(0, 0, 255, 255)),
        }]);
        assert_eq!(pixels[11], [0; 4], "outside");
        assert_eq!(pixels[22], [255, 0, 0, 255], "the border, blue first");
        assert_eq!(pixels[44], [0, 0, 255, 255], "inside");
    }

    #[test]
    fn corners_are_round() {
        let rect = Rect::new(0.0, 0.0, 10.0, 10.0);
        let border_color = Gradient::solid(RED);
        let pixels = draw(&[Op::Box {
            rect,
            radius: 5.0,
            color: RED,
            border: 0.0,
            border_color,
        }]);
        assert_eq!(pixels[0], [0; 4]);
        // The top of the circle covers almost all of its pixel
        assert_eq!(pixels[5], [0, 0, 248, 248]);
        assert_eq!(pixels[55], [0, 0, 255, 255]);
    }

    #[test]
    fn images_are_scaled_and_faded() {
        let bitmap = Rc::new(Bitmap::from(Pixels {
            width: 1,
            height: 1,
            data: vec![255, 255, 255, 255],
        }));
        let rect = Rect::new(0.0, 0.0, 10.0, 10.0);
        let clip = Some(Rect::new(0.0, 0.0, 5.0, 10.0));
        let pixels = draw(&[
            Op::fill(rect, RED),
            Op::Image {
                bitmap,
                rect,
                radius: 0.0,
                opacity: 0.5,
                clip,
            },
        ]);
        assert_eq!(pixels[4], [128, 128, 255, 255]);
        assert_eq!(pixels[5], [0, 0, 255, 255], "outside of the clip");
    }

    #[test]
    fn blur_keeps_a_plain_color() {
        let bitmap = Rc::new(Bitmap::from(Pixels {
            width: 2,
            height: 2,
            data: [200, 100, 50, 255].repeat(4),
        }));
        let blur = Blur {
            contrast: 1.0,
            brightness: 1.0,
            ..Blur::default()
        };
        for pixel in draw(&[Op::Blurred { bitmap, blur }]) {
            assert_eq!(pixel, [50, 100, 200, 255]);
        }
    }
}
