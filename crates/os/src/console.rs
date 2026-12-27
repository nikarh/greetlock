//! The text console, and the virtual terminals.

use std::fs::File;
use std::io::{self, Read, Seek};
use std::os::fd::AsFd;
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags, Timespec};
use rustix::ioctl::{self, Getter, IntegerSetter, Opcode};

const GET_MODE: Opcode = 0x4B3B;
const SET_MODE: Opcode = 0x4B3A;
const ACTIVATE: Opcode = 0x5606;
const TEXT: usize = 0;
const GRAPHICS: usize = 1;

/// Makes a terminal draw everything that is on it. After somebody else had the screen the kernel only does that when its
/// mode changes. False if somebody draws there now, whom that would disturb.
pub fn draw_again(terminal: impl AsFd) -> io::Result<bool> {
    // SAFETY: KDGETMODE writes an int.
    let mode: i32 = unsafe { ioctl::ioctl(&terminal, Getter::<GET_MODE, i32>::new())? };
    if mode != 0 {
        return Ok(false);
    }
    for mode in [GRAPHICS, TEXT] {
        // SAFETY: KDSETMODE takes the mode itself and no pointer.
        unsafe { ioctl::ioctl(&terminal, IntegerSetter::<SET_MODE>::new_usize(mode))? };
    }
    Ok(true)
}

/// Takes the screen from whoever has it, by showing another virtual terminal where nothing is written. Who drew until
/// then is asked by the kernel to let go of the displays, but isn't gone, so the last picture stays until the next one.
///
/// `terminal` is the device of that number.
pub fn take_screen(terminal: impl AsFd, number: u32, patience: Duration) -> io::Result<()> {
    // Before it is shown, or the kernel would draw it
    // SAFETY: KDSETMODE takes the mode itself and no pointer.
    unsafe { ioctl::ioctl(&terminal, IntegerSetter::<SET_MODE>::new_usize(GRAPHICS))? };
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
        assert!(take_screen(file(), 63, Duration::ZERO).is_err());
    }
}
