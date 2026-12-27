//! File descriptors that others only name by their number.

use std::io;
use std::os::fd::{FromRawFd, OwnedFd, RawFd};

/// Another descriptor for the same file, for one that a C library keeps to itself.
pub fn duplicate(number: RawFd) -> io::Result<OwnedFd> {
    // SAFETY: this only looks the number up. One that isn't open is an error.
    let copy = unsafe { libc::fcntl(number, libc::F_DUPFD_CLOEXEC, 0) };
    if copy < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: it was just made for us, nobody else has it.
    Ok(unsafe { OwnedFd::from_raw_fd(copy) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::os::fd::AsRawFd;

    #[test]
    fn duplicates_are_the_same_file() {
        let file = std::fs::File::open("/proc/self/comm").unwrap();
        let mut copy = std::fs::File::from(duplicate(file.as_raw_fd()).unwrap());
        drop(file);
        assert!(copy.read(&mut [0; 4]).unwrap() > 0);
        assert!(duplicate(-1).is_err());
    }
}
