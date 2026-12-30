//! Pictures of the backgrounds with a shader, for where nothing draws shaders: the boot splash and a login screen without a
//! GPU. They are drawn when the initramfs is built and kept, since the GPU may not work every time that happens: its driver
//! was just replaced, or this is a system that is only being installed.
//!
//! Every display that was ever there has its own, as a shader fits itself to the shape of the display. Many only show more
//! on a wider one, so one picture is enough for several displays. That isn't guessed: it counts only if a part of the
//! large picture looks like what the shader draws for the smaller display.

use std::collections::BTreeSet;
use std::fs::{File, Permissions};
use std::io::{self, Write};
use std::os::fd::AsFd;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::time::{Duration, Instant};

use greetlock_gl::Gl;
use greetlock_render::{Error, Pixels, Shader};
use greetlock_scene::config::{Background, Config, Scene};
use greetlock_scene::manifest::{STILLS, Side, Still};
use serde::{Deserialize, Serialize};

type Screen = (u32, u32);

/// For one picture. Compiling a shader can take a while, and without a GPU so does drawing it.
const PATIENCE: Duration = Duration::from_secs(20);
/// Without a display that says otherwise
const USUAL: Screen = (1920, 1080);
/// How many displays are remembered. Those that weren't there for the longest time are forgotten
const SEEN: usize = 8;
/// Two pictures are compared in squares, this many from the top to the bottom
const SQUARES: usize = 90;
/// By how much the color of any square may differ, of 255. Edges and stars of the same picture in another size stay below
/// that, and the parts of different pictures come to 30 and more: measured with greetlock's own shaders on 16:9, 16:10 and
/// 21:9
const SAME: f32 = 20.0;
/// And all of them on average, where the same ones come to 0.5. This finds the difference between dark pictures
const SAME_ON_AVERAGE: f32 = 1.0;
const INDEX: &str = "index.toml";

/// What is there, for people to read too.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Index {
    /// The displays, the last one first
    seen: Vec<Screen>,
    still: Vec<Entry>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Entry {
    /// `Background::still`
    shader: String,
    name: String,
    resolution: f32,
    screen: Screen,
    file: String,
    side: Side,
    /// How far the picture is at most from the display's own, of 255
    differs: f32,
}

impl Index {
    fn load() -> Self {
        let text = std::fs::read_to_string(Path::new(STILLS).join(INDEX));
        text.ok()
            .and_then(|text| toml::from_str(&text).ok())
            .unwrap_or_default()
    }

    fn save(&self) -> io::Result<()> {
        let directory = Path::new(STILLS);
        std::fs::create_dir_all(directory)?;
        // The login screen's user reads them, and those who build an image can have a mask that forbids it
        for directory in [Some(directory), directory.parent()].into_iter().flatten() {
            std::fs::set_permissions(directory, Permissions::from_mode(0o755))?;
        }
        let text = toml::to_string(self).map_err(io::Error::other)?;
        let new = directory.join("index.new");
        std::fs::write(&new, text)?;
        std::fs::set_permissions(&new, Permissions::from_mode(0o644))?;
        std::fs::rename(new, directory.join(INDEX))
    }

    fn see(&mut self, screens: &[Screen]) {
        for screen in screens.iter().rev() {
            self.seen.retain(|seen| seen != screen);
            self.seen.insert(0, *screen);
        }
        self.seen.truncate(SEEN);
    }

    fn of<'a>(&'a self, shader: &'a str) -> impl Iterator<Item = &'a Entry> {
        self.still
            .iter()
            .filter(move |entry| entry.shader == shader)
    }

    /// Whether every display has a picture of this one.
    fn has_all(&self, shader: &str, resolution: f32) -> bool {
        self.seen.iter().all(|screen| {
            self.of(shader).any(|entry| {
                entry.screen == *screen
                    && entry.resolution.to_bits() == resolution.to_bits()
                    && Path::new(STILLS).join(&entry.file).exists()
            })
        })
    }
}

/// Remembers the displays, for the next time that pictures are drawn.
pub fn see(screens: &[Screen]) {
    let mut index = Index::load();
    let before = index.clone();
    index.see(screens);
    if index != before {
        let _ = index.save();
    }
}

/// Draws what isn't there yet, for these displays and those that were there before. Without a picture there are the colors
/// of the theme.
pub fn make(configs: &[&Config], screens: &[Screen]) {
    if let Err(error) = try_to_make(configs, screens) {
        tracing::warn!("no new still pictures: {error}");
    }
}

fn try_to_make(configs: &[&Config], screens: &[Screen]) -> io::Result<()> {
    let old = Index::load();
    let mut index = Index {
        seen: old.seen.clone(),
        still: Vec::new(),
    };
    index.see(screens);
    if index.seen.is_empty() {
        index.seen.push(USUAL);
    }
    // The directory has to be there
    index.save()?;
    let backgrounds = configs
        .iter()
        .flat_map(|config| config.background.iter().map(|b| (config.general.scene, b)));
    for (scene, background) in backgrounds {
        let Some(shader) = background.still() else {
            continue;
        };
        let mut background = background.clone();
        if background.scene.unwrap_or(scene) == Scene::Zoom {
            // Only a part of it is seen, and that larger
            background.resolution = 1.0;
        }
        let background = &background;
        if index.of(&shader).next().is_some() {
            continue;
        }
        let kept = Index {
            seen: index.seen.clone(),
            still: old.of(&shader).cloned().collect(),
        };
        if kept.has_all(&shader, background.resolution) {
            index.still.extend(kept.still);
            continue;
        }
        let name = background.shader.as_deref().unwrap_or_default();
        match draw_for_all(background, name, &shader, &index.seen) {
            Ok(new) => index.still.extend(new),
            Err(error) => {
                tracing::warn!("no new still pictures of {name}: {error}");
                // Those for some other displays are better than none
                index.still.extend(kept.still);
            }
        }
    }
    index.save()?;
    // Of backgrounds and displays that nobody has any more
    let files: BTreeSet<&str> = index.still.iter().map(|e| e.file.as_str()).collect();
    for entry in std::fs::read_dir(STILLS)?.flatten() {
        let name = entry.file_name();
        if name != INDEX && !name.to_str().is_some_and(|name| files.contains(name)) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
    Ok(())
}

struct Drawn {
    file: String,
    pixels: Pixels,
}

fn draw_for_all(
    background: &Background,
    name: &str,
    shader: &str,
    screens: &[Screen],
) -> io::Result<Vec<Entry>> {
    let draw = |screen: Screen| {
        let (width, height) = background.part_of(screen);
        let file = format!("{shader}-{width}x{height}.png");
        let path = Path::new(STILLS).join(&file);
        draw_and_keep(name, background.overlay, (width, height), &path)?;
        let pixels = Pixels::open(&path, usize::MAX).map_err(io::Error::other)?;
        Ok::<_, io::Error>(Drawn { file, pixels })
    };
    let mut own = Vec::new();
    for screen in screens {
        own.push((*screen, draw(*screen)?));
    }
    // Which may be the one of a display
    // Nor is there one for an overlay: the colors that are compared say nothing about what it hides
    let large = if own.len() > 1 && !background.overlay {
        draw(around(screens))
            .inspect_err(|e| tracing::info!("no large picture of {name}: {e}"))
            .ok()
    } else {
        None
    };
    let entries = if background.overlay {
        let whole = |(screen, drawn): (Screen, Drawn)| (screen, drawn.file, Side::Middle, 0.0);
        own.into_iter().map(whole).collect()
    } else {
        share(&own, large.as_ref())
    };
    Ok(entries
        .into_iter()
        .map(|(screen, file, side, differs)| {
            let (width, height) = screen;
            tracing::info!("{name} on {width}x{height}: {file}, {side:?}, differs by {differs:.1}");
            Entry {
                shader: shader.into(),
                name: name.into(),
                resolution: background.resolution,
                screen,
                file,
                side,
                differs,
            }
        })
        .collect())
}

/// As high as the highest and as wide in proportion as the widest.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]
fn around(screens: &[Screen]) -> Screen {
    let shape = |(width, height): Screen| width as f32 / height.max(1) as f32;
    let widest = screens.iter().copied().map(shape).fold(0.0, f32::max);
    let height = screens.iter().map(|s| s.1).max().unwrap_or(USUAL.1);
    ((height as f32 * widest).round() as u32, height)
}

type Shared = (Screen, String, Side, f32);

/// The large picture for all displays that it is right for, if those are several. The others have their own, or that of a
/// larger display.
fn share(own: &[(Screen, Drawn)], large: Option<&Drawn>) -> Vec<Shared> {
    let from = |large: &Drawn, screen: Screen, drawn: &Drawn| -> Option<Shared> {
        let (side, differs) = part(&large.pixels, &drawn.pixels)?;
        Some((screen, large.file.clone(), side, differs))
    };
    let fits = |(screen, drawn): &(Screen, Drawn)| from(large?, *screen, drawn);
    let mut found: Vec<Shared> = own.iter().filter_map(fits).collect();
    if found.len() < 2 {
        found.clear();
    }
    let has = |found: &[Shared], screen| found.iter().any(|(of, ..)| *of == screen);
    let mut others: Vec<_> = own.iter().filter(|(s, _)| !has(&found, *s)).collect();
    others.sort_by_key(|(_, drawn)| std::cmp::Reverse(drawn.pixels.height));
    let mut kept: Vec<&Drawn> = Vec::new();
    for (screen, drawn) in others {
        let shared = kept.iter().find_map(|large| from(large, *screen, drawn));
        found.push(shared.unwrap_or_else(|| {
            kept.push(drawn);
            (*screen, drawn.file.clone(), Side::Middle, 0.0)
        }));
    }
    found
}

/// Which side of the large picture looks like the small one, and by how much it differs at most.
fn part(large: &Pixels, small: &Pixels) -> Option<(Side, f32)> {
    let wanted = squares(small, None)?;
    let sides = [Side::Middle, Side::Left, Side::Right].into_iter();
    let compared = sides.filter_map(|side| {
        let found = squares(large, Some((small, side)))?;
        let differences = wanted.iter().flatten().zip(found.iter().flatten());
        let differences: Vec<f32> = differences.map(|(a, b)| (a - b).abs()).collect();
        let most = differences.iter().copied().fold(0.0, f32::max);
        #[allow(clippy::cast_precision_loss)]
        let average = differences.iter().sum::<f32>() / differences.len().max(1) as f32;
        (most <= SAME && average <= SAME_ON_AVERAGE).then_some((side, most))
    });
    compared.min_by(|a, b| a.1.total_cmp(&b.1))
}

/// The colors of a picture in squares, or of the part of it that would be seen in the place of another one.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]
fn squares(picture: &Pixels, instead: Option<(&Pixels, Side)>) -> Option<Vec<[f32; 3]>> {
    let shape = |p: &Pixels| p.width as f32 / p.height as f32;
    let (width, height) = (picture.width as f32, picture.height as f32);
    let (across, left) = match instead {
        Some((of, side)) => {
            let across = height * shape(of);
            // By rounding
            if across > width + 2.0 {
                return None;
            }
            (across.min(width), (width - across).max(0.0) * side.left())
        }
        None => (width, 0.0),
    };
    let columns = (SQUARES as f32 * instead.map_or(shape(picture), |(of, _)| shape(of))).round();
    let mut squares = Vec::new();
    let line = picture.width as usize * 4;
    for row in 0..SQUARES {
        let y = |row: usize| (row as f32 * height / SQUARES as f32) as usize;
        for column in 0..columns as usize {
            let x = |column: usize| (left + column as f32 * across / columns) as usize;
            let mut sum = [0u64; 3];
            let mut count = 0u64;
            for y in y(row)..y(row + 1).max(y(row) + 1) {
                let pixels = picture.data.get(y * line + x(column) * 4..)?;
                let wide = (x(column + 1) - x(column)).max(1);
                for pixel in pixels.as_chunks::<4>().0.iter().take(wide) {
                    for (sum, channel) in sum.iter_mut().zip(pixel) {
                        *sum += u64::from(*channel);
                    }
                    count += 1;
                }
            }
            squares.push(sum.map(|sum| sum as f32 / count.max(1) as f32));
        }
    }
    Some(squares)
}

/// Those of a config that are there.
pub fn of(config: &Config) -> Vec<Still> {
    let index = Index::load();
    let backgrounds = config.background.iter().filter_map(|background| {
        let name = background.shader.as_ref()?;
        Some((name, background.still()?))
    });
    let mut stills = Vec::new();
    for (name, shader) in backgrounds {
        for entry in index.of(&shader) {
            let still = Still {
                shader: name.clone(),
                screen: entry.screen,
                file: Path::new(STILLS).join(&entry.file).display().to_string(),
                side: entry.side,
            };
            if !stills.contains(&still) {
                stills.push(still);
            }
        }
    }
    stills
}

/// Of a PNG file.
fn size_of(file: &Path) -> Option<Screen> {
    let mut head = [0; 24];
    io::Read::read_exact(&mut File::open(file).ok()?, &mut head).ok()?;
    let (start, size) = head.split_at(16);
    let (width, height) = size.split_at(4);
    let number = |bytes: &[u8]| Some(u32::from_be_bytes(bytes.try_into().ok()?));
    start.starts_with(b"\x89PNG").then_some(())?;
    Some((number(width)?, number(height)?))
}

fn draw_and_keep(shader: &str, overlay: bool, size: Screen, file: &Path) -> io::Result<()> {
    let new: PathBuf = file.with_extension("new");
    let mut result = draw_elsewhere(shader, overlay, size, &new, false);
    if let Err(error) = &result {
        tracing::info!("{shader} is drawn without the GPU: {error}");
        result = draw_elsewhere(shader, overlay, size, &new, true);
    }
    let done = result.and_then(|()| {
        std::fs::set_permissions(&new, Permissions::from_mode(0o644))?;
        std::fs::rename(&new, file)
    });
    if done.is_err() {
        let _ = std::fs::remove_file(&new);
    }
    done
}

/// In a process of its own: a driver that crashes or hangs must not take the initramfs with it.
fn draw_elsewhere(
    shader: &str,
    overlay: bool,
    size: Screen,
    to: &Path,
    software: bool,
) -> io::Result<()> {
    let mut command = Command::new(std::env::current_exe()?);
    command
        .args([
            if overlay { "still-overlay" } else { "still" },
            shader,
            &size.0.to_string(),
            &size.1.to_string(),
        ])
        .stdin(Stdio::null())
        .stdout(File::create(to)?)
        // Nobody needs what the driver compiles for one picture
        .env("MESA_SHADER_CACHE_DISABLE", "true")
        .env("__GL_SHADER_DISK_CACHE", "0");
    if software {
        // Mesa draws it with the processor, whosever GPU this is
        command
            .env("LIBGL_ALWAYS_SOFTWARE", "1")
            .env("GBM_ALWAYS_SOFTWARE", "1")
            .env("GBM_BACKEND", "dri")
            .env(
                "__EGL_VENDOR_LIBRARY_FILENAMES",
                "/usr/share/glvnd/egl_vendor.d/50_mesa.json",
            );
    }
    let mut child = command.spawn()?;
    let deadline = Instant::now() + PATIENCE;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::new(io::ErrorKind::TimedOut, "it took too long"));
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    if !status.success() {
        return Err(io::Error::other(format!("the drawing ended with {status}")));
    }
    if size_of(to) != Some(size) {
        return Err(io::Error::other("there is no picture"));
    }
    Ok(())
}

/// The first picture of a shader, as a PNG file on the standard output. This is the process of its own.
pub fn draw(shader: &str, overlay: bool, size: Screen) -> Result<(), Error> {
    let background = Background {
        shader: Some(shader.into()),
        overlay,
        ..Background::default()
    };
    let shader = background.shader();
    let shader = Rc::new(shader.ok_or_else(|| Error("there is no such shader".into()))?);
    let picture = draw_on_any(&shader, size)?;
    let file = picture.to_png().map_err(|e| Error(e.to_string()))?;
    let written = io::stdout().write_all(&file);
    written.map_err(|e| Error(e.to_string()))
}

fn draw_on_any(shader: &Rc<Shader>, size: Screen) -> Result<Pixels, Error> {
    let mut last = Error("there is no graphics card".into());
    // Those that only draw come first: opening one with displays could take them from somebody
    for kind in ["renderD", "card"] {
        for entry in std::fs::read_dir("/dev/dri")
            .into_iter()
            .flatten()
            .flatten()
        {
            if !entry.file_name().to_string_lossy().starts_with(kind) {
                continue;
            }
            let card = File::options().read(true).write(true).open(entry.path());
            let drawn = card
                .map_err(|e| Error(e.to_string()))
                .and_then(|card| Gl::on_card(card.as_fd())?.still(shader, size));
            match drawn {
                Ok(picture) => return Ok(picture),
                Err(error) => last = Error(format!("{}: {error}", entry.path().display())),
            }
        }
    }
    Err(last)
}

#[cfg(test)]
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss
)]
mod tests {
    use super::*;

    /// A picture whose colors depend on the place, in parts of the height from the left, and on the shape.
    fn picture(width: u32, height: u32, color: impl Fn(f32, f32, f32) -> f32) -> Drawn {
        let shape = width as f32 / height as f32;
        let mut data = Vec::new();
        for y in 0..height {
            for x in 0..width {
                let at = |v: u32| (v as f32 + 0.5) / height as f32;
                let color = (color(at(x), at(y), shape).clamp(0.0, 1.0) * 255.0) as u8;
                data.extend([color, color / 2, 255 - color, 255]);
            }
        }
        Drawn {
            file: format!("{width}x{height}"),
            pixels: Pixels {
                width,
                height,
                data,
            },
        }
    }

    fn waves(x: f32, y: f32) -> f32 {
        0.5 + 0.25 * (x * 9.0).sin() + 0.25 * (y * 7.0 + x * 2.0).sin()
    }

    fn shared(color: impl Fn(f32, f32, f32) -> f32) -> Vec<(String, Side)> {
        let screens = [(344, 144), (256, 160), (256, 144)];
        assert_eq!(around(&screens), (382, 160));
        let own = screens.map(|screen| (screen, picture(screen.0, screen.1, &color)));
        let large = picture(382, 160, &color);
        let found = share(&own, Some(&large));
        let of = |screen: Screen| found.iter().find(|(of, ..)| *of == screen);
        let found = screens
            .map(|screen| of(screen).unwrap().clone())
            .into_iter();
        found.map(|(_, file, side, _)| (file, side)).collect()
    }

    #[test]
    fn one_picture_for_many_displays() {
        let large = |side| ("382x160".to_owned(), side);
        // Those narrower than it show a part of it, and the widest shows all, from wherever that is counted
        for (side, from) in [(Side::Left, 0.0), (Side::Middle, 0.5), (Side::Right, 1.0)] {
            let found = shared(|x, y, shape| waves(x - shape * from, y));
            assert_eq!(found[1..], [large(side), large(side)], "{side:?}");
            assert_eq!(found[0].0, "382x160");
        }
    }

    #[test]
    fn what_fits_itself_to_the_display_is_not_shared() {
        // Stretched, and something small that is elsewhere
        let stretched = shared(|x, y, shape| waves(x / shape * 2.0, y));
        let sun = shared(|x, y, shape| {
            let sun = (x - shape * 0.7).hypot(y - 0.3) < 0.1;
            waves(x, y) * 0.7 + if sun { 0.3 } else { 0.0 }
        });
        for found in [stretched, sun] {
            let files: Vec<_> = found.iter().map(|(file, _)| file.as_str()).collect();
            assert_eq!(files, ["344x144", "256x160", "256x144"]);
        }
    }

    #[test]
    fn displays_of_the_same_shape_share() {
        let sun = |x: f32, y: f32, shape: f32| {
            let sun = (0.1 - (x - shape * 0.7).hypot(y - 0.3)) * 30.0;
            waves(x, y) * 0.7 + 0.3 * sun.clamp(0.0, 1.0)
        };
        let own = [(384, 216), (688, 288), (512, 288)];
        let own = own.map(|screen: Screen| (screen, picture(screen.0, screen.1, sun)));
        let found = share(&own, Some(&picture(688, 288, sun)));
        let small = found.iter().find(|(screen, ..)| *screen == (384, 216));
        assert_eq!(small.unwrap().1, "512x288");
    }

    #[test]
    fn the_last_displays_are_remembered() {
        let mut index = Index::default();
        for width in 1..=20 {
            index.see(&[(width, 1)]);
        }
        index.see(&[(15, 1), (30, 1)]);
        assert_eq!(index.seen.len(), SEEN);
        assert_eq!(index.seen[..3], [(15, 1), (30, 1), (20, 1)]);
        let text = toml::to_string(&index).unwrap();
        assert_eq!(toml::from_str::<Index>(&text).unwrap(), index);
    }

    #[test]
    fn a_picture_says_its_size() {
        let file = std::env::temp_dir().join(format!("greetlock-still-{}", std::process::id()));
        let drawn = picture(300, 2, |_, _, _| 1.0);
        std::fs::write(&file, drawn.pixels.to_png().unwrap()).unwrap();
        assert_eq!(size_of(&file), Some((300, 2)));
        std::fs::write(&file, "something else that is long enough").unwrap();
        assert_eq!(size_of(&file), None);
        std::fs::remove_file(file).unwrap();
    }

    #[test]
    fn a_picture_of_the_config_stays() {
        let text = "[[background]]\nshader = \"glow\"\npath = \"/a.png\"\n[[background]]\ncolor = \"#102030\"\n";
        let config = Config::parse(text, Path::new("test")).unwrap();
        assert!(config.background.iter().all(|b| b.still().is_none()));
        assert_eq!(of(&config), []);
    }
}
