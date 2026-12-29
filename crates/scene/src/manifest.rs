//! What was worked out when the initramfs was built, as it has no fontconfig and none of xkb's files.

use std::cell::RefCell;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Where the splash keeps how long the last boots took. The image has a copy, for as long as the disk is locked.
pub const BOOTS: &str = "/var/lib/greetlock-splash/boots";
/// One picture of each background with a shader. Only root writes there, everybody can read them.
pub const STILLS: &str = "/var/lib/greetlock-splash/stills";
pub const DIRECTORY: &str = "/usr/lib/greetlock-splash";

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Manifest {
    pub font: Vec<Font>,
    /// What was plugged in
    pub display: Vec<Display>,
    pub still: Vec<Still>,
}

/// What a shader looks like on a display, for where nothing draws it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Still {
    /// As the config names it
    pub shader: String,
    /// The pixels of the display
    pub screen: (u32, u32),
    pub file: String,
    pub side: Side,
}

/// The part of a picture that a narrower display shows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Side {
    Left,
    #[default]
    Middle,
    Right,
}

impl Side {
    /// How much of what isn't shown is on the left.
    #[must_use]
    pub fn left(self) -> f32 {
        match self {
            Self::Left => 0.0,
            Self::Middle => 0.5,
            Self::Right => 1.0,
        }
    }
}

/// The firmware's picture says nothing about the display it is on. So that nothing on it changes its size once the driver
/// is there, this is what the driver said.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Display {
    pub pixels: (u32, u32),
    pub scale: f32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Font {
    pub family: String,
    pub weight: u16,
    pub file: PathBuf,
    pub index: u32,
}

thread_local! {
    static FONTS: RefCell<Vec<Font>> = const { RefCell::new(Vec::new()) };
}

impl Manifest {
    #[must_use]
    pub fn load(directory: &Path) -> Self {
        let read = std::fs::read(directory.join("manifest"))
            .map_err(|error| error.to_string())
            .and_then(|bytes| postcard::from_bytes(&bytes).map_err(|error| error.to_string()));
        read.unwrap_or_else(|error| {
            tracing::error!("there will be no text: {error}");
            Self::default()
        })
    }

    /// What `load` reads.
    pub fn compile(&self) -> Result<Vec<u8>, postcard::Error> {
        postcard::to_stdvec(self)
    }

    /// From this directory, which is laid out like `/`.
    pub fn use_fonts(mut self, root: &Path) {
        for font in &mut self.font {
            font.file = within(root, &font.file);
        }
        FONTS.set(self.font);
    }
}

/// Where the copy of a file is.
pub(crate) fn within(root: &Path, path: &Path) -> PathBuf {
    root.join(path.strip_prefix("/").unwrap_or(path))
}

/// For `Fonts`.
#[must_use]
pub fn find(family: &str, weight: u16, characters: &[char]) -> Option<(PathBuf, u32)> {
    if !characters.is_empty() {
        return None;
    }
    FONTS.with_borrow(|fonts| {
        let same = |f: &&Font| f.family == family;
        let exact = fonts.iter().find(|f| same(f) && f.weight == weight);
        let font = exact
            .or_else(|| fonts.iter().find(same))
            .or_else(|| fonts.first())?;
        Some((font.file.clone(), font.index))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn any_font_is_better_than_none() {
        assert_eq!(find("Sans", 400, &[]), None);
        let font = |family: &str, weight, file: &str| Font {
            family: family.into(),
            weight,
            file: file.into(),
            index: 0,
        };
        let manifest = Manifest {
            font: vec![
                font("Sans", 400, "/a"),
                font("Sans", 700, "/b"),
                font("Mono", 400, "/c"),
            ],
            display: vec![Display {
                pixels: (2560, 1600),
                scale: 1.64,
            }],
            still: Vec::new(),
        };
        let bytes = manifest.compile().unwrap();
        assert_eq!(postcard::from_bytes::<Manifest>(&bytes).unwrap(), manifest);
        manifest.use_fonts(Path::new("/copy"));
        for (family, weight, file) in [
            ("Sans", 700, "/b"),
            ("Sans", 500, "/a"),
            ("Mono", 700, "/c"),
            ("Serif", 400, "/a"),
        ] {
            let file = PathBuf::from(format!("/copy{file}"));
            assert_eq!(find(family, weight, &[]), Some((file, 0)));
        }
    }
}
