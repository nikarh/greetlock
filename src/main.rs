//! A lock screen, and the same as a login screen for greetd.

mod auth;
mod config;
mod greetd_config;
mod images;
mod login1;
mod render;
mod scene;
mod secret;
mod supervisor;
mod sys;
mod template;
mod ui;
mod users;

use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;

use crate::config::Config;
use crate::supervisor::Supervisor;

const HELP: &str = "\
A lock screen, and the same as a login screen for greetd

Usage: greetlock [OPTIONS] [COMMAND]

Without a command it locks the screen, and returns once it is locked.

Commands:
  standby        Wait for requests to lock, which then takes only a moment
  greeter        Show the login screen, inside of greetd
  check [FILE]   Check the config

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
    #[error("{0}")]
    Io(#[from] std::io::Error),
}

impl From<pico_args::Error> for Error {
    fn from(error: pico_args::Error) -> Self {
        Self::Arguments(error.to_string())
    }
}

fn main() -> ExitCode {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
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
        return say(concat!("greetlock ", env!("CARGO_PKG_VERSION"), "\n"));
    }
    let file: PathBuf = arguments
        .opt_value_from_os_str("--config", |path| {
            Ok::<_, std::convert::Infallible>(PathBuf::from(path))
        })?
        .unwrap_or_else(|| config::PATH.into());
    let foreground = arguments.contains("--foreground");
    let command = arguments.subcommand()?;
    let rest = arguments.finish();
    let mut rest = rest.iter().map(PathBuf::from);
    let first = rest.next();
    let second = rest.next();
    let command = command.as_deref();
    let takes = match command {
        Some("check") => 1,
        Some("greetd-config") => 2,
        _ => 0,
    };
    let given = [&first, &second].into_iter().flatten().count() + rest.count();
    if given > takes {
        return Err(Error::Arguments("too many arguments".into()));
    }

    match command {
        None => lock(file, foreground),
        Some("standby") => standby(file),
        Some("greeter") => greeter(&file),
        Some("check") => check(&first.unwrap_or(file)),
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
        Some(other) => Err(Error::Arguments(format!("there is no command {other:?}"))),
    }
}

fn lock(config: PathBuf, foreground: bool) -> Result<(), Error> {
    sys::close_memory()?;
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
    };
    Ok(supervisor.run()?)
}

fn standby(config: PathBuf) -> Result<(), Error> {
    sys::close_memory()?;
    let path = supervisor::socket_path()
        .ok_or_else(|| std::io::Error::other("XDG_RUNTIME_DIR isn't set"))?;
    let supervisor = Supervisor {
        config,
        standby: Some(supervisor::listen(&path)?),
        waiting: None,
    };
    let result = supervisor.run();
    let _ = std::fs::remove_file(path);
    Ok(result?)
}

fn greeter(config: &std::path::Path) -> Result<(), Error> {
    sys::close_memory()?;
    ui::greet(ui::Options {
        config: Config::load_or_built_in(config),
        files: Vec::new(),
        relock: false,
        waits: false,
        requests: None,
        progress: Box::new(|_| {}),
    })?;
    Ok(())
}

fn check(file: &std::path::Path) -> Result<(), Error> {
    let config = Config::load(file)?;
    for path in config.missing_files() {
        say(&format!("{}: there is no file {path}\n", file.display()))?;
    }
    say(&format!("{} is fine\n", file.display()))
}
