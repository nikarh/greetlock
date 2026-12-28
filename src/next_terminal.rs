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
    let kept: Vec<_> = numbers(held.shown()).iter().map(u32::to_string).collect();
    std::fs::write(config.with_extension(KEPT), kept.join(" "))?;
    handover::hide_console(terminal, &config.with_extension(MARK))
}

/// The number of the picture on each display, 0 if there is none.
fn numbers(shown: &Shown) -> Vec<u32> {
    let number = |picture: Option<_>| picture.map_or(0, u32::from);
    shown.pictures().into_iter().map(number).collect()
}

/// Whether something else than the picture of the lock screen has come.
pub struct Watch {
    terminal: String,
    kept: Vec<u32>,
    shown: Shown,
}

impl Watch {
    /// Before the login screen starts: whoever opens a graphics card keeps others from drawing there for a moment. None if
    /// the picture didn't stay, and the console is there.
    pub fn start(number: u32, config: &Path) -> io::Result<Option<Self>> {
        let kept = match std::fs::read_to_string(config.with_extension(KEPT)) {
            Ok(kept) => kept,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let kept: Result<_, _> = kept.split_whitespace().map(str::parse).collect();
        Ok(Some(Self {
            terminal: name(number),
            kept: kept.map_err(io::Error::other)?,
            shown: Shown::open()?,
        }))
    }

    /// Whether the terminal is on the screen.
    pub fn is_seen(&self) -> io::Result<bool> {
        Ok(console::on_screen()? == self.terminal)
    }

    /// Whether anything else is on a display now. What is on another terminal doesn't count.
    pub fn has_come(&self) -> io::Result<bool> {
        // Somebody can go to another terminal between two of these
        Ok(self.is_seen()? && is_other(&self.kept, &numbers(&self.shown)) && self.is_seen()?)
    }
}

/// A display that has nothing any more isn't enough: the session of the lock screen may have ended.
fn is_other(kept: &[u32], now: &[u32]) -> bool {
    let mut now = now.iter().enumerate();
    now.any(|(display, picture)| *picture != 0 && kept.get(display) != Some(picture))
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
    let back = login1::show_locked_session(from).map_err(io::Error::other);
    if console::on_screen()? == name(number) {
        console::draw_again(&terminal)?;
    }
    back.and(shown)
}

/// What there may be next to the config.
pub fn forget(config: &Path) {
    for extension in [MARK, KEPT] {
        let _ = std::fs::remove_file(config.with_extension(extension));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_new_on_a_display() {
        assert!(!is_other(&[47, 0], &[47, 0]));
        assert!(is_other(&[47, 0], &[50, 0]));
        assert!(is_other(&[47, 0], &[47, 50]));
        assert!(!is_other(&[47, 48], &[0, 48]), "turned off");
        assert!(is_other(&[47], &[47, 50]), "a new graphics card");
    }
}
