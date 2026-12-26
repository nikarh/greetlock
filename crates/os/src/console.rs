//! The text console.

use std::io;
use std::os::fd::AsFd;

use rustix::ioctl::{self, Getter, IntegerSetter, Opcode};

const GET_MODE: Opcode = 0x4B3B;
const SET_MODE: Opcode = 0x4B3A;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn other_files_are_errors() {
        assert!(draw_again(std::fs::File::open("/dev/null").unwrap()).is_err());
    }
}
