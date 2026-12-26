//! Typed passwords. They live in a page of their own that is never swapped out, dumped or inherited by a child, never
//! moves (nothing is left behind by growing), and is wiped as soon as it isn't needed.
#![allow(unsafe_code)]

use std::fmt;
use std::ptr::NonNull;

use rustix::mm::{Advice, MapFlags, ProtFlags};
use zeroize::Zeroize;

const CAPACITY: usize = 4096;

pub struct Secret {
    page: NonNull<u8>,
    len: usize,
}

// SAFETY: the page belongs to this value alone, like the memory of a `Vec`.
unsafe impl Send for Secret {}

impl Secret {
    /// More than PAM takes. Keys past it are ignored.
    pub const MAX_TYPED: usize = 500;

    pub fn new() -> std::io::Result<Self> {
        // SAFETY: a new private mapping, wherever there is room for it.
        let page = unsafe {
            rustix::mm::mmap_anonymous(
                std::ptr::null_mut(),
                CAPACITY,
                ProtFlags::READ | ProtFlags::WRITE,
                MapFlags::PRIVATE,
            )?
        };
        // Best effort: a low limit on locked memory is no reason not to be able to unlock
        // SAFETY: the mapping from above.
        unsafe {
            let _ = rustix::mm::mlock(page, CAPACITY);
            let _ = rustix::mm::madvise(page, CAPACITY, Advice::LinuxDontDump);
            let _ = rustix::mm::madvise(page, CAPACITY, Advice::LinuxWipeOnFork);
        }
        let page = NonNull::new(page.cast()).ok_or(std::io::ErrorKind::OutOfMemory)?;
        Ok(Self { page, len: 0 })
    }

    fn page(&mut self) -> &mut [u8] {
        // SAFETY: the mapping is this long, initialized by the kernel, and borrowed along with self.
        unsafe { std::slice::from_raw_parts_mut(self.page.as_ptr(), CAPACITY) }
    }

    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        // SAFETY: as above, and len never exceeds the mapping.
        unsafe { std::slice::from_raw_parts(self.page.as_ptr(), self.len) }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// False, and nothing changes, when there is no room for all of it.
    pub fn extend(&mut self, bytes: &[u8]) -> bool {
        let (from, to) = (self.len, self.len + bytes.len());
        let Some(room) = self.page().get_mut(from..to) else {
            return false;
        };
        room.copy_from_slice(bytes);
        self.len = to;
        true
    }

    pub fn push(&mut self, c: char) -> bool {
        let mut buffer = [0; 4];
        let bytes = c.encode_utf8(&mut buffer).as_bytes();
        let pushed = self.len + bytes.len() <= Self::MAX_TYPED && self.extend(bytes);
        buffer.zeroize();
        pushed
    }

    pub fn pop(&mut self) {
        let end = self
            .bytes()
            .iter()
            .rposition(|b| b & 0xC0 != 0x80)
            .unwrap_or(0);
        let len = self.len;
        if let Some(removed) = self.page().get_mut(end..len) {
            removed.zeroize();
        }
        self.len = end;
    }

    pub fn clear(&mut self) {
        self.page().zeroize();
        self.len = 0;
    }

    /// How many characters it has.
    #[must_use]
    pub fn count(&self) -> usize {
        self.bytes().iter().filter(|b| *b & 0xC0 != 0x80).count()
    }
}

impl Drop for Secret {
    fn drop(&mut self) {
        self.clear();
        // SAFETY: nothing borrows from the mapping any more.
        let _ = unsafe { rustix::mm::munmap(self.page.as_ptr().cast(), CAPACITY) };
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn types_and_deletes_characters() {
        let mut secret = Secret::new().unwrap();
        for c in "aй🔒".chars() {
            assert!(secret.push(c));
        }
        assert_eq!((secret.bytes(), secret.count()), ("aй🔒".as_bytes(), 3));
        secret.pop();
        assert_eq!(secret.bytes(), "aй".as_bytes());
        secret.pop();
        secret.pop();
        secret.pop();
        assert!(secret.is_empty());
    }

    #[test]
    fn nothing_stays_behind() {
        let mut secret = Secret::new().unwrap();
        secret.extend(b"hunter2");
        secret.pop();
        assert_eq!(secret.page()[..8], *b"hunter\0\0");
        secret.clear();
        assert!(secret.page().iter().all(|b| *b == 0));
    }

    #[test]
    fn is_limited() {
        let mut secret = Secret::new().unwrap();
        while secret.push('x') {}
        assert_eq!(secret.count(), Secret::MAX_TYPED);
        assert!(!secret.extend(&[0; CAPACITY]));
        assert_eq!(secret.count(), Secret::MAX_TYPED);
    }

    #[test]
    fn is_not_printed() {
        let mut secret = Secret::new().unwrap();
        secret.extend(b"hunter2");
        assert_eq!(format!("{secret:?}"), "Secret");
    }
}
