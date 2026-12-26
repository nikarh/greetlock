//! Images from files, decoded on threads of their own: a slow disk or a huge file must not hold up the lock screen.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use greetlock_render::{Bitmap, Pixels};

/// Says that a file was read, or that it can't be.
pub type Decoded = (String, Option<Pixels>);

enum Image {
    Loading,
    Ready(Rc<Bitmap>),
    Broken,
}

pub struct Images {
    images: HashMap<String, Image>,
    deliver: Box<dyn Fn(PathBuf, String)>,
}

impl Images {
    pub fn new<F>(deliver: F) -> Self
    where
        F: Fn(Decoded) + Clone + Send + 'static,
    {
        let deliver = move |file: PathBuf, path: String| {
            let deliver = deliver.clone();
            std::thread::spawn(move || {
                let pixels = Pixels::open(&file)
                    .inspect_err(|error| tracing::warn!("{error}"))
                    .ok();
                deliver((path, pixels));
            });
        };
        Self {
            images: HashMap::new(),
            deliver: Box::new(deliver),
        }
    }

    /// None until it is there. Starts reading it the first time.
    pub fn get(&mut self, path: &str) -> Option<Rc<Bitmap>> {
        match self.images.get(path) {
            Some(Image::Ready(bitmap)) => Some(bitmap.clone()),
            Some(Image::Loading | Image::Broken) => None,
            None => {
                self.images.insert(path.into(), Image::Loading);
                (self.deliver)(expand_home(path), path.into());
                None
            }
        }
    }

    pub fn loaded(&mut self, (path, pixels): Decoded) {
        let image = pixels.map_or(Image::Broken, |pixels| {
            Image::Ready(Rc::new(Bitmap::from(pixels).scaled()))
        });
        self.images.insert(path, image);
    }

    #[must_use]
    pub fn are_loading(&self) -> bool {
        self.images.values().any(|i| matches!(i, Image::Loading))
    }

    #[cfg(test)]
    #[must_use]
    pub fn for_tests() -> Self {
        Self {
            images: HashMap::new(),
            deliver: Box::new(|_, _| {}),
        }
    }
}

fn expand_home(path: &str) -> PathBuf {
    match (path.strip_prefix("~/"), std::env::var_os("HOME")) {
        (Some(rest), Some(home)) => Path::new(&home).join(rest),
        _ => path.into(),
    }
}
