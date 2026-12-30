//! What the boot splash needs in the initramfs, which has no fontconfig and none of xkb's files: the config, the pictures
//! and fonts it names, and the keymap, in a directory that is laid out like the image.

use std::collections::BTreeSet;
use std::fs::File;
use std::io::{self, ErrorKind, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use greetlock_display::{Devices, Plugged};
use greetlock_keys::Layout;
use greetlock_os::files;
use greetlock_render::decode::{HEAD, is_picture};
use greetlock_scene::config::{self, Config, Mode, Only, SCREENSHOT};
use greetlock_scene::manifest::{self, Font, Manifest};

use crate::keymap::{self, variable};
use crate::stills;
use crate::ttc;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Config(#[from] config::Error),
    #[error("{path}: {source}")]
    File {
        path: String,
        source: std::io::Error,
    },
    #[error("there is no font for {0:?}")]
    Font(String),
    #[error(transparent)]
    UnknownKeymap(#[from] keymap::Unknown),
    #[error("xkb doesn't know the keyboard layout {0:?}")]
    Layout(Layout),
    #[error("/ is this system and no image")]
    ThisSystem,
    #[error("{0}")]
    Compile(#[from] postcard::Error),
}

struct Image<'a>(&'a Path);

impl Image<'_> {
    /// Only for root, as the original may be.
    fn write(&self, path: &str, content: &[u8]) -> Result<(), Error> {
        let to = self.0.join(path.trim_start_matches('/'));
        let write = || {
            std::fs::create_dir_all(to.parent().unwrap_or(self.0))?;
            // Another hook's symlink could point out of the image
            match std::fs::remove_file(&to) {
                Err(error) if error.kind() != ErrorKind::NotFound => return Err(error),
                _ => {}
            }
            let mut options = File::options();
            let mut file = options.write(true).create_new(true).mode(0o600).open(&to)?;
            file.write_all(content)
        };
        write().map_err(|source| Error::File {
            path: to.display().to_string(),
            source,
        })
    }

    /// Those that the splash draws with. Of a collection only the faces that it needs.
    fn fonts(&self, config: &Config) -> Result<Vec<Font>, Error> {
        let mut found = Vec::new();
        for (family, weight) in fonts(config) {
            let (file, index) = greetlock_fontconfig::find(&family, weight, &[])
                .ok_or_else(|| Error::Font(family.clone()))?;
            found.push(Font {
                family,
                weight,
                file,
                index,
            });
        }
        // The lower half of an index is the face, the upper one a named instance of a variable font
        let face = |index: u32| index & 0xffff;
        let files: BTreeSet<_> = found.iter().map(|font| font.file.clone()).collect();
        for file in files {
            let of_it = found.iter().filter(|font| font.file == file);
            let faces: BTreeSet<u32> = of_it.map(|font| face(font.index)).collect();
            let faces: Vec<u32> = faces.into_iter().collect();
            let path = file.display().to_string();
            let content = std::fs::read(&file).map_err(|source| Error::File {
                path: path.clone(),
                source,
            })?;
            let Some(some) = ttc::only(&content, &faces) else {
                self.write(&path, &content)?;
                continue;
            };
            self.write(&path, &some)?;
            for font in found.iter_mut().filter(|font| font.file == file) {
                let new = faces.iter().position(|kept| *kept == face(font.index));
                let new = new.and_then(|new| u32::try_from(new).ok());
                font.index = font.index & !0xffff | new.unwrap_or_default();
            }
        }
        Ok(found)
    }

    /// To the same place.
    fn copy(&self, path: &Path) -> Result<(), Error> {
        let path = path.display().to_string();
        let content = std::fs::read(&path).map_err(|source| Error::File {
            path: path.clone(),
            source,
        })?;
        self.write(&path, &content)
    }
}

/// Of a picture in bytes. The firmware or the boot loader has to load all of the image, some have not much room for it.
const MOST: u64 = 64 << 20;

/// The config can name one that somebody else than root can replace, with a link to anything.
fn read_picture(path: &str) -> io::Result<Vec<u8>> {
    let mut file = files::open_file(Path::new(path))?;
    let too_large = || io::Error::new(ErrorKind::FileTooLarge, "more than 64 MiB");
    if file.metadata()?.len() > MOST {
        return Err(too_large());
    }
    let mut content = Vec::new();
    Read::by_ref(&mut file)
        .take(HEAD as u64)
        .read_to_end(&mut content)?;
    if !is_picture(&content) {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            "not a PNG, JPEG or WebP picture",
        ));
    }
    // It may still grow, or not say how long it is
    file.take(MOST + 1 - content.len() as u64)
        .read_to_end(&mut content)?;
    if content.len() as u64 > MOST {
        return Err(too_large());
    }
    Ok(content)
}

/// `draws`: also the still pictures that are missing, which can take a while.
pub fn write(config_file: &Path, directory: &Path, draws: bool) -> Result<(), Error> {
    if directory.canonicalize().is_ok_and(|d| d == Path::new("/")) {
        return Err(Error::ThisSystem);
    }
    let image = Image(directory);
    // Without one it has the look it comes with, as everywhere
    let (config, of_others) = if config_file.exists() {
        (
            Config::load_for_splash(config_file)?,
            Config::load(config_file)?,
        )
    } else {
        (Config::built_in(), Config::built_in())
    };
    let displays = Devices::new().map_or_else(
        |_| Vec::new(),
        |devices| greetlock_display::plugged(&devices, &config.general),
    );
    let screens: Vec<_> = displays.iter().map(|display| display.screen).collect();
    if draws {
        // A login screen without a compositor needs them too
        stills::make(&[&config, &of_others], &screens);
    } else {
        stills::see(&screens);
    }
    // Parsed here, so that the splash needs no parser
    let file = |name: &str| format!("{}/{name}", manifest::DIRECTORY);
    image.write(&file("config"), &config.compile()?)?;

    for path in pictures(&config) {
        match read_picture(&path) {
            Ok(content) => image.write(&path, &content)?,
            Err(error) => tracing::warn!("the picture {path} is left out: {error}"),
        }
    }

    let of_splash = Config {
        background: config
            .background
            .iter()
            .filter(|b| shown(&b.mode))
            .cloned()
            .collect(),
        ..Config::default()
    };
    let mut still = stills::of(&of_splash);
    let files: BTreeSet<_> = still.iter().map(|still| still.file.clone()).collect();
    for file in files {
        match read_picture(&file) {
            Ok(content) => image.write(&file, &content)?,
            Err(error) => {
                tracing::warn!("the picture {file} is left out: {error}");
                still.retain(|still| still.file != file);
            }
        }
    }
    let manifest = Manifest {
        font: image.fonts(&config)?,
        display: Plugged::known(&displays),
        still,
    };
    image.write(&file("manifest"), &manifest.compile()?)?;

    let read = |path: &str| std::fs::read_to_string(path).unwrap_or_default();
    let layout = keymap::layout(&config)?;
    let keymap = greetlock_keys::compile(&layout).ok_or(Error::Layout(layout))?;
    image.write(&file("keymap"), keymap.as_bytes())?;
    if let Some(compose) = compose(&read("/etc/locale.conf")) {
        image.write(&file("compose"), compose.as_bytes())?;
    }

    // How long the boots took until now
    match files::read_own(Path::new(manifest::BOOTS)) {
        Ok(boots) => image.write(manifest::BOOTS, &boots)?,
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => tracing::warn!("{}: {error}", manifest::BOOTS),
    }
    // For the clock
    if Path::new("/etc/localtime").exists() {
        image.copy(Path::new("/etc/localtime"))?;
    }
    Ok(())
}

fn shown(mode: &Only<Mode>) -> bool {
    mode.includes(&Mode::Splash)
}

fn pictures(config: &Config) -> BTreeSet<String> {
    let backgrounds = config.background.iter().filter(|b| shown(&b.mode));
    let backgrounds = backgrounds.filter_map(|b| b.path.clone());
    let images = config.image.iter().filter(|i| shown(&i.mode));
    let images = images.map(|i| i.path.clone());
    backgrounds
        .chain(images)
        // Nobody has logged in there
        .filter(|path| path != SCREENSHOT && !path.contains("{user}") && !path.starts_with("~/"))
        .collect()
}

fn fonts(config: &Config) -> BTreeSet<(String, u16)> {
    let labels = config.label.iter().filter(|l| shown(&l.mode));
    let labels = labels.map(|l| (&l.font, l.weight));
    let inputs = config.input.iter().filter(|i| shown(&i.mode));
    let inputs = inputs.map(|i| (&i.font, i.weight));
    labels
        .chain(inputs)
        .map(|(font, weight)| {
            (
                font.as_ref().unwrap_or(&config.general.font).clone(),
                weight,
            )
        })
        // For the log
        .chain([("monospace".into(), 400)])
        .collect()
}

/// The compose sequences of the system's language, in one file.
fn compose(locale: &str) -> Option<String> {
    const LOCALES: &str = "/usr/share/X11/locale";
    let variables = ["LC_ALL", "LC_CTYPE", "LANG"];
    let locale = variables.iter().find_map(|name| variable(locale, name));
    let locale = locale.map(|l| l.replace(".utf8", ".UTF-8"));
    let index = std::fs::read_to_string(format!("{LOCALES}/compose.dir")).ok()?;
    let file = |locale: &str| {
        index.lines().find_map(|line| {
            let (file, name) = line.split_once(':')?;
            (name.trim() == locale).then(|| Path::new(LOCALES).join(file.trim()))
        })
    };
    let file = locale
        .and_then(|locale| file(&locale))
        .or_else(|| file("en_US.UTF-8"))?;
    let mut text = String::new();
    add_compose(&mut text, &file, 0);
    (!text.is_empty()).then_some(text)
}

fn add_compose(to: &mut String, file: &PathBuf, depth: u8) {
    let Ok(text) = std::fs::read_to_string(file) else {
        return;
    };
    for line in text.lines() {
        let include = line.trim().strip_prefix("include");
        if let Some(path) = include.and_then(|i| i.split('"').nth(1)) {
            let path = path
                .replace("%S", "/usr/share/X11/locale")
                .replace("%L", "/usr/share/X11/locale/en_US.UTF-8/Compose");
            if depth < 5 {
                add_compose(to, &path.into(), depth + 1);
            }
        } else {
            to.push_str(line);
            to.push('\n');
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn copies_only_pictures_and_only_for_root() {
        let directory =
            std::env::temp_dir().join(format!("greetlock-image-{}", std::process::id()));
        std::fs::create_dir(&directory).unwrap();
        let path = |name: &str| directory.join(name).display().to_string();
        std::fs::write(path("secret"), "root:x:0:0").unwrap();
        std::fs::write(path("short"), "R").unwrap();
        std::os::unix::fs::symlink("/dev/zero", path("endless")).unwrap();
        for name in ["secret", "short", "endless", "", "none"] {
            assert!(read_picture(&path(name)).is_err(), "{name}");
        }
        let picture = b"\x89PNG\r\n\x1a\nand so on";
        std::fs::write(path("picture"), picture).unwrap();
        assert_eq!(read_picture(&path("picture")).unwrap(), picture);

        // Nothing is written of it, so it takes no room on the disk either
        let file = File::options().write(true).open(path("picture")).unwrap();
        file.set_len(MOST).unwrap();
        assert_eq!(read_picture(&path("picture")).unwrap().len() as u64, MOST);
        file.set_len(MOST + 1).unwrap();
        let read = read_picture(&path("picture")).map(|content| content.len());
        let error = read.unwrap_err();
        assert_eq!(error.kind(), ErrorKind::FileTooLarge);

        let image = Image(&directory);
        // Something else is there already, for all to read
        std::fs::write(path("copy"), "old").unwrap();
        image.write("/copy", picture).unwrap();
        assert_eq!(std::fs::read(path("copy")).unwrap(), picture);
        let mode = std::fs::metadata(path("copy"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn only_what_it_shows() {
        let text = "[[background]]\npath = \"/a.png\"\n[[background]]\nmode = \"lock\"\npath = \"/b.png\"\n\
            [[image]]\npath = \"/faces/{user}.png\"\n[[image]]\nmode = \"splash\"\npath = \"/c.png\"\n\
            [[label]]\nfont = \"Mono\"\nweight = 700\n[[label]]\nmode = \"greeter\"\nfont = \"Serif\"\n";
        let config = Config::parse(text, Path::new("test")).unwrap();
        assert_eq!(
            pictures(&config),
            BTreeSet::from(["/a.png".into(), "/c.png".into()])
        );
        let log = ("monospace".into(), 400);
        assert_eq!(fonts(&config), BTreeSet::from([("Mono".into(), 700), log]));
    }
}
