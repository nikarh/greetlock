//! From the login screen to the session: the last picture of the login screen stays until the compositor of the session
//! has its first one, without the text console in between.
//!
//! Two things would put the console on the screen. When the login screen's session ends, logind sets the terminal back to
//! text mode, and greetd does too, and the kernel then draws the console. And it does that when nobody has the graphics
//! card open any more. Only root can keep it from doing the first, so `greetlock-handover@.service` does both, one for each
//! login screen where somebody logs in: a program that can do little else, never has a password, and doesn't draw.
//!
//! The kernel gets the screen back by itself when that program ends, however it does, or when somebody switches to another
//! terminal.

use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::AsFd;
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use greetlock_display::Shown;
use greetlock_os::console;

/// Of `greetlock-handover.socket`, which only the user of the login screen can connect to.
const SOCKET: &str = "/run/greetlock-handover.sock";
/// Has a folder for each service that runs.
const FOLDER: &str = "/run/greetlock-handover";
/// In the folder of a service: it keeps a picture.
const KEEPS: &str = "keeps";
/// In the folder of a service: the console is switched off, for a moment.
const MARK: &str = "console";
const KEPT: u8 = b'K';
/// The login screen doesn't wait longer than this. The console is better than no session.
const PATIENCE: Duration = Duration::from_millis(500);
/// Less than that. The kernel needs a few milliseconds.
const TAKE_OVER: Duration = Duration::from_millis(200);
/// A session that draws nothing by then may be one that writes, and that has to be seen.
const LONGEST: Duration = Duration::from_secs(10);
/// How often to look whether the session draws: the kernel tells nobody.
const LOOK: Duration = Duration::from_millis(20);

/// Whether the last login screen's picture is still there, since the session has ended before it drew anything.
pub fn is_kept() -> bool {
    std::fs::read_dir(FOLDER).is_ok_and(|mut services| {
        services.any(|service| service.is_ok_and(|service| service.path().join(KEEPS).exists()))
    })
}

/// Of this service, from systemd.
fn folder() -> io::Result<PathBuf> {
    std::env::var_os("RUNTIME_DIRECTORY")
        .map(PathBuf::from)
        .ok_or_else(|| io::Error::other("this is for greetlock-handover@.service"))
}

/// The login screen's side.
pub struct Handover {
    service: UnixStream,
    terminal: u8,
}

impl Handover {
    /// Starts the service, which then waits for `keep`. `None` if it isn't installed, or there is no virtual terminal.
    pub fn prepare() -> Option<Self> {
        let terminal = std::env::var("XDG_VTNR").ok()?.parse().ok()?;
        let service = UnixStream::connect(SOCKET)
            .inspect_err(|error| tracing::info!("the console shows after the login: {error}"))
            .ok()?;
        service.set_read_timeout(Some(PATIENCE)).ok()?;
        Some(Self { service, terminal })
    }

    /// Returns when what is on the screen stays there. Only for who draws on it at this moment.
    pub fn keep(mut self) {
        let sent = self.service.write_all(&[self.terminal]);
        if let Err(error) = sent.and_then(|()| self.service.read_exact(&mut [0])) {
            tracing::warn!("the console may show after the login: {error}");
        }
    }
}

/// Sets the terminal on the screen to text mode, and what is on the displays stays. Somebody has to be the master of them.
/// `mark` is for `console::show_again`.
pub fn hide_console(terminal: &File, mark: &Path) -> io::Result<()> {
    console::hide_text(terminal, mark)?;
    // Or the first line that somebody writes there would clear the screen
    if let Err(error) = console::take_over(terminal, TAKE_OVER) {
        tracing::warn!("the console may show when something is written: {error}");
    }
    Ok(())
}

/// The service, whose input is the connection to a login screen.
pub fn serve() -> io::Result<()> {
    let folder = folder()?;
    let mut greeter = UnixStream::from(std::io::stdin().as_fd().try_clone_to_owned()?);
    let user = rustix::net::sockopt::socket_peercred(&greeter)?.uid;
    let shown = Shown::open()?;
    let mut number = [0];
    if greeter.read_exact(&mut number).is_err() {
        // Nobody logged in
        return Ok(());
    }
    let terminal = format!("tty{}", u8::from_ne_bytes(number));
    // logind gives the terminal to whoever draws there
    let owner = std::fs::metadata(Path::new("/dev").join(&terminal))?.uid();
    if console::on_screen()? != terminal || owner != user.as_raw() {
        return Err(io::Error::other(format!(
            "user {} isn't the one who draws on {terminal}",
            user.as_raw()
        )));
    }
    // The one on the screen, also when another one is later
    let screen = console::open("tty0")?;
    hide_console(&screen, &folder.join(MARK))?;
    std::fs::write(folder.join(KEEPS), "")?;
    greeter.write_all(&[KEPT])?;
    drop(greeter);

    let deadline = Instant::now() + LONGEST;
    let mut kept = shown.pictures();
    while Instant::now() < deadline {
        std::thread::sleep(LOOK);
        if console::on_screen()? != terminal {
            return Ok(());
        }
        let now = shown.pictures();
        // Until a compositor takes the terminal it is still the login screen that draws
        if console::is_text(&screen)? {
            kept = now;
        } else if now != kept {
            return Ok(());
        }
    }
    tracing::info!("the session draws nothing, so what it writes is shown");
    console::draw_again(&screen).map(|_| ())
}

/// After the service, however it ended.
pub fn end() -> io::Result<()> {
    console::show_again(&folder()?.join(MARK))
}
