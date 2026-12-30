//! A lock screen, and the same as a login screen for greetd.

#![forbid(unsafe_code)]

mod auth;
mod greetd_config;
mod handover;
mod keymap;
mod login1;
mod next_terminal;
use greetlock_os::mailbox;
mod splash;
mod splash_image;
mod stills;
mod supervisor;
mod ttc;
mod ui;
mod users;

use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;

use greetlock_os::process;

use crate::supervisor::{Standby, Supervisor, Watcher};
use greetlock_scene::config::{self, Config};

const HELP: &str = "\
A lock screen, and the same as a login screen for greetd

Usage: greetlock [OPTIONS] [COMMAND]

Without a command it locks the screen, and returns once it is locked.

Commands:
  standby        Wait for requests to lock, which then takes only a moment
  greeter        Show the login screen, inside of greetd
  check [FILE]   Check the config
  displays       List the displays, with their names for the config and their scales
  splash-image DIRECTORY
                 Put what the boot splash needs in an initramfs there

Options:
  --config FILE  Use this config instead of /etc/greetlock/config.toml
  --foreground   Return only when the screen is unlocked again
  -h, --help
  -V, --version
";

#[derive(Debug, thiserror::Error)]
enum Error {
    #[error("{0}, see greetlock --help")]
    Arguments(String),
    #[error(transparent)]
    Config(#[from] config::Error),
    #[error(transparent)]
    Lock(#[from] supervisor::Error),
    #[error(transparent)]
    Greeter(#[from] ui::Error),
    #[error(transparent)]
    GreetdConfig(#[from] greetd_config::Error),
    #[error(transparent)]
    SplashImage(#[from] splash_image::Error),
    #[error(transparent)]
    Drawing(#[from] greetlock_render::Error),
    #[error("{0}")]
    Io(#[from] std::io::Error),
}

impl From<pico_args::Error> for Error {
    fn from(error: pico_args::Error) -> Self {
        Self::Arguments(error.to_string())
    }
}

fn main() -> ExitCode {
    // Only a level: filters by module need all of a regular expression engine
    let level = std::env::var("RUST_LOG").ok().and_then(|l| l.parse().ok());
    tracing_subscriber::fmt()
        .with_max_level(level.unwrap_or(tracing::level_filters::LevelFilter::INFO))
        .with_writer(std::io::stderr)
        .with_target(false)
        .init();
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            let _ = writeln!(std::io::stderr(), "greetlock: {error}");
            ExitCode::FAILURE
        }
    }
}

fn say(text: &str) -> Result<(), Error> {
    Ok(std::io::stdout().write_all(text.as_bytes())?)
}

fn run() -> Result<(), Error> {
    let mut arguments = pico_args::Arguments::from_env();
    if arguments.contains(["-h", "--help"]) {
        return say(HELP);
    }
    if arguments.contains(["-V", "--version"]) {
        return say(concat!("greetlock ", env!("GREETLOCK_VERSION"), "\n"));
    }
    let file: PathBuf = arguments
        .opt_value_from_os_str("--config", |path| {
            Ok::<_, std::convert::Infallible>(PathBuf::from(path))
        })?
        .unwrap_or_else(|| config::PATH.into());
    let foreground = arguments.contains("--foreground");
    let end = arguments.contains("--end");
    let cached = arguments.contains("--no-drawing");
    let command = arguments.subcommand()?;
    let rest = arguments.finish();
    let mut rest = rest.iter().map(PathBuf::from);
    let first = rest.next();
    let second = rest.next();
    let third = rest.next();
    let command = command.as_deref();
    let takes = match command {
        Some("check" | "splash-image" | "greetd-started" | "greetd-ended") => 1,
        Some("greetd-config") => 2,
        Some("still" | "still-overlay") => 3,
        _ => 0,
    };
    let given = [&first, &second, &third].into_iter().flatten().count() + rest.count();
    if given > takes {
        return Err(Error::Arguments("too many arguments".into()));
    }

    match command {
        None => lock(file, foreground),
        Some("standby") => standby(file),
        Some("displays") => displays(&file),
        Some("greeter") => greeter(&file),
        Some("check") => check(&first.unwrap_or(file)),
        Some("splash-image") => match first {
            Some(directory) => Ok(splash_image::write(&file, &directory, !cached)?),
            None => Err(Error::Arguments("the directory is missing".into())),
        },
        // For splash-image, which runs this
        Some(still @ ("still" | "still-overlay")) => {
            let overlay = still == "still-overlay";
            let number = |text: Option<PathBuf>| text.and_then(|t| t.to_str()?.parse().ok());
            match (first, number(second), number(third)) {
                (Some(shader), Some(width), Some(height)) => Ok(stills::draw(
                    &shader.to_string_lossy(),
                    overlay,
                    (width, height),
                )?),
                _ => Err(Error::Arguments("a shader and a size are missing".into())),
            }
        }
        // For greetlock-greeter@.service
        Some("greetd-config") => match (first, second) {
            (Some(instance), Some(output)) => {
                greetd_config::write(&instance.to_string_lossy(), &output)?;
                Ok(())
            }
            _ => Err(Error::Arguments(
                "the instance and a file are missing".into(),
            )),
        },
        Some("greetd-started") => {
            let config = first.ok_or_else(|| Error::Arguments("the file is missing".into()))?;
            Ok(greetd_config::started(&config)?)
        }
        Some("greetd-ended") => {
            let config = first.ok_or_else(|| Error::Arguments("the file is missing".into()))?;
            greetd_config::ended(&config);
            Ok(())
        }
        // For greetlock-handover@.service
        Some("keep-picture") if end => Ok(handover::end()?),
        Some("keep-picture") => Ok(handover::serve()?),
        Some(other) => Err(Error::Arguments(format!("there is no command {other:?}"))),
    }
}

fn lock(config: PathBuf, foreground: bool) -> Result<(), Error> {
    process::close_memory()?;
    if !foreground {
        if supervisor::socket_path().is_some_and(|path| supervisor::ask_standby(&path)) {
            return Ok(());
        }
        return Ok(supervisor::lock_in_background(config)?);
    }
    let supervisor = Supervisor {
        config,
        standby: None,
        waiting: None,
        watcher: None,
        compositor: None,
    };
    Ok(supervisor.run()?)
}

fn standby(config: PathBuf) -> Result<(), Error> {
    process::close_memory()?;
    let path = supervisor::socket_path().ok_or_else(|| {
        std::io::Error::other(
            "needs XDG_RUNTIME_DIR, and WAYLAND_DISPLAY instead of WAYLAND_SOCKET",
        )
    })?;
    // It listens to logind from now on, also while another one has the socket
    let mut watcher = Watcher::new(path.clone());
    watcher.check();
    let standby = Standby::listen(&path)?;
    // In a terminal it looks like a program that hangs
    tracing::info!("waiting, `greetlock` locks the screen now");
    let supervisor = Supervisor {
        config,
        standby: Some(standby),
        waiting: None,
        watcher: Some(watcher),
        compositor: None,
    };
    Ok(supervisor.run()?)
}

fn greeter(config: &std::path::Path) -> Result<(), Error> {
    process::close_memory()?;
    process::keep_shaders_in(std::path::Path::new("/var/cache/greetlock"));
    Ok(supervisor::greet(config)?)
}

fn displays(file: &std::path::Path) -> Result<(), Error> {
    let config = Config::load_or_built_in(file);
    let devices = greetlock_display::Devices::new()?;
    for display in greetlock_display::plugged(&devices, &config.general) {
        let (width, height) = display.pixels;
        let name = if display.name.monitor.is_empty() {
            "says no name, goes by its output"
        } else {
            &display.name.monitor
        };
        let guess = if display.sure {
            ""
        } else {
            " (a guess: it doesn't say how large it is)"
        };
        let (output, scale) = (&display.name.name, display.scale);
        say(&format!(
            "{name}\n  {output}, {width}x{height}, scale {scale:.2}{guess}\n"
        ))?;
    }
    Ok(())
}

fn check(file: &std::path::Path) -> Result<(), Error> {
    let config = Config::load(file)?;
    let splash = Config::load_for_splash(file)?;
    let mut missing = config.missing_files();
    missing.extend(splash.missing_files());
    missing.sort_unstable();
    missing.dedup();
    for path in missing {
        say(&format!("{}: there is no file {path}\n", file.display()))?;
    }
    say(&format!("{} is fine\n", file.display()))
}
