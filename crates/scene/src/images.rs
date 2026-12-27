//! Images from files, decoded on threads of their own: a slow disk or a huge file must not hold up the lock screen.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use greetlock_render::style::Color;
use greetlock_render::{Bitmap, Pixels, icon::Icon};

use crate::manifest;

/// Pictures of users are kept as squares with no more pixels than this at a side.
const PORTRAIT: u32 = 512;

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
}

impl Wanted {
    fn read(self) -> Decoded {
        let pixels = match Pixels::open(&self.file) {
            Ok(pixels) if self.portrait => Some(pixels.square(PORTRAIT)),
            Ok(pixels) => Some(pixels),
            // Not everybody has a picture
            Err(error) if self.portrait => {
                tracing::debug!("{error}");
                None
            }
            Err(error) => {
                tracing::warn!("{error}");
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
    /// As it was read, and in the size it was drawn in last
    Ready(Pixels, Option<Rc<Bitmap>>),
    Broken,
}

enum Image {
    Loading,
    Ready(Rc<Bitmap>),
    Broken,
}

pub struct Images {
    images: HashMap<String, Image>,
    faces: HashMap<String, Face>,
    icons: Vec<(Icon, u32, Color, Rc<Bitmap>)>,
    /// Hands it over right away, or later
    deliver: Box<dyn Fn(Wanted) -> Option<Decoded>>,
}

impl Images {
    pub fn new<F>(deliver: F) -> Self
    where
        F: Fn(Decoded) + Clone + Send + 'static,
    {
        Self::with(move |wanted: Wanted| {
            let deliver = deliver.clone();
            std::thread::spawn(move || deliver(wanted.read()));
            None
        })
    }

    fn with(deliver: impl Fn(Wanted) -> Option<Decoded> + 'static) -> Self {
        Self {
            images: HashMap::new(),
            faces: HashMap::new(),
            icons: Vec::new(),
            deliver: Box::new(deliver),
        }
    }

    /// Reads them when they are first needed, for where the files are in memory anyway: in this directory, which is laid out
    /// like `/`.
    #[must_use]
    pub fn waiting(root: PathBuf) -> Self {
        Self::with(move |mut wanted: Wanted| {
            wanted.file = manifest::within(&root, &wanted.file);
            let (path, portrait) = (wanted.path.clone(), wanted.portrait);
            // A decoder that panics only ends its thread
            let thread = std::thread::spawn(move || wanted.read());
            Some(thread.join().unwrap_or(Decoded {
                path,
                portrait,
                pixels: None,
            }))
        })
    }

    /// None until it is there. Starts reading it the first time.
    pub fn get(&mut self, path: &str) -> Option<Rc<Bitmap>> {
        match self.images.get(path) {
            Some(Image::Ready(bitmap)) => Some(bitmap.clone()),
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
                    drawn.take_if(|drawn| drawn.width() != wanted);
                    let new = || Rc::new(Bitmap::from(pixels.square(wanted)).scaled());
                    return Portrait::Ready(drawn.get_or_insert_with(new).clone());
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
        let decoded = (self.deliver)(Wanted {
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
            let face = pixels.map_or(Face::Broken, |pixels| Face::Ready(pixels, None));
            self.faces.insert(path, face);
        } else {
            let image = pixels.map_or(Image::Broken, |pixels| {
                Image::Ready(Rc::new(Bitmap::from(pixels).scaled()))
            });
            self.images.insert(path, image);
        }
    }

    #[must_use]
    pub fn are_loading(&self) -> bool {
        self.images.values().any(|i| matches!(i, Image::Loading))
            || self.faces.values().any(|f| matches!(f, Face::Loading))
    }

    #[cfg(test)]
    #[must_use]
    pub fn for_tests() -> Self {
        Self::with(|_| None)
    }
}

fn expand_home(path: &str) -> PathBuf {
    match (path.strip_prefix("~/"), std::env::var_os("HOME")) {
        (Some(rest), Some(home)) => Path::new(&home).join(rest),
        _ => path.into(),
    }
}
