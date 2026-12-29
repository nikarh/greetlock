//! Images from files, decoded on threads of their own: a slow disk or a huge file must not hold up the lock screen.

use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc;

use greetlock_render::style::Color;
use greetlock_render::{Bitmap, Pixels, decode, icon::Icon};

use crate::avatars::{self, Avatars};
use crate::config::General;
use crate::manifest::{self, Side, Still};

/// In how many sizes the picture of a user is kept: displays of different scales show it in different ones, and a size that
/// changes goes through many.
const SIZES: usize = 8;

/// Says that a file was read, or that it can't be.
pub struct Decoded {
    path: String,
    portrait: bool,
    pixels: Option<Pixels>,
}

/// What to read.
struct Wanted {
    file: PathBuf,
    path: String,
    portrait: bool,
    /// Of the pixels in bytes
    most: usize,
}

impl Wanted {
    fn read(self) -> Decoded {
        self.read_with(Pixels::open)
    }

    fn read_with(self, open: impl Fn(&Path, usize) -> Result<Pixels, decode::Error>) -> Decoded {
        let read = || open(&self.file, self.most);
        // Otherwise a decoder that panics would leave everybody waiting for it
        let read = catch_unwind(AssertUnwindSafe(read))
            .unwrap_or_else(|_| Err("the decoder crashed".into()));
        let file = self.file.display();
        let pixels = match read {
            Ok(pixels) => Some(pixels),
            Err(error @ decode::Error::TooLarge { .. }) => {
                let setting = if self.portrait {
                    "avatar_memory"
                } else {
                    "picture_memory"
                };
                tracing::warn!("{file}: {error}, see {setting} in [general]");
                None
            }
            // Not everybody has a picture
            Err(error) if self.portrait => {
                tracing::debug!("{file}: {error}");
                None
            }
            Err(error) => {
                tracing::warn!("{file}: {error}");
                None
            }
        };
        Decoded {
            path: self.path,
            portrait: self.portrait,
            pixels,
        }
    }
}

/// The picture of a user.
pub enum Portrait {
    Loading,
    Ready(Rc<Bitmap>),
    None,
}

enum Face {
    Loading,
    /// As it was read, and in the sizes it was drawn in last
    Ready(Pixels, Vec<Rc<Bitmap>>),
    Broken,
}

enum Image {
    Loading,
    /// Read, but not shown yet: it takes a while until it can be drawn
    Arriving(Rc<Bitmap>),
    Ready(Rc<Bitmap>),
    Broken,
}

pub struct Images {
    images: HashMap<String, Image>,
    stills: Vec<Still>,
    faces: HashMap<String, Face>,
    icons: Vec<(Icon, u32, Color, Rc<Bitmap>)>,
    /// Of the pixels of a picture and of a portrait in bytes
    limits: (usize, usize),
    shows_arriving: bool,
    /// Hands it over right away, or later
    deliver: Box<dyn Fn(Wanted) -> Option<Decoded>>,
}

impl Images {
    pub fn new<F>(config: &General, deliver: F) -> Self
    where
        F: Fn(Decoded) + Clone + Send + 'static,
    {
        let avatars = Avatars::default();
        let portrait = move |path: &Path, most| avatars.open(path, most);
        Self::on_threads(config, PathBuf::from("/"), portrait, deliver)
    }

    /// Reads them in this directory, which is laid out like `/`, and keeps no copies anywhere.
    pub fn within<F>(config: &General, root: PathBuf, deliver: F) -> Self
    where
        F: Fn(Decoded) + Clone + Send + 'static,
    {
        let portrait = |path: &Path, most| {
            let large = Pixels::open(path, most)?;
            Ok(large.square(avatars::SIDE))
        };
        Self::on_threads(config, root, portrait, deliver)
    }

    fn on_threads<F>(
        config: &General,
        root: PathBuf,
        portrait: impl Fn(&Path, usize) -> Result<Pixels, decode::Error> + Send + 'static,
        deliver: F,
    ) -> Self
    where
        F: Fn(Decoded) + Clone + Send + 'static,
    {
        // One after the other, as there can be many of them
        let (portraits, queue) = mpsc::channel::<Wanted>();
        let deliver_portrait = deliver.clone();
        std::thread::spawn(move || {
            for wanted in queue {
                deliver_portrait(wanted.read_with(&portrait));
            }
        });
        Self::with(config, move |mut wanted: Wanted| {
            wanted.file = manifest::within(&root, &wanted.file);
            if wanted.portrait {
                let _ = portraits.send(wanted);
            } else {
                let deliver = deliver.clone();
                std::thread::spawn(move || deliver(wanted.read()));
            }
            None
        })
    }

    fn with(config: &General, deliver: impl Fn(Wanted) -> Option<Decoded> + 'static) -> Self {
        Self {
            images: HashMap::new(),
            stills: Vec::new(),
            faces: HashMap::new(),
            icons: Vec::new(),
            limits: (config.picture_limit(), config.avatar_limit()),
            shows_arriving: false,
            deliver: Box::new(deliver),
        }
    }

    /// None until it is there. Starts reading it the first time.
    pub fn get(&mut self, path: &str) -> Option<Rc<Bitmap>> {
        match self.images.get(path) {
            Some(Image::Ready(bitmap)) => Some(bitmap.clone()),
            Some(Image::Arriving(bitmap)) => self.shows_arriving.then(|| bitmap.clone()),
            Some(Image::Loading | Image::Broken) => None,
            None => {
                self.images.insert(path.into(), Image::Loading);
                self.read(path, false);
                match self.images.get(path) {
                    Some(Image::Ready(bitmap)) => Some(bitmap.clone()),
                    _ => None,
                }
            }
        }
    }

    /// Starts reading them all: which ones the displays need isn't known yet.
    pub fn use_stills(&mut self, stills: Vec<Still>) {
        for still in &stills {
            self.get(&still.file);
        }
        self.stills = stills;
    }

    /// The picture of a shader for a display, or else the one for a display whose shape is the closest.
    #[allow(clippy::cast_precision_loss)]
    pub fn still(&mut self, shader: &str, screen: (u32, u32)) -> Option<(Rc<Bitmap>, Side)> {
        let shape = |(width, height): (u32, u32)| (width as f32 / height.max(1) as f32).ln();
        let away = |still: &&Still| {
            let pixels = still.screen.1.abs_diff(screen.1);
            ((shape(still.screen) - shape(screen)).abs(), pixels)
        };
        let of_it = self.stills.iter().filter(|still| still.shader == shader);
        let best = of_it.min_by(|a, b| {
            let (a, b) = (away(a), away(b));
            a.0.total_cmp(&b.0).then(a.1.cmp(&b.1))
        })?;
        let (file, side) = (best.file.clone(), best.side);
        Some((self.get(&file)?, side))
    }

    /// The first of these that there is, in this size.
    pub fn portrait(&mut self, paths: &[String], size: u32) -> Portrait {
        for path in paths {
            if !self.faces.contains_key(path) {
                self.faces.insert(path.clone(), Face::Loading);
                self.read(path, true);
            }
            match self.faces.get_mut(path) {
                Some(Face::Ready(pixels, drawn)) => {
                    let wanted = size.min(pixels.width);
                    if let Some(known) = drawn.iter().find(|drawn| drawn.width() == wanted) {
                        return Portrait::Ready(known.clone());
                    }
                    let new = Rc::new(Bitmap::from(pixels.square(wanted)).scaled());
                    drawn.truncate(SIZES - 1);
                    drawn.insert(0, new.clone());
                    return Portrait::Ready(new);
                }
                Some(Face::Loading) => return Portrait::Loading,
                Some(Face::Broken) | None => {}
            }
        }
        Portrait::None
    }

    pub fn icon(&mut self, icon: Icon, size: u32, color: Color) -> Rc<Bitmap> {
        let same = |known: &&(Icon, u32, Color, Rc<Bitmap>)| {
            known.0 == icon && known.1 == size && known.2 == color
        };
        if let Some((.., bitmap)) = self.icons.iter().find(same) {
            return bitmap.clone();
        }
        let bitmap = Rc::new(icon.draw(size, color));
        self.icons.push((icon, size, color, bitmap.clone()));
        bitmap
    }

    fn read(&mut self, path: &str, portrait: bool) {
        let (picture, avatar) = self.limits;
        let decoded = (self.deliver)(Wanted {
            most: if portrait { avatar } else { picture },
            file: expand_home(path),
            path: path.into(),
            portrait,
        });
        if let Some(decoded) = decoded {
            self.loaded(decoded);
        }
    }

    pub fn loaded(&mut self, decoded: Decoded) {
        let Decoded {
            path,
            portrait,
            pixels,
        } = decoded;
        if portrait {
            let face = pixels.map_or(Face::Broken, |pixels| Face::Ready(pixels, Vec::new()));
            self.faces.insert(path, face);
        } else {
            let image = pixels.map_or(Image::Broken, |pixels| {
                Image::Ready(Rc::new(Bitmap::from(pixels).scaled()))
            });
            self.images.insert(path, image);
        }
    }

    /// As `loaded`, but nothing shows it before `arrived`. None if there is nothing to do before that.
    pub fn arrives(&mut self, decoded: Decoded) -> Option<Rc<Bitmap>> {
        let path = decoded.path.clone();
        let portrait = decoded.portrait;
        self.loaded(decoded);
        let image = self.images.get_mut(&path).filter(|_| !portrait)?;
        let Image::Ready(bitmap) = image else {
            return None;
        };
        let bitmap = bitmap.clone();
        *image = Image::Arriving(bitmap.clone());
        Some(bitmap)
    }

    /// For who gets them ready: whether they are there already.
    pub fn show_arriving(&mut self, shown: bool) {
        self.shows_arriving = shown;
    }

    pub fn arrived(&mut self) {
        for image in self.images.values_mut() {
            if let Image::Arriving(bitmap) = image {
                *image = Image::Ready(bitmap.clone());
            }
        }
    }

    #[must_use]
    pub fn are_loading(&self) -> bool {
        let is_shown = |i: &Image| !matches!(i, Image::Loading | Image::Arriving(_));
        !self.images.values().all(is_shown)
            || self.faces.values().any(|f| matches!(f, Face::Loading))
    }

    #[cfg(test)]
    #[must_use]
    pub fn for_tests() -> Self {
        Self::with(&General::default(), |_| None)
    }
}

fn expand_home(path: &str) -> PathBuf {
    match (path.strip_prefix("~/"), std::env::var_os("HOME")) {
        (Some(rest), Some(home)) => Path::new(&home).join(rest),
        _ => path.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wanted(file: &Path, portrait: bool) -> Wanted {
        Wanted {
            file: file.into(),
            path: "/picture".into(),
            portrait,
            most: 1 << 20,
        }
    }

    #[test]
    fn a_decoder_that_panics_is_not_waited_for() {
        for portrait in [false, true] {
            let mut images = Images::for_tests();
            if portrait {
                let _ = images.portrait(&["/picture".into()], 1);
            } else {
                assert!(images.get("/picture").is_none());
            }
            assert!(images.are_loading());
            let wanted = wanted(Path::new("/picture"), portrait);
            images.loaded(wanted.read_with(|_, _| panic!("a picture it can't cope with")));
            assert!(!images.are_loading());
        }
    }

    #[test]
    fn one_that_arrives_is_shown_once_it_is_ready() {
        let mut images = Images::for_tests();
        assert!(images.get("/picture").is_none());
        let picture = || {
            wanted(Path::new("/picture"), false).read_with(|_, _| {
                Ok(Pixels {
                    width: 1,
                    height: 1,
                    data: vec![255; 4],
                })
            })
        };
        let bitmap = images.arrives(picture()).unwrap();
        assert!(images.get("/picture").is_none());
        assert!(images.are_loading());
        images.show_arriving(true);
        assert_eq!(images.get("/picture").unwrap().id(), bitmap.id());
        images.show_arriving(false);
        assert!(images.get("/picture").is_none());
        images.arrived();
        assert_eq!(images.get("/picture").unwrap().id(), bitmap.id());
        assert!(!images.are_loading());
    }

    #[test]
    fn portraits_have_a_limit_of_their_own() {
        let limits = Rc::new(std::cell::RefCell::new(Vec::new()));
        let seen = limits.clone();
        let mut images = Images::with(&General::default(), move |wanted| {
            seen.borrow_mut().push(wanted.most >> 20);
            None
        });
        images.get("/a");
        let _ = images.portrait(&["/b".into()], 1);
        assert_eq!(*limits.borrow(), [512, 64]);
    }

    /// Gray, with something in it that doesn't compress to nothing.
    fn noise(width: u32, height: u32) -> Vec<u8> {
        let mut random = Random(1);
        (0..width * height * 3).map(|_| random.byte() / 8).collect()
    }

    struct Random(u32);

    impl Random {
        /// The usual constants of a linear congruential generator, of which the upper bits are better.
        fn next(&mut self) -> u32 {
            self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            self.0 >> 12
        }

        fn byte(&mut self) -> u8 {
            self.next().to_le_bytes()[0]
        }

        fn below(&mut self, end: usize) -> usize {
            self.next() as usize % end
        }
    }

    /// A PNG says what each part adds up to. Without this the decoder would only ever see that this is wrong.
    fn repair(png: &mut [u8]) {
        let mut at = 8;
        while let Some(length) = png.get(at..at + 4) {
            let length = u32::from_be_bytes(length.try_into().unwrap()) as usize;
            let end = at + 8 + length;
            let Some(part) = png.get(at + 4..end) else {
                return;
            };
            let sum = part.iter().fold(u32::MAX, |sum, byte| {
                (0..8).fold(sum ^ u32::from(*byte), |sum, _| {
                    (sum >> 1) ^ (0xEDB8_8320 & (sum & 1).wrapping_neg())
                })
            });
            if let Some(place) = png.get_mut(end..end + 4) {
                place.copy_from_slice(&(!sum).to_be_bytes());
            }
            at = end + 4;
        }
    }

    #[test]
    fn broken_pictures_are_only_missing() {
        let mut png = Vec::new();
        let mut encoder = png::Encoder::new(&mut png, 40, 30);
        encoder.set_color(png::ColorType::Rgb);
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(&noise(40, 30)).unwrap();
        writer.finish().unwrap();
        let mut webp = Vec::new();
        image_webp::WebPEncoder::new(&mut webp)
            .encode(&noise(40, 30), 40, 30, image_webp::ColorType::Rgb8)
            .unwrap();
        let jpegs = [
            &include_bytes!("../../render/src/test/rgb.jpg")[..],
            include_bytes!("../../render/src/test/progressive.jpg"),
            include_bytes!("../../render/src/test/cmyk.jpg"),
        ];
        let path = std::env::temp_dir().join(format!("greetlock-broken-{}", std::process::id()));
        let read = |content: &[u8]| {
            std::fs::write(&path, content).unwrap();
            wanted(&path, true).read().pixels
        };
        let mut random = Random(7);
        for whole in [&png[..], &webp].into_iter().chain(jpegs) {
            assert!(read(whole).is_some());
            for turn in 0..600 {
                let mut broken = whole.to_vec();
                if turn % 3 == 0 {
                    broken.truncate(random.below(whole.len()));
                } else {
                    // The start, with the sizes, as often as all of the rest
                    let end = if turn % 2 == 0 { 40 } else { whole.len() };
                    for _ in 0..=random.below(3) {
                        let at = random.below(end);
                        broken[at] = random.byte();
                    }
                }
                if whole == png {
                    repair(&mut broken);
                }
                if let Some(pixels) = read(&broken) {
                    let (width, height) = (pixels.width as usize, pixels.height as usize);
                    assert_eq!(pixels.data.len(), width * height * 4);
                }
            }
        }
        std::fs::remove_file(path).unwrap();
    }
}
