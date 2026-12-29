//! Drawing without a GPU. Slower, but it needs nothing else to work: the lock screen has to come up even when the
//! graphics driver doesn't.
//!
//! The blur is simpler than the one of the GPU: it looks about the same, without vibrancy.

use std::cell::Ref;
use std::collections::HashMap;
use std::ops::Range;
use std::rc::{Rc, Weak};

use super::{Bitmap, Colors, Op, Pixels, Rect, distance, from_oklab, mix, to_byte, to_oklab};
use crate::parallel::{in_parts, threads_for, transpose};
use crate::style::{Blur, Color, Gradient};

/// Premultiplied, from 0 to 255.
type Pixel = [f32; 4];

/// A buffer of `wl_shm`: 4 bytes per pixel, blue first. It is only written: what a graphics card gives out may be very slow
/// to read.
pub struct Target<'a> {
    pub data: &'a mut [u8],
    pub width: usize,
    pub height: usize,
    /// From one line to the next, in bytes
    pub pitch: usize,
}

/// One that fills the target, in the size of the target.
struct Fitted {
    of: Weak<Bitmap>,
    /// None if it is only scaled, to this place
    blur: Option<Blur>,
    rect: Rect,
    /// How often all of it was drawn
    times: u32,
    bitmap: Option<Rc<Bitmap>>,
}

impl Fitted {
    /// Scaling takes far longer than copying, but this is another large picture in memory. Only something that moves all
    /// over the screen needs all of it so often: both pictures of a display have to be drawn once anyway.
    const OFTEN: u32 = 3;
}

/// Colors in the size of the target.
struct Mixed {
    of: Weak<Colors>,
    bitmap: Rc<Bitmap>,
}

#[derive(Default)]
pub struct Painter {
    /// By the image and the size of the target
    fitted: HashMap<(u64, usize, usize), Fitted>,
    /// By where they are in memory, and the size of the target
    colors: HashMap<(*const Colors, usize, usize), Mixed>,
}

impl Painter {
    /// Draws a frame. What is left of the last one in the target is replaced.
    pub fn draw(&mut self, target: &mut Target, ops: &[Op]) {
        let all = vec![0..target.width; target.height];
        self.paint(target, &all, ops);
    }

    /// Draws a frame where the target still has the one of `before`: only where they differ.
    pub fn redraw(&mut self, target: &mut Target, before: &[Op], ops: &[Op]) {
        let changed = changed(before, ops, target.width, target.height);
        self.paint(target, &changed, ops);
    }

    /// Does what is slow about these ahead of time: scales the images that fill a target of this size, and blurs them.
    pub fn prepare(&mut self, (width, height): (u32, u32), ops: &[Op]) {
        for op in ops {
            for _ in 0..Fitted::OFTEN {
                self.fit(op, (width as usize, height as usize), true);
            }
        }
    }

    fn paint(&mut self, target: &mut Target, rows: &[Range<usize>], ops: &[Op]) {
        self.fitted.retain(|_, image| image.of.strong_count() > 0);
        self.colors.retain(|_, colors| colors.of.strong_count() > 0);
        let size = (target.width, target.height);
        let pixels: usize = rows.iter().map(Range::len).sum();
        let everything = pixels == target.width * target.height;
        let ops: Vec<Op> = ops
            .iter()
            .map(|op| self.fit(op, size, everything).unwrap_or_else(|| op.clone()))
            .collect();
        paint(target, rows, &ops);
    }

    /// The same with an image that doesn't have to be scaled. None if it stays as it is.
    fn fit(&mut self, op: &Op, (width, height): (usize, usize), everything: bool) -> Option<Op> {
        let screen = Rect::new(0.0, 0.0, width as f32, height as f32);
        let whole = |bitmap: Rc<Bitmap>, opacity: f32| Op::Image {
            bitmap,
            rect: screen,
            radius: 0.0,
            opacity,
            clip: None,
        };
        let (bitmap, blur, rect, opacity) = match op {
            Op::Colors(colors) => {
                let new = || {
                    let size = (width as u32, height as u32);
                    let pixels = Pixels::gradient(size, &colors.gradient, &colors.glow);
                    Mixed {
                        of: Rc::downgrade(colors),
                        bitmap: Rc::new(Bitmap::from(pixels)),
                    }
                };
                let known = self.colors.entry((Rc::as_ptr(colors), width, height));
                return Some(whole(known.or_insert_with(new).bitmap.clone(), 1.0));
            }
            Op::Blurred { bitmap, blur } => (bitmap, Some(*blur), screen, 1.0),
            Op::Image {
                bitmap,
                rect,
                radius: 0.0,
                opacity,
                clip: None,
            } if rect.grow(0.4).intersection(screen) == screen && !is_as_it_is(bitmap, rect) => {
                (bitmap, None, *rect, *opacity)
            }
            _ => return None,
        };
        let new = || Fitted {
            of: Rc::downgrade(bitmap),
            blur,
            rect,
            times: 0,
            bitmap: None,
        };
        let known = self.fitted.entry((bitmap.id, width, height));
        let known = known.or_insert_with(new);
        if known.blur != blur || known.rect != rect {
            *known = new();
        }
        known.times = known.times.saturating_add(u32::from(everything));
        if known.bitmap.is_none() {
            known.bitmap = match blur {
                Some(blur) => Some(Rc::new(blurred(bitmap, &blur, width, height))),
                None if known.times >= Fitted::OFTEN => {
                    Some(Rc::new(scaled(bitmap, &rect, width, height)))
                }
                None => None,
            };
        }
        Some(whole(known.bitmap.clone()?, opacity))
    }
}

/// Whether every pixel of an image is one of the target.
fn is_as_it_is(bitmap: &Bitmap, rect: &Rect) -> bool {
    let whole = |x: f32| x.fract() == 0.0;
    (rect.width, rect.height) == bitmap.size() && whole(rect.x) && whole(rect.y)
}

/// An op with what is the same for all rows.
struct Prepared<'a> {
    op: &'a Op,
    area: Rect,
    pixels: Option<Ref<'a, [u8]>>,
    /// Between which columns of an image that isn't drawn pixel by pixel each one of the area is: the left one, and how
    /// much of the next
    columns: Vec<(usize, f32)>,
    gradient: Vec<[f32; 4]>,
}

/// The same without the `Ref`, which can't go to other threads.
struct Shared<'a> {
    op: OpData<'a>,
    area: Rect,
    /// The columns that it is in
    span: Range<usize>,
}

struct Picture<'a> {
    pixels: &'a [[u8; 4]],
    width: usize,
    height: usize,
    /// Empty if every pixel of it is one of the target
    columns: &'a [(usize, f32)],
}

enum OpData<'a> {
    Image(ImageData<'a>),
    Box(BoxData<'a>),
    Shadow(ShadowData),
}

struct ImageData<'a> {
    picture: Picture<'a>,
    rect: Rect,
    radius: f32,
    opacity: f32,
}

struct BoxData<'a> {
    rect: Rect,
    radius: f32,
    color: Pixel,
    border: f32,
    gradient: &'a [[f32; 4]],
    /// Of the gradient: its sine and cosine
    direction: (f32, f32),
}

struct ShadowData {
    rect: Rect,
    radius: f32,
    color: Pixel,
    size: f32,
}

fn premultiplied(color: Color) -> Pixel {
    let a = color.a * 255.0;
    [color.r * a, color.g * a, color.b * a, a]
}

/// Which pixels of each row aren't the same with these ops as with those.
fn changed(before: &[Op], ops: &[Op], width: usize, height: usize) -> Vec<Range<usize>> {
    let mut rows = vec![width..0; height];
    let mut add = |op: &Op| {
        let screen = Rect::new(0.0, 0.0, width as f32, height as f32);
        let area = op
            .area()
            .map_or(screen, |area| area.grow(1.0).intersection(screen));
        if area.width <= 0.0 || area.height <= 0.0 {
            return;
        }
        let (from, to) = (area.x as usize, (area.x + area.width).ceil() as usize);
        let (top, bottom) = (area.y as usize, (area.y + area.height).ceil() as usize);
        for row in rows.iter_mut().take(bottom).skip(top) {
            *row = row.start.min(from)..row.end.max(to.min(width));
        }
    };
    let pairs = || before.iter().zip(ops);
    if before.len() == ops.len() {
        for (a, b) in pairs().filter(|(a, b)| a != b) {
            add(a);
            add(b);
        }
    } else {
        // Something came or went somewhere in between
        let first = pairs().take_while(|(a, b)| a == b).count();
        let ends = before.iter().rev().zip(ops.iter().rev());
        let shorter = before.len().min(ops.len()) - first;
        let last = ends.take(shorter).take_while(|(a, b)| a == b).count();
        for list in [before, ops] {
            let differ = list.len() - last;
            list.iter().take(differ).skip(first).for_each(&mut add);
        }
    }
    rows
}

fn paint(target: &mut Target, rows: &[Range<usize>], ops: &[Op]) {
    let prepared: Vec<Prepared> = ops.iter().map(|op| prepare(op, target.width)).collect();
    let shared: Vec<Shared> = prepared
        .iter()
        .filter_map(|prepared| share(prepared, target.width))
        .collect();

    let pitch = target.pitch;
    let is_some = |row: &Range<usize>| !row.is_empty();
    let (Some(first), Some(last)) = (
        rows.iter().position(is_some),
        rows.iter().rposition(is_some),
    ) else {
        return;
    };
    let threads = threads_for(rows.iter().map(Range::len).sum());
    let count = if threads == 1 {
        last + 1 - first
    } else {
        (last + 1 - first).div_ceil(threads * 4)
    };
    let end = ((last + 1) * pitch).min(target.data.len());
    let Some(data) = target.data.get_mut(first * pitch..end) else {
        return;
    };
    in_parts(data, count * pitch, threads, |i, band| {
        let mut desk = Desk::default();
        let rows = rows.iter().enumerate().skip(first + i * count);
        for ((y, row), bytes) in rows.zip(band.chunks_mut(pitch)) {
            if let Some(bytes) = bytes.get_mut(row.start * 4..row.end * 4)
                && !row.is_empty()
            {
                let line = desk.row(&shared, y as f32 + 0.5, row);
                bytes.copy_from_slice(line.as_flattened());
            }
        }
    });
}

fn prepare(op: &Op, width: usize) -> Prepared<'_> {
    let area = op.area().unwrap_or_default();
    let mut prepared = Prepared {
        op,
        area,
        pixels: None,
        columns: Vec::new(),
        gradient: Vec::new(),
    };
    match op {
        Op::Image { bitmap, rect, .. } => {
            prepared.pixels = Some(bitmap.pixels());
            if !is_as_it_is(bitmap, rect) {
                let columns = columns(area, width).map(|x| {
                    let x = x as f32 + 0.5 - rect.x;
                    let u = x / rect.width * bitmap.width as f32 - 0.5;
                    between(u, bitmap.width as usize)
                });
                prepared.columns = columns.collect();
            }
        }
        Op::Box { border_color, .. } => {
            prepared.gradient = border_color.colors().iter().map(|c| to_oklab(*c)).collect();
        }
        Op::Shadow { .. }
        | Op::Blurred { .. }
        | Op::Colors(_)
        | Op::Shader { .. }
        | Op::Glass { .. } => {}
    }
    prepared
}

/// The columns of the target that are in an area.
fn columns(area: Rect, width: usize) -> Range<usize> {
    let from = area.x.round().max(0.0) as usize;
    from..((area.x + area.width).round().max(0.0) as usize).min(width)
}

/// The pixel before a place in an image, and how much of the next one is in it. Beyond the edges is what is at the edge.
fn between(place: f32, length: usize) -> (usize, f32) {
    let before = place.floor();
    let last = length.saturating_sub(1);
    if before < 0.0 {
        (0, 0.0)
    } else if before as usize >= last {
        (last, 0.0)
    } else {
        (before as usize, place - before)
    }
}

fn share<'a>(prepared: &'a Prepared, width: usize) -> Option<Shared<'a>> {
    let op = match prepared.op {
        Op::Image {
            bitmap,
            rect,
            radius,
            opacity,
            ..
        } => OpData::Image(ImageData {
            picture: Picture {
                pixels: prepared.pixels.as_ref()?.as_chunks().0,
                width: bitmap.width as usize,
                height: bitmap.height as usize,
                columns: &prepared.columns,
            },
            rect: *rect,
            radius: *radius,
            opacity: *opacity,
        }),
        Op::Box {
            rect,
            radius,
            color,
            border,
            border_color: Gradient { angle, .. },
        } => OpData::Box(BoxData {
            rect: *rect,
            radius: *radius,
            color: premultiplied(*color),
            border: *border,
            gradient: &prepared.gradient,
            direction: angle.to_radians().sin_cos(),
        }),
        Op::Shadow {
            rect,
            radius,
            color,
            size,
        } => OpData::Shadow(ShadowData {
            rect: *rect,
            radius: *radius,
            color: premultiplied(*color),
            size: *size,
        }),
        Op::Blurred { .. } | Op::Colors(_) | Op::Shader { .. } | Op::Glass { .. } => {
            return None;
        }
    };
    let span = columns(prepared.area, width);
    (!span.is_empty()).then_some(Shared {
        op,
        area: prepared.area,
        span,
    })
}

/// What a thread works with, one row after the other.
#[derive(Default)]
struct Desk {
    /// Blue first
    line: Vec<[u8; 4]>,
    /// Those of the ops that are in the row
    ops: Vec<(usize, Range<usize>)>,
    spans: Vec<Range<usize>>,
    blended: Vec<Pixel>,
    lens: Lens,
}

impl Desk {
    /// `y` is the middle of the row.
    fn row(&mut self, ops: &[Shared], y: f32, row: &Range<usize>) -> &[[u8; 4]] {
        self.ops.clear();
        self.ops
            .extend(ops.iter().enumerate().filter_map(|(i, op)| {
                let span = op.span.start.max(row.start)..op.span.end.min(row.end);
                let inside = y >= op.area.y && y < op.area.y + op.area.height;
                (inside && !span.is_empty()).then_some((i, span))
            }));
        self.line.resize(row.len(), [0; 4]);
        // Nothing of what is behind the last one that covers all of the row can be seen
        let mut above = 0;
        for (at, (i, span)) in self.ops.iter().enumerate().rev() {
            if span == row
                && let Some(op) = ops.get(*i)
                && op.cover(y, row, &mut self.line, &mut self.lens)
            {
                above = at + 1;
                break;
            }
        }
        if above == 0 {
            self.line.fill([0; 4]);
        }
        let above = self.ops.get(above..).unwrap_or_default();

        // Only where there is something in front of it
        self.spans.clear();
        self.spans
            .extend(above.iter().map(|(_, span)| span.clone()));
        self.spans.sort_unstable_by_key(|span| span.start);
        self.spans.dedup_by(|next, span| {
            let touch = next.start <= span.end;
            if touch {
                span.end = span.end.max(next.end);
            }
            touch
        });
        for whole in &self.spans {
            let line = self
                .line
                .get_mut(whole.start - row.start..whole.end - row.start);
            let Some(line) = line else { continue };
            self.blended.clear();
            self.blended.extend(
                line.iter()
                    .map(|[b, g, r, a]| [*r, *g, *b, *a].map(f32::from)),
            );
            for (i, span) in above {
                let inside = whole.start <= span.start && span.end <= whole.end;
                if let (true, Some(op)) = (inside, ops.get(*i))
                    && let Some(pixels) = self
                        .blended
                        .get_mut(span.start - whole.start..span.end - whole.start)
                {
                    op.blend(y, span, pixels, &mut self.lens);
                }
            }
            for (out, [r, g, b, a]) in line.iter_mut().zip(&self.blended) {
                *out = [*b, *g, *r, *a].map(to_byte);
            }
        }
        &self.line
    }
}

/// Scales rows of images.
#[derive(Default)]
struct Lens {
    mixed: Vec<Pixel>,
    row: Vec<[u8; 4]>,
}

impl Lens {
    /// The pixels of an image that go to these columns of a row. `first` is the first column that the image is in.
    fn look<'a>(
        &'a mut self,
        picture: &Picture<'a>,
        rect: &Rect,
        y: f32,
        columns: &Range<usize>,
        first: usize,
    ) -> &'a [[u8; 4]] {
        let row = |y: usize| {
            let start = y * picture.width;
            picture
                .pixels
                .get(start..start + picture.width)
                .unwrap_or_default()
        };
        if picture.columns.is_empty() {
            let left = columns.start as isize - rect.x as isize;
            let left = usize::try_from(left).unwrap_or_default();
            let row = row((y - rect.y).max(0.0) as usize);
            return row.get(left..left + columns.len()).unwrap_or_default();
        }
        let v = (y - rect.y) / rect.height * picture.height as f32 - 0.5;
        let (upper, part) = between(v, picture.height);
        let lower = (upper + 1).min(picture.height.saturating_sub(1));
        let places = picture
            .columns
            .get(columns.start - first..columns.end - first)
            .unwrap_or_default();
        // First down, only what is needed of both rows, and then along the row
        let (Some((from, _)), Some((to, _))) = (places.first(), places.last()) else {
            return &[];
        };
        let needed = *from..(to + 2).min(picture.width);
        let (upper, lower) = (row(upper).get(needed.clone()), row(lower).get(needed));
        let (upper, lower) = (upper.unwrap_or_default(), lower.unwrap_or_default());
        self.mixed.clear();
        self.mixed.extend(upper.iter().zip(lower).map(|(a, b)| {
            let (a, b) = (a.map(f32::from), b.map(f32::from));
            mix(a, b, part)
        }));
        self.row.clear();
        self.row.extend(places.iter().map(|(at, part)| {
            let at = at - from;
            let left = self.mixed.get(at).copied().unwrap_or_default();
            let right = self.mixed.get(at + 1).copied().unwrap_or(left);
            mix(left, right, *part).map(to_byte)
        }));
        &self.row
    }
}

/// The distance to the edge of a rounded box.
fn edge(rect: &Rect, radius: f32, x: f32, y: f32) -> f32 {
    let (half_width, half_height) = (rect.width / 2.0, rect.height / 2.0);
    distance(
        x - rect.x - half_width,
        y - rect.y - half_height,
        half_width,
        half_height,
        radius,
    )
}

fn middle(column: usize) -> f32 {
    column as f32 + 0.5
}

/// Which of these columns are so far from the left and right edge of a rounded box that they are all the same, where
/// nothing changes any more from `depth` inside of the edge on.
fn even(rect: &Rect, radius: f32, depth: f32, columns: &Range<usize>) -> Range<usize> {
    let away = radius.max(depth);
    let first = (rect.x + away - 0.5).ceil().max(0.0) as usize;
    let end = (rect.x + rect.width - away + 0.5).floor().max(0.0) as usize;
    let first = first.clamp(columns.start, columns.end);
    first..end.clamp(first, columns.end)
}

fn blend(pixel: &mut Pixel, source: Pixel, coverage: f32) {
    let rest = 1.0 - source[3] * (coverage / 255.0);
    for (below, above) in pixel.iter_mut().zip(source) {
        *below = above * coverage + *below * rest;
    }
}

/// The same for many, with one color.
fn blend_all(pixels: &mut [Pixel], source: Pixel, coverage: f32) {
    if coverage > 0.0 && source[3] > 0.0 {
        for pixel in pixels {
            blend(pixel, source, coverage);
        }
    }
}

/// Goes along a row, where the columns `even` are all the same: calls `same` for all of them, with the place of one of them,
/// and `each` for each of the others.
fn along(
    columns: &Range<usize>,
    even: &Range<usize>,
    pixels: &mut [Pixel],
    same: impl Fn(f32, &mut [Pixel]),
    each: impl Fn(f32, &mut Pixel),
) {
    let (left, rest) = pixels.split_at_mut(even.start - columns.start);
    let (inside, right) = rest.split_at_mut(even.len());
    for (column, pixel) in (columns.start..).zip(left) {
        each(middle(column), pixel);
    }
    if !inside.is_empty() {
        same(middle(even.start + even.len() / 2), inside);
    }
    for (column, pixel) in (even.end..).zip(right) {
        each(middle(column), pixel);
    }
}

/// Whether a row of a rounded box is at least so deep inside everywhere: if both ends are, everything between them is.
fn is_inside(rect: &Rect, radius: f32, depth: f32, y: f32, row: &Range<usize>) -> bool {
    let ends = [middle(row.start), middle(row.end.max(1) - 1)];
    ends.iter().all(|x| edge(rect, radius, *x, y) <= -depth)
}

impl Shared<'_> {
    /// Draws a row that it covers, so that nothing shows through. Returns whether it is one.
    fn cover(&self, y: f32, row: &Range<usize>, line: &mut [[u8; 4]], lens: &mut Lens) -> bool {
        match &self.op {
            OpData::Image(image) => {
                let square = image.radius <= 0.0;
                if image.opacity < 1.0
                    || !square && !is_inside(&image.rect, image.radius, 0.5, y, row)
                {
                    return false;
                }
                let pixels = lens.look(&image.picture, &image.rect, y, row, self.span.start);
                let opaque = pixels.iter().fold(255, |all, pixel| all & pixel[3]) == 255;
                if !opaque || pixels.len() != line.len() {
                    return false;
                }
                for (out, [red, green, blue, alpha]) in line.iter_mut().zip(pixels) {
                    *out = [*blue, *green, *red, *alpha];
                }
                true
            }
            OpData::Box(shape) => {
                let depth = 0.5 + shape.border.max(0.0);
                let covers =
                    shape.color[3] >= 255.0 && is_inside(&shape.rect, shape.radius, depth, y, row);
                if covers {
                    let [red, green, blue, alpha] = shape.color.map(to_byte);
                    line.fill([blue, green, red, alpha]);
                }
                covers
            }
            OpData::Shadow(_) => false,
        }
    }

    /// Draws in front of what is there, `pixels` are those of the columns.
    fn blend(&self, y: f32, columns: &Range<usize>, pixels: &mut [Pixel], lens: &mut Lens) {
        match &self.op {
            OpData::Image(image) => {
                let source = lens.look(&image.picture, &image.rect, y, columns, self.span.start);
                image.blend(y, columns, source, pixels);
            }
            OpData::Box(shape) => shape.blend(y, columns, pixels),
            OpData::Shadow(shadow) => shadow.blend(y, columns, pixels),
        }
    }
}

impl ImageData<'_> {
    fn blend(&self, y: f32, columns: &Range<usize>, source: &[[u8; 4]], pixels: &mut [Pixel]) {
        let corner = |x: f32| (0.5 - edge(&self.rect, self.radius, x, y)).clamp(0.0, 1.0);
        let (even, opacity) = if self.radius > 0.0 {
            // Whatever is between the corners is all there
            let even = even(&self.rect, self.radius, 0.5, columns);
            let center = middle(even.start + even.len() / 2);
            (even, self.opacity * corner(center))
        } else {
            (columns.clone(), self.opacity)
        };
        let all = pixels.iter_mut().zip(source).zip(columns.clone());
        let sides = all.filter(|(_, column)| !even.contains(column));
        for ((pixel, source), column) in sides {
            let coverage = self.opacity * corner(middle(column));
            blend(pixel, source.map(f32::from), coverage);
        }
        let inside = even.start - columns.start..even.end - columns.start;
        let pixels = pixels.get_mut(inside.clone()).unwrap_or_default();
        for (pixel, source) in pixels
            .iter_mut()
            .zip(source.get(inside).unwrap_or_default())
        {
            blend(pixel, source.map(f32::from), opacity);
        }
    }
}

impl BoxData<'_> {
    /// How much of a pixel is in the box, and how much of it in what is inside of the border.
    fn coverage(&self, x: f32, y: f32) -> (f32, f32) {
        let distance = edge(&self.rect, self.radius, x, y);
        let outer = (0.5 - distance).clamp(0.0, 1.0);
        let inner = if self.border > 0.0 {
            (0.5 - distance - self.border).clamp(0.0, 1.0)
        } else {
            outer
        };
        (outer, inner)
    }

    fn edge_color(&self, x: f32, y: f32) -> Pixel {
        let (sin, cos) = self.direction;
        let across = (x - self.rect.x) / self.rect.width - 0.5;
        let down = (y - self.rect.y) / self.rect.height - 0.5;
        let position = (across * cos + down * sin) / (cos.abs() + sin.abs()) + 0.5;
        premultiplied(from_oklab(gradient_at(self.gradient, position)))
    }

    fn blend(&self, y: f32, columns: &Range<usize>, pixels: &mut [Pixel]) {
        let depth = 0.5 + self.border.max(0.0);
        let mut even = even(&self.rect, self.radius, depth, columns);
        let (outer, inner) = self.coverage(middle(even.start + even.len() / 2), y);
        if outer > inner && self.gradient.len() > 1 {
            // The upper or lower border, with another color everywhere
            even = columns.end..columns.end;
        }
        let same = |x: f32, pixels: &mut [Pixel]| {
            blend_all(pixels, self.color, inner);
            if outer > inner {
                blend_all(pixels, self.edge_color(x, y), outer - inner);
            }
        };
        let each = |x: f32, pixel: &mut Pixel| {
            let (outer, inner) = self.coverage(x, y);
            if inner > 0.0 {
                blend(pixel, self.color, inner);
            }
            if outer > inner {
                blend(pixel, self.edge_color(x, y), outer - inner);
            }
        };
        along(columns, &even, pixels, same, each);
    }
}

impl ShadowData {
    fn coverage(&self, x: f32, y: f32) -> f32 {
        let from_edge = edge(&self.rect, self.radius, x, y) + self.size;
        let t = (from_edge / (2.0 * self.size).max(0.001)).clamp(0.0, 1.0);
        1.0 - t * t * (3.0 - 2.0 * t)
    }

    fn blend(&self, y: f32, columns: &Range<usize>, pixels: &mut [Pixel]) {
        along(
            columns,
            &even(&self.rect, self.radius, self.size, columns),
            pixels,
            |x, pixels| blend_all(pixels, self.color, self.coverage(x, y)),
            |x, pixel| blend(pixel, self.color, self.coverage(x, y)),
        );
    }
}

fn gradient_at(colors: &[[f32; 4]], position: f32) -> [f32; 4] {
    let scaled = position.clamp(0.0, 1.0) * colors.len().saturating_sub(1) as f32;
    let index = scaled as usize;
    let from = colors.get(index).copied().unwrap_or_default();
    let to = colors.get(index + 1).copied().unwrap_or(from);
    mix(from, to, scaled.fract())
}

/// What of an image is on a target of this size.
fn scaled(bitmap: &Bitmap, rect: &Rect, width: usize, height: usize) -> Bitmap {
    let image = bitmap.pixels();
    let columns = (0..width).map(|x| {
        let u = (middle(x) - rect.x) / rect.width * bitmap.width as f32 - 0.5;
        between(u, bitmap.width as usize)
    });
    let columns: Vec<_> = columns.collect();
    let picture = Picture {
        pixels: image.as_chunks().0,
        width: bitmap.width as usize,
        height: bitmap.height as usize,
        columns: &columns,
    };
    let mut data = vec![0; width * height * 4];
    let threads = threads_for(width * height);
    in_parts(&mut data, width * 4 * 16, threads, |i, part| {
        let mut lens = Lens::default();
        for (y, row) in (i * 16..).zip(part.chunks_mut(width * 4)) {
            let pixels = lens.look(&picture, rect, middle(y), &(0..width), 0);
            for (to, from) in row.as_chunks_mut::<4>().0.iter_mut().zip(pixels) {
                *to = *from;
            }
        }
    });
    Pixels {
        width: width as u32,
        height: height as u32,
        data,
    }
    .into()
}

fn blurred(bitmap: &Bitmap, blur: &Blur, width: usize, height: usize) -> Bitmap {
    // Nobody can tell in a blurred image, and it takes a sixteenth of the time
    let (width, height) = (width.div_ceil(4), height.div_ceil(4));
    let screen = Rect::new(0.0, 0.0, width as f32, height as f32);
    let rect = screen.cover(bitmap.width as f32, bitmap.height as f32);
    let small = scaled(bitmap, &rect, width, height);
    let small = small.pixels();
    let small = small.as_chunks::<4>().0;
    let gain = |c: u8| {
        let c = f32::from(c) / 255.0;
        let half = 0.5 * (2.0 * c.min(1.0 - c)).powf(blur.contrast);
        let c = if c < 0.5 { half } else { 1.0 - half };
        (c * blur.brightness).min(1.0) * 255.0
    };
    let gains: [f32; 256] = std::array::from_fn(|c| gain(c as u8));
    let gain = |c: u8| gains.get(usize::from(c)).copied().unwrap_or_default();

    // Each part is some work: many pixels go into one, several times over
    let threads = threads_for(width * height * 4);
    let mut pixels: Vec<Pixel> = small
        .iter()
        .map(|[r, g, b, a]| [gain(*r), gain(*g), gain(*b), f32::from(*a)])
        .collect();

    let radius = ((blur.size * (1 << blur.passes.min(8)) as f32 / 8.0) as usize).clamp(1, 200);
    for length in [width, height] {
        in_parts(&mut pixels, length * 16, threads, |_, part| {
            let mut before = Vec::new();
            for row in part.chunks_mut(length) {
                for _ in 0..3 {
                    before.clear();
                    before.extend_from_slice(row);
                    box_blur(&before, row, radius);
                }
            }
        });
        let mut turned = vec![[0.0; 4]; pixels.len()];
        transpose(&pixels, &mut turned, length, threads);
        pixels = turned;
    }
    let data = pixels
        .iter()
        .flat_map(|pixel| pixel.map(|c| to_byte(c.clamp(0.0, 255.0))));
    Pixels {
        width: width as u32,
        height: height as u32,
        data: data.collect(),
    }
    .into()
}

fn box_blur(row: &[Pixel], out: &mut [Pixel], radius: usize) {
    let Some(last) = row.len().checked_sub(1) else {
        return;
    };
    let at = |i: usize| row.get(i.min(last)).copied().unwrap_or_default();
    let part = 1.0 / (2 * radius + 1) as f32;
    let mut sum = at(0).map(|c| c * radius as f32);
    for i in 0..=radius {
        for (sum, value) in sum.iter_mut().zip(at(i)) {
            *sum += value;
        }
    }
    for (x, out) in out.iter_mut().enumerate() {
        *out = sum.map(|c| c * part);
        let (enters, leaves) = (at(x + radius + 1), at(x.saturating_sub(radius)));
        for ((sum, enters), leaves) in sum.iter_mut().zip(enters).zip(leaves) {
            *sum += enters - leaves;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::style::Color;

    fn draw(ops: &[Op]) -> Vec<[u8; 4]> {
        let mut data = vec![7; 10 * 10 * 4];
        Painter::default().draw(
            &mut Target {
                data: &mut data,
                width: 10,
                height: 10,
                pitch: 40,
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
    fn only_what_differs_is_drawn_again() {
        let fill = |x, y, color| Op::fill(Rect::new(x, y, 4.0, 4.0), color);
        let back = fill(0.0, 0.0, Color::new(0, 255, 0, 255));
        let round = |x: f32| Op::Box {
            rect: Rect::new(x, 11.5, 7.0, 5.0),
            radius: 2.5,
            color: RED,
            border: 1.0,
            border_color: Gradient::solid(Color::new(0, 0, 255, 100)),
        };
        let shadow = Op::Shadow {
            rect: Rect::new(20.0, 3.0, 4.0, 4.0),
            radius: 1.0,
            color: RED,
            size: 3.0,
        };
        let frames = [
            vec![],
            vec![back.clone(), round(3.0)],
            vec![back.clone(), round(3.7)],
            vec![back.clone(), fill(12.0, 0.0, RED), round(3.7)],
            vec![back.clone(), fill(12.0, 0.0, RED), shadow, round(28.0)],
            vec![back.clone(), round(28.0)],
            vec![back],
        ];
        // The lines are longer than the picture, and what is behind their end isn't ours
        let (width, height, pitch) = (32, 20, 140);
        let new = || vec![9; pitch * height];
        let paint = |data: &mut [u8], before: Option<&[Op]>, ops: &[Op]| {
            let mut target = Target {
                data,
                width,
                height,
                pitch,
            };
            match before {
                Some(before) => Painter::default().redraw(&mut target, before, ops),
                None => Painter::default().draw(&mut target, ops),
            }
        };
        for before in &frames {
            for ops in &frames {
                let (mut expected, mut found) = (new(), new());
                paint(&mut expected, None, ops);
                paint(&mut found, None, before);
                paint(&mut found, Some(before), ops);
                assert_eq!(found, expected);
                assert!(found.chunks(pitch).all(|line| line[128..] == [9; 12]));
            }
        }
        let rows = changed(&frames[1], &frames[2], width, height);
        assert_eq!(rows[5], width..0, "nothing happened there");
        assert_eq!(rows[13], 1..13);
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
