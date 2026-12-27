//! The boot splash. See `docs/boot-splash.md`.

#![forbid(unsafe_code)]

mod app;
mod boot;
mod client;
mod control;
mod devices;
mod journal;
mod keyboards;
mod prompts;
mod protocol;
mod screens;
mod systemd;
mod times;
mod uevent;

use std::io::Write;
use std::os::unix::net::UnixDatagram;
use std::path::PathBuf;
use std::process::ExitCode;

const HELP: &str = "\
The boot splash of greetlock, started by systemd in the initramfs

Usage: greetlock-splash [--files DIRECTORY | --console]

Options:
  --files DIRECTORY   What `greetlock splash-image` made, if it isn't in the image that this runs in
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
    let files = arguments.opt_value_from_str::<_, PathBuf>("--files");
    if help || files.is_err() || version || !arguments.finish().is_empty() {
        let text = if version {
            concat!("greetlock-splash ", env!("CARGO_PKG_VERSION"), "\n")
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
    let result = app::App::new(&files.unwrap_or_else(|| "/".into())).and_then(|mut app| {
        ready();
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

/// Runs after every end of the splash, also a bad one. With a login screen there is nothing to do.
fn console() -> ExitCode {
    let drawn = devices::Devices::new()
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

/// Tells systemd that it listens for prompts now, see `sd_notify(3)`.
fn ready() {
    if let Some(socket) = std::env::var_os("NOTIFY_SOCKET") {
        let sent = UnixDatagram::unbound().and_then(|from| from.send_to(b"READY=1", socket));
        if let Err(error) = sent {
            tracing::warn!("can't tell systemd that it is ready: {error}");
        }
    }
}
