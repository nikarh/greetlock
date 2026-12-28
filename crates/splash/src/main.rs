//! The boot splash. See `docs/boot-splash.md`.

#![forbid(unsafe_code)]

mod app;
#[cfg(test)]
mod bench;
mod boot;
mod client;
mod console_prompt;
mod control;
mod copy;
mod gpu;
mod journal;
mod keyboards;
mod prompts;
mod protocol;
mod systemd;
mod times;

use std::io::Write;
use std::os::unix::net::UnixDatagram;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use greetlock_display::{Devices, Open};

const HELP: &str = "\
The boot splash of greetlock, started by systemd in the initramfs

Usage: greetlock-splash [--shutdown DIRECTORY | --copy DIRECTORY | --console]

Options:
  --shutdown DIRECTORY
                      Take the screen from the desktop, with what `greetlock splash-image` made there
  --copy DIRECTORY    Put the program and its libraries there
  --console           Make the text console draw again, after the splash
  -h, --help
  -V, --version
";

fn main() -> ExitCode {
    let mut arguments = std::env::args();
    let name = arguments.next().unwrap_or_default();
    if name.rsplit('/').next() == Some("plymouth") {
        return client::run(&arguments.collect::<Vec<_>>());
    }
    let level = std::env::var("RUST_LOG").ok().and_then(|l| l.parse().ok());
    tracing_subscriber::fmt()
        .with_max_level(level.unwrap_or(tracing::level_filters::LevelFilter::INFO))
        .with_writer(std::io::stderr)
        .with_target(false)
        // The journal has it
        .without_time()
        .init();
    let mut arguments = pico_args::Arguments::from_env();
    let help = arguments.contains(["-h", "--help"]);
    let version = arguments.contains(["-V", "--version"]);
    if arguments.contains("--console") {
        return console();
    }
    if let Ok(Some(directory)) = arguments.opt_value_from_str::<_, PathBuf>("--copy") {
        return copied(&directory);
    }
    let files = arguments.opt_value_from_str::<_, PathBuf>("--shutdown");
    if help || files.is_err() || version || !arguments.finish().is_empty() {
        let text = if version {
            concat!("greetlock-splash ", env!("GREETLOCK_VERSION"), "\n")
        } else {
            HELP
        };
        let _ = std::io::stdout().write_all(text.as_bytes());
        return ExitCode::from(u8::from(!help && !version));
    }
    let files = files.ok().flatten();
    if let Err(error) = greetlock_os::process::close_memory() {
        tracing::warn!("the memory stays open to root: {error}");
    }
    let result = app::App::new(files.as_deref()).and_then(|mut app| {
        // Not when shutting down: nothing asks then
        if files.is_none() {
            app.hold_console_prompt();
        }
        notify("READY=1");
        app.run()
    });
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            tracing::error!("{error}");
            ExitCode::FAILURE
        }
    }
}

fn copied(directory: &Path) -> ExitCode {
    match copy::to(directory) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            tracing::error!("{}: {error}", directory.display());
            ExitCode::FAILURE
        }
    }
}

/// Runs after every end of the splash, also a bad one. With a login screen there is nothing to do.
fn console() -> ExitCode {
    // The unit starts the prompt after this
    console_prompt::release();
    let drawn = Devices::new()
        .and_then(|devices| devices.open("tty0"))
        .and_then(greetlock_os::console::draw_again);
    match drawn {
        Ok(_) => ExitCode::SUCCESS,
        Err(error) => {
            tracing::warn!("the console may stay dark: {error}");
            ExitCode::FAILURE
        }
    }
}

/// Tells systemd how the splash is, see `sd_notify(3)`.
pub fn notify(state: &str) {
    if let Some(socket) = std::env::var_os("NOTIFY_SOCKET") {
        let sent = UnixDatagram::unbound().and_then(|from| from.send_to(state.as_bytes(), socket));
        if let Err(error) = sent {
            tracing::warn!("can't tell systemd {state}: {error}");
        }
    }
}
