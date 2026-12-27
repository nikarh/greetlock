//! Text to bitmaps. Somebody else says which files to use, and only those are read.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;

use cosmic_text::fontdb::{Database, ID, Source};
use cosmic_text::{
    Attrs, AttrsList, Buffer, BufferLine, Family, FeatureTag, FontFeatures, FontSystem, LineEnding,
    Metrics, Shaping, SwashCache, SwashContent, Weight, Wrap,
};
use zeroize::Zeroize;

use super::{Bitmap, Pixels, parallel, to_byte};
use crate::style::{Align, Color};

#[derive(Debug, Clone, PartialEq)]
pub struct Style<'a> {
    pub family: &'a str,
    pub weight: u16,
    /// In physical pixels
    pub size: f32,
    pub color: Color,
    pub align: Align,
    pub shadow: Option<Shadow>,
}

/// In physical pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Shadow {
    pub size: f32,
    pub color: Color,
    pub x: f32,
    pub y: f32,
}

/// Text that was drawn. The bitmap is larger than the text by the margin on each side, for what sticks out: the shadow
/// and some glyphs.
#[derive(Clone)]
pub struct Text {
    pub bitmap: Rc<Bitmap>,
    pub width: f32,
    pub height: f32,
    pub margin: f32,
}

/// Says which file has the font of a family and weight, and which one in it. With characters: a font that has them.
pub type Find = fn(&str, u16, &[char]) -> Option<(PathBuf, u32)>;

pub struct Fonts {
    find: Find,
    system: FontSystem,
    cache: SwashCache,
    faces: HashMap<(String, u16), Option<String>>,
    files: HashSet<PathBuf>,
    /// No font has them, so there is no point in asking again
    missing: HashSet<char>,
}

impl Fonts {
    #[must_use]
    pub fn new(find: Find) -> Self {
        let locale = ["LC_ALL", "LC_CTYPE", "LANG"]
            .iter()
            .find_map(|name| std::env::var(name).ok().filter(|v| !v.is_empty()))
            .and_then(|locale| Some(locale.split('.').next()?.replace('_', "-")))
            .filter(|locale| locale != "C" && locale != "POSIX")
            .unwrap_or_else(|| "en-US".into());
        Self {
            find,
            system: FontSystem::new_with_locale_and_db(locale, Database::new()),
            cache: SwashCache::new(),
            faces: HashMap::new(),
            files: HashSet::new(),
            missing: HashSet::new(),
        }
    }

    /// Loads the best font for a family, returns the name it has in the file.
    fn face(&mut self, family: &str, weight: u16) -> Option<String> {
        let key = (family.to_owned(), weight);
        if let Some(face) = self.faces.get(&key) {
            return face.clone();
        }
        let face = (self.find)(family, weight, &[]).and_then(|(file, index)| {
            let ids = self.load(file);
            let db = self.system.db();
            let faces = || ids.iter().filter_map(|id| db.face(*id));
            let face = faces()
                .find(|face| face.index == index)
                .or_else(|| faces().next())?;
            face.families.first().map(|(name, _)| name.clone())
        });
        if face.is_none() {
            tracing::warn!("no font for {family:?}");
        }
        self.faces.insert(key, face.clone());
        face
    }

    fn load(&mut self, file: PathBuf) -> Vec<ID> {
        if self.files.insert(file.clone()) {
            self.system
                .db_mut()
                .load_font_source(Source::File(file))
                .to_vec()
        } else {
            self.system
                .db()
                .faces()
                .filter(|face| matches!(&face.source, Source::File(f) | Source::SharedFile(f, _) if *f == file))
                .map(|face| face.id)
                .collect()
        }
    }

    fn shape(&mut self, text: &str, style: &Style, private: bool) -> Buffer {
        let family = self.face(style.family, style.weight);
        // Digits of the same width: a clock must not move while it runs
        let mut features = FontFeatures::new();
        features.enable(FeatureTag::new(b"tnum"));
        let attrs = Attrs::new()
            .font_features(features)
            .family(family.as_deref().map_or(Family::SansSerif, Family::Name))
            .weight(Weight(style.weight));
        let mut buffer = Buffer::new(
            &mut self.system,
            Metrics::relative(style.size.max(1.0), 1.25),
        );
        buffer.set_wrap(Wrap::None);
        if private {
            // `set_text` leaves a copy behind
            let attrs = AttrsList::new(&attrs);
            let line = BufferLine::new(text, LineEnding::default(), attrs, Shaping::Advanced);
            buffer.lines = vec![line];
        } else {
            buffer.set_text(text, &attrs, Shaping::Advanced, None);
        }
        buffer.shape_until_scroll(&mut self.system, false);
        buffer
    }

    pub fn draw(&mut self, text: &str, style: &Style) -> Text {
        self.draw_as(text, style, false)
    }

    /// For what nobody else may see, in one line. No copy of the text stays in memory, and none of the picture once that
    /// is gone.
    pub fn draw_private(&mut self, line: &str, style: &Style) -> Text {
        self.draw_as(line, style, true)
    }

    fn draw_as(&mut self, text: &str, style: &Style, private: bool) -> Text {
        let mut buffer = self.shape(text, style, private);
        // Glyph 0 stands for one the font doesn't have
        let lacking: Vec<char> = buffer
            .layout_runs()
            .flat_map(|run| {
                run.glyphs
                    .iter()
                    .filter(|g| g.glyph_id == 0)
                    .filter_map(move |g| run.text.get(g.start..g.end))
            })
            .flat_map(str::chars)
            .filter(|c| !self.missing.contains(c))
            .collect();
        if !lacking.is_empty() {
            if let Some((file, _)) = (self.find)(style.family, style.weight, &lacking) {
                self.load(file);
                wipe(buffer);
                buffer = self.shape(text, style, private);
            }
            self.missing.extend(lacking);
        }

        let width = buffer
            .layout_runs()
            .map(|run| run.line_w)
            .fold(0.0, f32::max)
            .ceil();
        let height = buffer
            .layout_runs()
            .map(|run| run.line_top + run.line_height)
            .fold(0.0, f32::max)
            .ceil();
        let shadow = style
            .shadow
            .map_or(0.0, |s| s.size * 2.0 + s.x.abs().max(s.y.abs()));
        let margin = (shadow + style.size * 0.25).ceil();
        let mut canvas = Canvas::new(
            (width + 2.0 * margin) as usize,
            (height + 2.0 * margin) as usize,
        );
        let color = [style.color.r, style.color.g, style.color.b, style.color.a];

        for run in buffer.layout_runs() {
            let indent = match style.align {
                Align::Left => 0.0,
                Align::Center => (width - run.line_w) / 2.0,
                Align::Right => width - run.line_w,
            };
            for glyph in run.glyphs {
                let glyph =
                    glyph.physical((margin + indent.round(), margin + run.line_y.round()), 1.0);
                let Some(image) = self.cache.get_image(&mut self.system, glyph.cache_key) else {
                    continue;
                };
                let (x, y) = (
                    glyph.x + image.placement.left,
                    glyph.y - image.placement.top,
                );
                let glyph_width = image.placement.width as usize;
                if glyph_width == 0 {
                    continue;
                }
                match image.content {
                    SwashContent::Mask => {
                        for (i, coverage) in image.data.iter().enumerate() {
                            let coverage = f32::from(*coverage) / 255.0 * color[3];
                            let pixel = [
                                color[0] * coverage,
                                color[1] * coverage,
                                color[2] * coverage,
                                coverage,
                            ];
                            canvas.blend(x, y, i, glyph_width, pixel);
                        }
                    }
                    SwashContent::Color | SwashContent::SubpixelMask => {
                        for (i, p) in image.data.as_chunks::<4>().0.iter().enumerate() {
                            let alpha = f32::from(p[3]) / 255.0 * color[3];
                            let part = |c: u8| f32::from(c) / 255.0 * alpha;
                            canvas.blend(
                                x,
                                y,
                                i,
                                glyph_width,
                                [part(p[0]), part(p[1]), part(p[2]), alpha],
                            );
                        }
                    }
                }
            }
        }
        if let Some(shadow) = style.shadow {
            canvas.add_shadow(shadow);
        }
        wipe(buffer);
        let bitmap = Bitmap::from(canvas);
        Text {
            bitmap: Rc::new(if private { bitmap.private() } else { bitmap }),
            width,
            height,
            margin,
        }
    }
}

fn wipe(buffer: Buffer) {
    for line in buffer.lines {
        line.into_text().zeroize();
    }
}

struct Canvas {
    width: usize,
    height: usize,
    /// As in a `Bitmap`
    pixels: Vec<u8>,
}

impl Canvas {
    fn new(width: usize, height: usize) -> Self {
        // An absurd font size must not take all of the memory
        let (width, height) = (width.clamp(1, 16384), height.clamp(1, 8192));
        Self {
            width,
            height,
            pixels: vec![0; width * height * 4],
        }
    }

    /// The `i`th pixel of an image that is `stride` wide and starts at `x`, `y`.
    fn blend(&mut self, x: i32, y: i32, i: usize, stride: usize, mut source: [f32; 4]) {
        let (x, y) = (x + (i % stride) as i32, y + (i / stride) as i32);
        let (Ok(x), Ok(y)) = (usize::try_from(x), usize::try_from(y)) else {
            return;
        };
        if x >= self.width || source[3] <= 0.0 {
            return;
        }
        let pixels = self.pixels.as_chunks_mut::<4>().0;
        if let Some(pixel) = pixels.get_mut(y * self.width + x) {
            add_below(&mut source, *pixel);
            *pixel = source.map(part_to_byte);
        }
    }

    fn add_shadow(&mut self, shadow: Shadow) {
        let width = self.width;
        let pixels = self.pixels.as_chunks_mut::<4>().0;
        let mut alpha = vec![0.0; pixels.len()];
        // How far it is to the right and down. What would be outside is left out
        let (dx, dy) = (shadow.x.round() as isize, shadow.y.round() as isize);
        let ahead = |by: isize| usize::try_from(by).unwrap_or(0);
        let rows = pixels.chunks_exact(width).skip(ahead(-dy));
        for (from, to) in rows.zip(alpha.chunks_exact_mut(width).skip(ahead(dy))) {
            let from = from.iter().skip(ahead(-dx));
            for (pixel, alpha) in from.zip(to.iter_mut().skip(ahead(dx))) {
                *alpha = f32::from(pixel[3]) / 255.0;
            }
        }
        let radius = (shadow.size / 2.0).round() as usize;
        let mut other = vec![0.0; alpha.len()];
        for length in [width, self.height] {
            blur_turned(&alpha, &mut other, length, radius);
            std::mem::swap(&mut alpha, &mut other);
        }
        let color = shadow.color;
        let rows = width * 16;
        parallel::in_parts(
            pixels,
            rows,
            parallel::threads_for(alpha.len() / 2),
            |i, pixels| {
                let alpha = alpha.iter().skip(i * rows);
                for (pixel, alpha) in pixels.iter_mut().zip(alpha) {
                    let alpha = alpha * color.a;
                    let shadow = [color.r, color.g, color.b, 1.0].map(|c| part_to_byte(c * alpha));
                    *pixel = match pixel[3] {
                        // Most of them
                        0 => shadow,
                        255 => *pixel,
                        _ => {
                            let mut above = pixel.map(|c| f32::from(c) / 255.0);
                            add_below(&mut above, shadow);
                            above.map(part_to_byte)
                        }
                    };
                }
            },
        );
    }
}

/// Of what is between 0 and 1, or a tiny bit more.
fn part_to_byte(channel: f32) -> u8 {
    to_byte(channel.min(1.0) * 255.0)
}

fn add_below(above: &mut [f32; 4], below: [u8; 4]) {
    let rest = (1.0 - above[3]) / 255.0;
    for (above, below) in above.iter_mut().zip(below) {
        *above += f32::from(below) * rest;
    }
}

/// Blurs up and down, and swaps rows and columns, so doing it twice blurs in both directions. In strips that are independent
/// of each other, and small enough for the caches.
fn blur_turned(values: &[f32], out: &mut [f32], width: usize, radius: usize) {
    const STRIP: usize = 32;
    let height = values.len() / width.max(1);
    let threads = parallel::threads_for(values.len());
    parallel::in_parts(out, height * STRIP, threads, |i, out| {
        let first = i * STRIP;
        let strip = out.len() / height.max(1);
        let rows = values.chunks_exact(width.max(1));
        let mut from: Vec<f32> = rows
            .flat_map(|row| row.get(first..first + strip).unwrap_or_default())
            .copied()
            .collect();
        let mut to = vec![0.0; from.len()];
        // Three boxes come close to a Gaussian
        for _ in 0..3 {
            blur_down(&from, &mut to, strip, radius);
            std::mem::swap(&mut from, &mut to);
        }
        parallel::transpose(&from, out, strip, 1);
    });
}

/// Over so many rows up and down. Beyond the edges is nothing.
fn blur_down(values: &[f32], out: &mut [f32], width: usize, radius: usize) {
    let part = 1.0 / (2 * radius + 1) as f32;
    let row = |y: usize| {
        let start = y * width;
        values.get(start..start + width).unwrap_or_default()
    };
    let mut sums = vec![0.0; width];
    let add = |sums: &mut [f32], y: usize, times: f32| {
        for (sum, value) in sums.iter_mut().zip(row(y)) {
            *sum += value * times;
        }
    };
    for y in 0..radius {
        add(&mut sums, y, 1.0);
    }
    for (y, out) in out.chunks_exact_mut(width).enumerate() {
        add(&mut sums, y + radius, 1.0);
        if y > radius {
            add(&mut sums, y - radius - 1, -1.0);
        }
        for (out, sum) in out.iter_mut().zip(&sums) {
            *out = sum.max(0.0) * part;
        }
    }
}

impl From<Canvas> for Bitmap {
    fn from(canvas: Canvas) -> Self {
        Pixels {
            width: canvas.width as u32,
            height: canvas.height as u32,
            data: canvas.pixels,
        }
        .into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn style(shadow: Option<Shadow>) -> Style<'static> {
        Style {
            family: "sans-serif",
            weight: 400,
            size: 40.0,
            color: Color::new(255, 0, 0, 255),
            align: Align::Center,
            shadow,
        }
    }

    #[test]
    fn draws_in_the_color() {
        let text = Fonts::new(greetlock_fontconfig::find).draw("Hello\nl", &style(None));
        assert!(
            text.width > 40.0 && text.height > 80.0,
            "{} {}",
            text.width,
            text.height
        );
        let pixels = text.bitmap.pixels();
        assert!(pixels.as_chunks::<4>().0.contains(&[255, 0, 0, 255]));
        assert!(
            pixels
                .as_chunks::<4>()
                .0
                .iter()
                .all(|p| p[1] == 0 && p[2] == 0 && p[0] == p[3])
        );
    }

    #[test]
    fn a_shadow_does_not_change_the_size() {
        let mut fonts = Fonts::new(greetlock_fontconfig::find);
        let plain = fonts.draw("Hello", &style(None));
        let shadow = Shadow {
            size: 5.0,
            color: Color::new(0, 0, 255, 255),
            x: 2.0,
            y: 2.0,
        };
        let shadowed = fonts.draw("Hello", &style(Some(shadow)));
        assert_eq!(
            (plain.width, plain.height),
            (shadowed.width, shadowed.height)
        );
        assert!(
            shadowed
                .bitmap
                .pixels()
                .as_chunks::<4>()
                .0
                .iter()
                .any(|p| p[2] > 100)
        );
    }

    #[test]
    fn empty_text() {
        let text = Fonts::new(greetlock_fontconfig::find).draw("", &style(None));
        assert!(text.width.abs() < f32::EPSILON);
    }
}
