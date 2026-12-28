//! The text console, and the virtual terminals.

use std::fs::File;
use std::io::{self, Read, Seek, Write};
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags, Timespec};
use rustix::fs::OFlags;
use rustix::ioctl::{self, Getter, IntegerSetter, Opcode};

const GET_MODE: Opcode = 0x4B3B;
const SET_MODE: Opcode = 0x4B3A;
const ACTIVATE: Opcode = 0x5606;
const NEXT_FREE: Opcode = 0x5600;
const TEXT: usize = 0;
const GRAPHICS: usize = 1;

/// Whether the kernel puts the text console on the displays: `drm_kms_helper.fbdev_emulation`.
const CONSOLE: &str = "/sys/module/drm_kms_helper/parameters/fbdev_emulation";

/// Whether text is what this terminal shows, and not what some program draws.
pub fn is_text(terminal: impl AsFd) -> io::Result<bool> {
    // SAFETY: KDGETMODE writes an int.
    let mode: i32 = unsafe { ioctl::ioctl(&terminal, Getter::<GET_MODE, i32>::new())? };
    Ok(mode == 0)
}

fn set_mode(terminal: BorrowedFd, mode: usize) -> io::Result<()> {
    // SAFETY: KDSETMODE takes the mode itself and no pointer.
    unsafe { ioctl::ioctl(terminal, IntegerSetter::<SET_MODE>::new_usize(mode))? };
    Ok(())
}

/// Puts the terminal on the screen back into text mode, without the text getting on the screen: what is there stays.
///
/// When a terminal goes from graphics to text the kernel draws the console, whoever is the master of the displays. It
/// only doesn't while it is told that there is no console on them, which this does for that moment. What else it would do
/// then it leaves to the master, so there has to be one. From then on the terminal is in text mode already for
/// everybody who sets that, and nothing happens.
///
/// `mark` is a file that is there for as long as the kernel is told so, for `show_again`.
pub fn hide_text(terminal: impl AsFd, mark: &Path) -> io::Result<()> {
    let before = std::fs::read(CONSOLE)?;
    if before.first() != Some(&b'Y') {
        return set_mode(terminal.as_fd(), TEXT);
    }
    std::fs::write(mark, &before)?;
    let hidden = std::fs::write(CONSOLE, "0").and_then(|()| set_mode(terminal.as_fd(), TEXT));
    let shown = std::fs::write(CONSOLE, before);
    if shown.is_ok() {
        std::fs::remove_file(mark)?;
    }
    hidden.and(shown)
}

/// If `hide_text` was killed in the middle.
pub fn show_again(mark: &Path) -> io::Result<()> {
    match std::fs::read(mark) {
        Ok(before) => std::fs::write(CONSOLE, before),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

/// Booted with `quiet`, the kernel only puts its console on the displays once something is written there, and then clears
/// them. This has it done now, when somebody draws whom it doesn't disturb. `terminal` has to be the one on the screen, in
/// text mode, and not block. Whether there was anything to do.
pub fn take_over(mut terminal: &File, patience: Duration) -> io::Result<bool> {
    // The first is there from the start, the second only once the console is on it
    if !Path::new("/sys/class/graphics/fb0").exists() || is_on_displays()?.is_some() {
        return Ok(false);
    }
    // Something that can be seen, and gone again with the cursor where it was
    terminal.write_all(b"\x1b7.\x1b8 \x1b8")?;
    let deadline = Instant::now() + patience;
    while is_on_displays()? != Some(true) {
        if Instant::now() > deadline {
            return Err(io::ErrorKind::TimedOut.into());
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    Ok(true)
}

/// `None` if the kernel hasn't got a console for them yet. If it has one, somebody may have detached it.
fn is_on_displays() -> io::Result<Option<bool>> {
    for console in std::fs::read_dir("/sys/class/vtconsole")? {
        let console = console?.path();
        if std::fs::read_to_string(console.join("name"))?.contains("frame buffer") {
            let attached = std::fs::read_to_string(console.join("bind"))?;
            return Ok(Some(attached.trim() == "1"));
        }
    }
    Ok(None)
}

/// The name of the virtual terminal on the screen, such as "tty1".
pub fn on_screen() -> io::Result<String> {
    let name = std::fs::read_to_string("/sys/class/tty/tty0/active")?;
    Ok(name.trim().to_owned())
}

/// Makes a terminal draw everything that is on it. After somebody else had the screen the kernel only does that when its
/// mode changes. False if somebody draws there now, whom that would disturb.
pub fn draw_again(terminal: impl AsFd) -> io::Result<bool> {
    if !is_text(&terminal)? {
        return Ok(false);
    }
    for mode in [GRAPHICS, TEXT] {
        set_mode(terminal.as_fd(), mode)?;
    }
    Ok(true)
}

/// The number of a virtual terminal that nobody has open. `terminal` is any of them.
pub fn next_free(terminal: impl AsFd) -> io::Result<u32> {
    // SAFETY: VT_OPENQRY writes an int.
    let number: i32 = unsafe { ioctl::ioctl(&terminal, Getter::<NEXT_FREE, i32>::new())? };
    // -1 if all of them are in use
    u32::try_from(number).map_err(|_| io::ErrorKind::ResourceBusy.into())
}

/// Opens one without making it the one that this process belongs to, and without waiting for anything there.
pub fn open(name: &str) -> io::Result<File> {
    let flags = OFlags::NOCTTY | OFlags::NONBLOCK;
    File::options()
        .read(true)
        .write(true)
        .custom_flags(flags.bits().cast_signed())
        .open(Path::new("/dev").join(name))
}

/// Puts a terminal into text mode. If it is on the screen, the kernel draws the text, whoever drew there.
pub fn show_text(terminal: impl AsFd) -> io::Result<()> {
    set_mode(terminal.as_fd(), TEXT)
}

/// Takes the screen from whoever has it, by showing another virtual terminal where nothing is written. Who drew until
/// then is asked by the kernel to let go of the displays, but isn't gone, so the last picture stays until the next one.
///
/// `terminal` is the device of that number.
pub fn take_screen(terminal: impl AsFd, number: u32, patience: Duration) -> io::Result<()> {
    // Before it is shown, or the kernel would draw it
    set_mode(terminal.as_fd(), GRAPHICS)?;
    // SAFETY: VT_ACTIVATE takes the number itself and no pointer.
    unsafe {
        ioctl::ioctl(
            &terminal,
            IntegerSetter::<ACTIVATE>::new_usize(number as usize),
        )?;
    };
    // Not VT_WAITACTIVE, which would wait forever for a program that hangs
    let mut active = File::open("/sys/class/tty/tty0/active")?;
    let deadline = Instant::now() + patience;
    loop {
        let mut name = String::new();
        active.rewind()?;
        active.read_to_string(&mut name)?;
        if name.trim() == format!("tty{number}") {
            return Ok(());
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        // The kernel says so when it changes
        let mut polls = [PollFd::new(&active, PollFlags::PRI)];
        let left = Timespec::try_from(left).map_err(io::Error::other)?;
        rustix::event::poll(&mut polls, Some(&left))?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn other_files_are_errors() {
        let file = || File::open("/dev/null").unwrap();
        assert!(draw_again(file()).is_err());
        assert!(is_text(file()).is_err());
        assert!(next_free(file()).is_err());
        assert!(show_text(file()).is_err());
        assert!(take_screen(file(), 63, Duration::ZERO).is_err());
    }
}
