//! One picture of each background with a shader, for where nothing draws shaders: the boot splash and a login screen
//! without a GPU. It is drawn when the initramfs is built and kept, since the GPU may not work every time that happens: its
//! driver was just replaced, or this is a system that is only being installed.

use std::collections::BTreeSet;
use std::fs::{File, Permissions};
use std::io::{self, Write};
use std::os::fd::AsFd;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::time::{Duration, Instant};

use greetlock_gl::Gl;
use greetlock_render::{Error, Pixels, Shader};
use greetlock_scene::config::{Background, Config};
use greetlock_scene::manifest::{Display, STILLS};

/// For one picture. Compiling a shader can take a while, and without a GPU so does drawing it.
const PATIENCE: Duration = Duration::from_secs(20);
/// Without a display that says otherwise
const USUAL: (u32, u32) = (1920, 1080);

/// The size of the largest display: smaller ones show a part of its picture, or all of it.
fn size(displays: &[Display]) -> (u32, u32) {
    let pixels = displays.iter().map(|display| display.pixels);
    pixels
        .max_by_key(|(width, height)| u64::from(*width) * u64::from(*height))
        .unwrap_or(USUAL)
}

/// Draws those that aren't there yet, in the size of the displays. Without them there are the colors of the theme.
pub fn make(config: &Config, displays: &[Display]) {
    let mut kept = BTreeSet::new();
    let screen = size(displays);
    for background in &config.background {
        let Some(file) = background.still() else {
            continue;
        };
        let size = background.part_of(screen);
        if !kept.insert(file.clone()) || size_of(&file) == Some(size) {
            continue;
        }
        let name = background.shader.as_deref().unwrap_or_default();
        match draw_and_keep(name, size, &file) {
            Ok(()) => tracing::info!("{name} has a still picture of {}x{}", size.0, size.1),
            // One of another size is better than none
            Err(error) => tracing::warn!("no new still picture of {name}: {error}"),
        }
    }
    forget_others(&kept);
}

/// Of a PNG file.
fn size_of(file: &Path) -> Option<(u32, u32)> {
    let mut head = [0; 24];
    io::Read::read_exact(&mut File::open(file).ok()?, &mut head).ok()?;
    let (start, size) = head.split_at(16);
    let (width, height) = size.split_at(4);
    let number = |bytes: &[u8]| Some(u32::from_be_bytes(bytes.try_into().ok()?));
    start.starts_with(b"\x89PNG").then_some(())?;
    Some((number(width)?, number(height)?))
}

/// Of backgrounds that nobody has any more.
fn forget_others(kept: &BTreeSet<std::path::PathBuf>) {
    for entry in std::fs::read_dir(STILLS).into_iter().flatten().flatten() {
        if !kept.contains(&entry.path()) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

fn draw_and_keep(shader: &str, size: (u32, u32), file: &Path) -> io::Result<()> {
    let directory = Path::new(STILLS);
    std::fs::create_dir_all(directory)?;
    // The login screen's user reads them, and those who build an image can have a mask that forbids it
    for directory in [Some(directory), directory.parent()].into_iter().flatten() {
        std::fs::set_permissions(directory, Permissions::from_mode(0o755))?;
    }
    let new = file.with_extension("new");
    let mut result = draw_elsewhere(shader, size, &new, false);
    if let Err(error) = &result {
        tracing::info!("{shader} is drawn without the GPU: {error}");
        result = draw_elsewhere(shader, size, &new, true);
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
fn draw_elsewhere(shader: &str, size: (u32, u32), to: &Path, software: bool) -> io::Result<()> {
    let mut command = Command::new(std::env::current_exe()?);
    command
        .args(["still", shader, &size.0.to_string(), &size.1.to_string()])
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
pub fn draw(shader: &str, size: (u32, u32)) -> Result<(), Error> {
    let background = Background {
        shader: Some(shader.into()),
        ..Background::default()
    };
    let shader = background.shader();
    let shader = Rc::new(shader.ok_or_else(|| Error("there is no such shader".into()))?);
    let picture = draw_on_any(&shader, size)?;
    let file = picture.to_png().map_err(|e| Error(e.to_string()))?;
    let written = io::stdout().write_all(&file);
    written.map_err(|e| Error(e.to_string()))
}

fn draw_on_any(shader: &Rc<Shader>, size: (u32, u32)) -> Result<Pixels, Error> {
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

/// Shows the still pictures instead of the shaders' colors, for a config that is drawn without a GPU.
pub fn show(config: &mut Config) {
    for background in &mut config.background {
        if let Some(file) = background.still().filter(|file| file.exists()) {
            background.path = Some(file.display().to_string());
            // Shaders aren't blurred either
            background.blur = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_largest_display_counts() {
        let display = |pixels| Display { pixels, scale: 1.0 };
        assert_eq!(size(&[]), USUAL);
        let displays = [(1920, 1200), (3840, 2160), (2560, 1440)].map(display);
        assert_eq!(size(&displays), (3840, 2160));
    }

    #[test]
    fn a_picture_says_its_size() {
        let file = std::env::temp_dir().join(format!("greetlock-still-{}", std::process::id()));
        let picture = Pixels {
            width: 300,
            height: 2,
            data: vec![255; 2400],
        };
        std::fs::write(&file, picture.to_png().unwrap()).unwrap();
        assert_eq!(size_of(&file), Some((300, 2)));
        std::fs::write(&file, "something else that is long enough").unwrap();
        assert_eq!(size_of(&file), None);
        std::fs::remove_file(file).unwrap();
    }

    #[test]
    fn a_picture_of_the_config_stays() {
        let text = "[[background]]\nshader = \"glow\"\npath = \"/a.png\"\n[[background]]\ncolor = \"#102030\"\n";
        let mut config = Config::parse(text, Path::new("test")).unwrap();
        assert!(config.background.iter().all(|b| b.still().is_none()));
        show(&mut config);
        let paths: Vec<_> = config
            .background
            .iter()
            .map(|b| b.path.as_deref())
            .collect();
        assert!(paths.ends_with(&[Some("/a.png"), None]), "{paths:?}");
    }
}
