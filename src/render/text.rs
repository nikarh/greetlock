//! Text to bitmaps. fontconfig says which files to use, so that the fonts are the ones of the rest of the desktop, and
//! only those files are read.
#![allow(unsafe_code)]

use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, CString, OsStr, c_char, c_int, c_void};
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;
use std::ptr::null_mut;
use std::rc::Rc;

use cosmic_text::fontdb::{Database, ID, Source};
use cosmic_text::{
    Attrs, Buffer, Family, FeatureTag, FontFeatures, FontSystem, Metrics, Shaping, SwashCache,
    SwashContent, Weight, Wrap,
};

use super::{Bitmap, Pixels};
use crate::config::{Align, Color};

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

pub struct Fonts {
    system: FontSystem,
    cache: SwashCache,
    faces: HashMap<(String, u16), Option<String>>,
    files: HashSet<PathBuf>,
    /// No font has them, so there is no point in asking again
    missing: HashSet<char>,
}

impl Fonts {
    pub fn new() -> Self {
        let locale = ["LC_ALL", "LC_CTYPE", "LANG"]
            .iter()
            .find_map(|name| std::env::var(name).ok().filter(|v| !v.is_empty()))
            .and_then(|locale| Some(locale.split('.').next()?.replace('_', "-")))
            .filter(|locale| locale != "C" && locale != "POSIX")
            .unwrap_or_else(|| "en-US".into());
        Self {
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
        let face = find_font(family, weight, &[]).and_then(|(file, index)| {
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

    fn shape(&mut self, text: &str, style: &Style) -> Buffer {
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
        buffer.set_text(text, &attrs, Shaping::Advanced, None);
        buffer.shape_until_scroll(&mut self.system, false);
        buffer
    }

    pub fn draw(&mut self, text: &str, style: &Style) -> Text {
        let mut buffer = self.shape(text, style);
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
            if let Some((file, _)) = find_font(style.family, style.weight, &lacking) {
                self.load(file);
                buffer = self.shape(text, style);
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
        Text {
            bitmap: Rc::new(canvas.into()),
            width,
            height,
            margin,
        }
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
            *pixel = source.map(to_byte);
        }
    }

    fn add_shadow(&mut self, shadow: Shadow) {
        let pixels = self.pixels.as_chunks_mut::<4>().0;
        let mut alpha = vec![0.0; pixels.len()];
        let (dx, dy) = (shadow.x.round() as isize, shadow.y.round() as isize);
        for (i, pixel) in pixels.iter().enumerate() {
            let x = (i % self.width) as isize + dx;
            let y = (i / self.width) as isize + dy;
            if pixel[3] > 0
                && (0..self.width as isize).contains(&x)
                && let Some(alpha) = usize::try_from(y)
                    .ok()
                    .and_then(|y| alpha.get_mut(y * self.width + x as usize))
            {
                *alpha = f32::from(pixel[3]) / 255.0;
            }
        }
        // Three boxes come close to a Gaussian
        let radius = (shadow.size / 2.0).round() as usize;
        for _ in 0..3 {
            alpha = blur_transposed(&alpha, self.width, radius);
            alpha = blur_transposed(&alpha, self.height, radius);
        }
        let color = shadow.color;
        for (pixel, alpha) in pixels.iter_mut().zip(alpha) {
            let alpha = alpha * color.a;
            let shadow = [color.r, color.g, color.b, 1.0].map(|c| to_byte(c * alpha));
            let mut above = pixel.map(|c| f32::from(c) / 255.0);
            add_below(&mut above, shadow);
            *pixel = above.map(to_byte);
        }
    }
}

fn add_below(above: &mut [f32; 4], below: [u8; 4]) {
    let rest = (1.0 - above[3]) / 255.0;
    for (above, below) in above.iter_mut().zip(below) {
        *above += f32::from(below) * rest;
    }
}

fn to_byte(channel: f32) -> u8 {
    (channel.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
}

fn blur_transposed(values: &[f32], width: usize, radius: usize) -> Vec<f32> {
    let height = values.len() / width.max(1);
    let mut out = vec![0.0; values.len()];
    for (y, row) in values.chunks_exact(width).enumerate() {
        let mut sum: f32 = row.iter().take(radius).sum();
        for x in 0..width {
            sum += row.get(x + radius).copied().unwrap_or(0.0);
            if x > radius {
                sum -= row.get(x - radius - 1).copied().unwrap_or(0.0);
            }
            if let Some(out) = out.get_mut(x * height + y) {
                *out = sum.max(0.0) / (2 * radius + 1) as f32;
            }
        }
    }
    out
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

#[link(name = "fontconfig")]
unsafe extern "C" {
    fn FcPatternCreate() -> *mut c_void;
    fn FcPatternDestroy(pattern: *mut c_void);
    fn FcPatternAddString(pattern: *mut c_void, name: *const c_char, value: *const c_char)
    -> c_int;
    fn FcPatternAddInteger(pattern: *mut c_void, name: *const c_char, value: c_int) -> c_int;
    fn FcPatternAddBool(pattern: *mut c_void, name: *const c_char, value: c_int) -> c_int;
    fn FcPatternAddCharSet(
        pattern: *mut c_void,
        name: *const c_char,
        value: *const c_void,
    ) -> c_int;
    fn FcPatternGetString(
        pattern: *const c_void,
        name: *const c_char,
        n: c_int,
        value: *mut *mut c_char,
    ) -> c_int;
    fn FcPatternGetInteger(
        pattern: *const c_void,
        name: *const c_char,
        n: c_int,
        value: *mut c_int,
    ) -> c_int;
    fn FcCharSetCreate() -> *mut c_void;
    fn FcCharSetDestroy(set: *mut c_void);
    fn FcCharSetAddChar(set: *mut c_void, c: u32) -> c_int;
    fn FcConfigSubstitute(config: *mut c_void, pattern: *mut c_void, kind: c_int) -> c_int;
    fn FcDefaultSubstitute(pattern: *mut c_void);
    fn FcFontMatch(config: *mut c_void, pattern: *mut c_void, result: *mut c_int) -> *mut c_void;
    fn FcWeightFromOpenType(weight: c_int) -> c_int;
}

/// The file of the font that fits best, and which one in it. With `characters`: that has them.
fn find_font(family: &str, weight: u16, characters: &[char]) -> Option<(PathBuf, u32)> {
    let family = CString::new(family).ok()?;
    // SAFETY: fontconfig starts itself on first use. The pattern and the set are ours until destroyed, and adding to a
    // pattern copies. The strings of the match are copied before it is destroyed. Only the main thread uses it.
    unsafe {
        let pattern = FcPatternCreate();
        if pattern.is_null() {
            return None;
        }
        FcPatternAddString(pattern, c"family".as_ptr(), family.as_ptr());
        FcPatternAddInteger(
            pattern,
            c"weight".as_ptr(),
            FcWeightFromOpenType(c_int::from(weight)),
        );
        FcPatternAddBool(pattern, c"outline".as_ptr(), 1);
        if !characters.is_empty() {
            let set = FcCharSetCreate();
            if !set.is_null() {
                for c in characters {
                    FcCharSetAddChar(set, u32::from(*c));
                }
                FcPatternAddCharSet(pattern, c"charset".as_ptr(), set);
                FcCharSetDestroy(set);
            }
        }
        FcConfigSubstitute(null_mut(), pattern, 0);
        FcDefaultSubstitute(pattern);
        let mut result = 0;
        let found = FcFontMatch(null_mut(), pattern, &raw mut result);
        FcPatternDestroy(pattern);
        if found.is_null() {
            return None;
        }
        let mut file = null_mut();
        let mut index = 0;
        let path = (FcPatternGetString(found, c"file".as_ptr(), 0, &raw mut file) == 0
            && !file.is_null())
        .then(|| PathBuf::from(OsStr::from_bytes(CStr::from_ptr(file).to_bytes())));
        FcPatternGetInteger(found, c"index".as_ptr(), 0, &raw mut index);
        FcPatternDestroy(found);
        // The upper half says which named instance of a variable font
        path.map(|path| (path, u32::try_from(index & 0xFFFF).unwrap_or(0)))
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
        let text = Fonts::new().draw("Hello\nl", &style(None));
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
        let mut fonts = Fonts::new();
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
        let text = Fonts::new().draw("", &style(None));
        assert!(text.width.abs() < f32::EPSILON);
    }
}
