//! From the lock screen to a second login screen: the picture of the lock screen stays until the login screen draws,
//! without the text console in between.
//!
//! greetd would show its new terminal in text mode, and when a terminal in text mode comes after one where somebody
//! draws, the kernel puts its console on the displays. So this shows the terminal before greetd starts, while it is in
//! graphics mode, and sets text mode once nobody can see it. The session of the lock screen has let go of the displays by
//! then, but is still there, and so is its last picture.
//!
//! All of this runs as root, for `greetlock-greeter@.service`.

use std::fs::File;
use std::io;
use std::path::Path;
use std::time::Duration;

use greetlock_display::Shown;
use greetlock_os::console;

use crate::{handover, login1};

/// Of a file next to greetd's config: the console is switched off, for a moment.
const MARK: &str = "console";
/// And of one that says which pictures are kept.
const KEPT: &str = "kept";
/// The kernel and logind need a few milliseconds.
const SWITCH: Duration = Duration::from_secs(2);

/// The number of one that is free, as greetd would take it.
pub fn find() -> io::Result<u32> {
    console::next_free(console::open("tty0")?)
}

fn name(number: u32) -> String {
    format!("tty{number}")
}

/// Puts it on the screen, in text mode, where the last picture of the session `from` stays. After an error the console is
/// there instead, or the terminal isn't on the screen yet, and greetd does that. `config` is greetd's.
pub fn show(number: u32, from: &str, config: &Path) -> io::Result<()> {
    let terminal = console::open(&name(number))?;
    let shown = take(&terminal, number, from, config);
    if shown.is_err() {
        // Nobody can leave a terminal in graphics mode that no program looks after
        console::show_text(&terminal)?;
    }
    shown
}

fn take(terminal: &File, number: u32, from: &str, config: &Path) -> io::Result<()> {
    console::take_screen(terminal, number, SWITCH)?;
    // Until logind knows, the session may still draw. And once it knows, it starts a getty here if nobody has the terminal
    // open, which this does as long
    login1::wait_until_away(from, SWITCH).map_err(io::Error::other)?;
    // What stays must not be a desktop
    if !login1::is_session_locked(from).map_err(io::Error::other)? {
        return Err(io::Error::other(format!("session {from} isn't locked")));
    }
    let held = Shown::hold()?;
    std::fs::write(config.with_extension(KEPT), pictures(held.shown()))?;
    handover::hide_console(terminal, &config.with_extension(MARK))
}

fn pictures(shown: &Shown) -> String {
    format!("{:?}", shown.pictures())
}

/// Whether the picture of the lock screen is still there and nothing else came, as the login screen hangs.
pub fn is_waiting(number: u32, config: &Path) -> io::Result<bool> {
    if console::on_screen()? != name(number) {
        return Ok(false);
    }
    let kept = match std::fs::read_to_string(config.with_extension(KEPT)) {
        Ok(kept) => kept,
        // The console is there
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    // In text mode nobody has begun to draw
    Ok(console::is_text(console::open(&name(number))?)? || pictures(&Shown::open()?) == kept)
}

/// After greetd, however it ended. If its terminal is still on the screen there is nothing any more where somebody could
/// log in, so this goes back to the lock screen of `from`.
pub fn leave(number: u32, from: &str, config: &Path) -> io::Result<()> {
    let shown = console::show_again(&config.with_extension(MARK));
    if console::on_screen()? != name(number) {
        return shown;
    }
    let terminal = console::open(&name(number))?;
    if !console::is_text(&terminal)? {
        console::show_text(&terminal)?;
    }
    if let Err(error) = login1::show_locked_session(from) {
        console::draw_again(&terminal)?;
        return Err(io::Error::other(error));
    }
    shown
}

/// What there may be next to the config.
pub fn forget(config: &Path) {
    for extension in [MARK, KEPT] {
        let _ = std::fs::remove_file(config.with_extension(extension));
    }
}
