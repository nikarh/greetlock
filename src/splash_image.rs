//! What the boot splash needs in the initramfs, which has no fontconfig and none of xkb's files: the config, the pictures
//! and fonts it names, and the keymap, in a directory that is laid out like the image.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use greetlock_display::Devices;
use greetlock_keys::Layout;
use greetlock_scene::config::{self, Config, Mode, SCREENSHOT};
use greetlock_scene::manifest::{self, Font, Manifest};

use crate::keymap::{self, variable};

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
    Manifest(#[from] toml::ser::Error),
}

struct Image<'a>(&'a Path);

impl Image<'_> {
    fn write(&self, path: &str, content: &[u8]) -> Result<(), Error> {
        let to = self.0.join(path.trim_start_matches('/'));
        let write = || {
            std::fs::create_dir_all(to.parent().unwrap_or(self.0))?;
            // Another hook's symlink could point out of the image
            if to.is_symlink() {
                std::fs::remove_file(&to)?;
            }
            std::fs::write(&to, content)
        };
        write().map_err(|source| Error::File {
            path: to.display().to_string(),
            source,
        })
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

pub fn write(config_file: &Path, directory: &Path) -> Result<(), Error> {
    if directory.canonicalize().is_ok_and(|d| d == Path::new("/")) {
        return Err(Error::ThisSystem);
    }
    let image = Image(directory);
    // Without one it has the look it comes with, as everywhere
    let config = if config_file.exists() {
        let config = Config::load(config_file)?;
        let text = std::fs::read(config_file).map_err(|source| Error::File {
            path: config_file.display().to_string(),
            source,
        })?;
        image.write(config::PATH, &text)?;
        if let Some(theme) = config.theme_file() {
            image.copy(theme)?;
        }
        config
    } else {
        Config::built_in()
    };

    for path in pictures(&config) {
        if Path::new(&path).exists() {
            image.copy(Path::new(&path))?;
        } else {
            tracing::warn!("there is no picture {path}");
        }
    }

    let mut manifest = Manifest::default();
    for (family, weight) in fonts(&config) {
        let (file, index) = greetlock_fontconfig::find(&family, weight, &[])
            .ok_or_else(|| Error::Font(family.clone()))?;
        image.copy(&file)?;
        manifest.font.push(Font {
            family,
            weight,
            file,
            index,
        });
    }
    if let Ok(devices) = Devices::new() {
        manifest.display = greetlock_display::plugged(&devices, &config.general.scale);
    }
    let file = |name: &str| format!("{}/{name}", manifest::DIRECTORY);
    image.write(
        &file("manifest.toml"),
        toml::to_string(&manifest)?.as_bytes(),
    )?;

    let read = |path: &str| std::fs::read_to_string(path).unwrap_or_default();
    let layout = keymap::layout(&config)?;
    let keymap = greetlock_keys::compile(&layout).ok_or(Error::Layout(layout))?;
    image.write(&file("keymap"), keymap.as_bytes())?;
    if let Some(compose) = compose(&read("/etc/locale.conf")) {
        image.write(&file("compose"), compose.as_bytes())?;
    }

    // How long the boots took until now
    if Path::new(manifest::BOOTS).exists() {
        image.copy(Path::new(manifest::BOOTS))?;
    }
    // For the clock
    if Path::new("/etc/localtime").exists() {
        image.copy(Path::new("/etc/localtime"))?;
    }
    Ok(())
}

fn shown(mode: Option<Mode>) -> bool {
    mode.is_none_or(|mode| mode == Mode::Splash)
}

fn pictures(config: &Config) -> BTreeSet<String> {
    let backgrounds = config.background.iter().filter(|b| shown(b.mode));
    let backgrounds = backgrounds.filter_map(|b| b.path.clone());
    let images = config.image.iter().filter(|i| shown(i.mode));
    let images = images.map(|i| i.path.clone());
    backgrounds
        .chain(images)
        // Nobody has logged in there
        .filter(|path| path != SCREENSHOT && !path.contains("{user}") && !path.starts_with("~/"))
        .collect()
}

fn fonts(config: &Config) -> BTreeSet<(String, u16)> {
    let labels = config.label.iter().filter(|l| shown(l.mode));
    let labels = labels.map(|l| (&l.font, l.weight));
    let inputs = config.input.iter().filter(|i| shown(i.mode));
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
