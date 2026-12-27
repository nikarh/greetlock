//! What the `drm` crate doesn't have.

use std::io;
use std::os::fd::AsFd;

use rustix::ioctl::{self, Opcode, opcode};

/// `struct drm_mode_closefb`
#[repr(C)]
struct CloseFramebuffer {
    id: u32,
    pad: u32,
}

const CLOSE_FRAMEBUFFER: Opcode = opcode::read_write::<CloseFramebuffer>(b'd', 0xD0);

/// Lets go of a framebuffer, but leaves it on the screen: closing the device would turn the screen off. Linux 6.8.
pub fn leave_on_screen(device: impl AsFd, framebuffer: u32) -> io::Result<()> {
    let mut argument = CloseFramebuffer {
        id: framebuffer,
        pad: 0,
    };
    // SAFETY: this opcode takes a pointer to this struct, and nothing in it is a pointer.
    unsafe {
        let call = ioctl::Updater::<CLOSE_FRAMEBUFFER, CloseFramebuffer>::new(&mut argument);
        ioctl::ioctl(device, call)?;
    }
    Ok(())
}
