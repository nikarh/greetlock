//! Typed passwords. They live in a page of their own that is never swapped out, dumped or inherited by a child, never
//! moves (nothing is left behind by growing), and is wiped as soon as it isn't needed. If wanted, not even the kernel or
//! root can read it.
#![allow(unsafe_code)]

use std::fmt;
use std::os::fd::{FromRawFd, OwnedFd};
use std::sync::Once;

use greetlock_os::process::NotInherited;
use memmap2::{Advice, MmapMut, MmapOptions};
use zeroize::Zeroize;

const CAPACITY: usize = 4096;

#[derive(Default)]
pub struct Secret {
    /// Only there while there is something in it. Children don't get it
    page: Option<(MmapMut, NotInherited)>,
    len: usize,
    unreachable: bool,
}

/// Memory that is taken out of the kernel's own page tables. So there is no `/proc/<pid>/mem`, ptrace or core dump of
/// it, for anybody. The kernel doesn't hibernate while any program has such memory, as it would have to write it to the
/// disk.
fn secret_page() -> std::io::Result<MmapMut> {
    // SAFETY: takes flags and returns a new file descriptor or -1.
    let file = unsafe {
        let file = libc::syscall(libc::SYS_memfd_secret, libc::O_CLOEXEC);
        match i32::try_from(file) {
            Ok(file) if file >= 0 => OwnedFd::from_raw_fd(file),
            _ => return Err(std::io::Error::last_os_error()),
        }
    };
    rustix::fs::ftruncate(&file, CAPACITY as u64)?;
    // SAFETY: nobody else has the file, and it is closed after this, so nobody can change or shrink it.
    let mut page = unsafe { MmapOptions::new().len(CAPACITY).map_mut(&file)? };
    // Only now the kernel looks for memory. Past the limit of locked memory touching the page would kill us, while a
    // system call that writes to it only fails
    rustix::rand::getrandom(&mut page[..], rustix::rand::GetRandomFlags::empty())?;
    page.zeroize();
    Ok(page)
}

/// Closed by the process not being dumpable, but root can read it, and hibernating writes it to the disk.
fn locked_page() -> std::io::Result<MmapMut> {
    static SAID: Once = Once::new();
    let page = MmapMut::map_anon(CAPACITY)?;
    // A low limit on locked memory is no reason not to be able to unlock
    if let Err(error) = page.lock() {
        SAID.call_once(|| {
            tracing::warn!(
                "what is typed may be swapped out, it can't be locked in memory: {error}"
            );
        });
    }
    let _ = page.advise(Advice::DontDump);
    Ok(page)
}

impl Secret {
    /// More than PAM takes. Keys past it are ignored.
    pub const MAX_TYPED: usize = 500;

    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether what is typed is out of reach for root and the kernel. The machine can't hibernate while there is something
    /// in it then. What is there already moves. When there is no memory for that it is lost.
    pub fn set_unreachable(&mut self, unreachable: bool) {
        if self.unreachable == unreachable {
            return;
        }
        let old = self.take();
        self.unreachable = unreachable;
        let _ = self.extend(old.bytes());
    }

    /// What was typed, and leaves this one empty.
    #[must_use]
    pub fn take(&mut self) -> Self {
        Self {
            page: self.page.take(),
            len: std::mem::take(&mut self.len),
            unreachable: self.unreachable,
        }
    }

    fn page(&mut self) -> Option<&mut [u8]> {
        if self.page.is_none() {
            // Kernels before 6.5 may not have the first kind
            let page = match self.unreachable.then(secret_page) {
                Some(Ok(page)) => page,
                _ => locked_page().ok()?,
            };
            let alone = NotInherited::new();
            // Children only start other programs
            let _ = page.advise(Advice::DontFork);
            self.page = Some((page, alone));
        }
        self.page.as_mut().map(|(page, _)| &mut page[..])
    }

    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        self.page
            .as_ref()
            .and_then(|(page, _)| page.get(..self.len))
            .unwrap_or_default()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// False, and nothing changes, when there is no room for all of it.
    #[must_use]
    pub fn extend(&mut self, bytes: &[u8]) -> bool {
        if bytes.is_empty() {
            return true;
        }
        let (from, to) = (self.len, self.len + bytes.len());
        let Some(room) = self.page().and_then(|page| page.get_mut(from..to)) else {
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
        if end == 0 {
            return self.clear();
        }
        let page = self.page.as_mut();
        if let Some(removed) = page.and_then(|(page, _)| page.get_mut(end..self.len)) {
            removed.zeroize();
        }
        self.len = end;
    }

    pub fn clear(&mut self) {
        if let Some((mut page, _alone)) = self.page.take() {
            page.zeroize();
        }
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
        let mut secret = Secret::new();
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
        let mut secret = Secret::new();
        assert!(secret.extend(b"hunter2"));
        secret.pop();
        assert_eq!(secret.page().unwrap()[..8], *b"hunter\0\0");
        secret.clear();
        assert!(secret.page.is_none());
        assert!(secret.push('x'));
        secret.pop();
        assert!(secret.page.is_none());
    }

    #[test]
    fn both_kinds_of_pages_are_empty_and_writable() {
        for page in [secret_page, locked_page] {
            match page() {
                Ok(mut page) => {
                    assert!(page.iter().all(|b| *b == 0));
                    page.fill(1);
                }
                // An old kernel, or one that has it turned off
                Err(error) => assert_eq!(error.raw_os_error(), Some(libc::ENOSYS)),
            }
        }
    }

    #[test]
    fn taking_leaves_nothing() {
        for unreachable in [false, true] {
            let mut secret = Secret::new();
            secret.set_unreachable(unreachable);
            assert!(secret.extend(b"hunter2"));
            let taken = secret.take();
            assert_eq!((taken.bytes(), secret.bytes()), (&b"hunter2"[..], &b""[..]));
            assert!(secret.push('x'));
            assert_eq!(taken.bytes(), b"hunter2");
        }
    }

    #[test]
    fn what_was_typed_moves_to_the_other_kind() {
        let mut secret = Secret::new();
        assert!(secret.extend(b"hunter2"));
        for unreachable in [true, false, false] {
            let before = secret.page.as_ref().map(|(page, _)| page.as_ptr());
            let same = secret.unreachable == unreachable;
            secret.set_unreachable(unreachable);
            assert_eq!(secret.bytes(), b"hunter2");
            let after = secret.page.as_ref().map(|(page, _)| page.as_ptr());
            // The old one is still there while the new one is made
            assert_eq!(before == after, same);
        }
        secret.clear();
        secret.set_unreachable(true);
        assert!(secret.page.is_none(), "there is one for nothing");
    }

    #[test]
    fn is_limited() {
        let mut secret = Secret::new();
        while secret.push('x') {}
        assert_eq!(secret.count(), Secret::MAX_TYPED);
        assert!(!secret.extend(&[0; CAPACITY]));
        assert_eq!(secret.count(), Secret::MAX_TYPED);
    }

    #[test]
    fn is_not_printed() {
        let mut secret = Secret::new();
        assert!(secret.extend(b"hunter2"));
        assert_eq!(format!("{secret:?}"), "Secret");
    }
}
