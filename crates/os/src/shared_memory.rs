use std::io;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::ptr::NonNull;

use rustix::fs::{MemfdFlags, SealFlags};
use rustix::mm::{MapFlags, ProtFlags};

/// Memory that another process can have too: whoever gets the file descriptor.
///
/// They must leave it alone while it is borrowed here. That is up to the protocol between the two, as it is between all
/// Wayland clients and their compositor. What they could do otherwise is to change the bytes.
pub struct SharedMemory {
    file: OwnedFd,
    memory: NonNull<u8>,
    len: usize,
}

impl SharedMemory {
    /// Filled with zeros.
    pub fn new(len: usize) -> io::Result<Self> {
        let size = u64::try_from(len).map_err(io::Error::other)?;
        let flags = MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING;
        let file = rustix::fs::memfd_create("greetlock", flags)?;
        rustix::fs::ftruncate(&file, size)?;
        // Otherwise a smaller file would leave us with memory that can't be touched
        let seals = SealFlags::SHRINK | SealFlags::GROW | SealFlags::SEAL;
        rustix::fs::fcntl_add_seals(&file, seals)?;
        // SAFETY: a new mapping of a file that is `len` long and stays so, see above.
        let memory = unsafe {
            rustix::mm::mmap(
                std::ptr::null_mut(),
                len,
                ProtFlags::READ | ProtFlags::WRITE,
                MapFlags::SHARED,
                &file,
                0,
            )?
        };
        let memory = NonNull::new(memory.cast()).ok_or(io::ErrorKind::OutOfMemory)?;
        Ok(Self { file, memory, len })
    }

    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        // SAFETY: the mapping is this long, initialized by the kernel, and lives as long as self.
        unsafe { std::slice::from_raw_parts(self.memory.as_ptr(), self.len) }
    }

    pub fn bytes_mut(&mut self) -> &mut [u8] {
        // SAFETY: as above.
        unsafe { std::slice::from_raw_parts_mut(self.memory.as_ptr(), self.len) }
    }
}

impl AsFd for SharedMemory {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.file.as_fd()
    }
}

impl Drop for SharedMemory {
    fn drop(&mut self) {
        // SAFETY: nothing borrows from the mapping any more. Others have their own.
        let _ = unsafe { rustix::mm::munmap(self.memory.as_ptr().cast(), self.len) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn others_see_it_but_cannot_take_it_away() {
        let mut memory = SharedMemory::new(10000).unwrap();
        assert!(memory.bytes().iter().all(|b| *b == 0));
        memory.bytes_mut()[5000..5003].copy_from_slice(b"abc");
        let mut seen = [0; 3];
        rustix::io::pread(&memory, &mut seen, 5000).unwrap();
        assert_eq!(&seen, b"abc");
        assert!(rustix::fs::ftruncate(&memory, 0).is_err());
        assert!(SharedMemory::new(0).is_err());
    }
}
