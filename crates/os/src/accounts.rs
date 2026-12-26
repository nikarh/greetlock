//! The users of this machine, also those that aren't in `/etc/passwd`.

use std::ffi::{CStr, c_char, c_int};
use std::io;
use std::ptr::null_mut;
use std::sync::Mutex;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account {
    pub uid: u32,
    pub name: String,
    /// The full name, and what else people put there, with commas in between
    pub comment: String,
    pub shell: String,
}

/// libc has one position in the list for the whole process.
static LIST: Mutex<()> = Mutex::new(());

pub fn by_id(uid: u32) -> io::Result<Option<Account>> {
    // SAFETY: all of it is valid for the call, and the result is null or the entry.
    read(|entry, buffer, length, found| unsafe {
        libc::getpwuid_r(uid, entry, buffer, length, found)
    })
}

/// Calls `add` with each of them, up to an error. It must not ask for them again.
pub fn all(mut add: impl FnMut(Account)) -> io::Result<()> {
    let _one_at_a_time = LIST
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    // SAFETY: these only move the position in the list.
    unsafe { libc::setpwent() };
    let result = loop {
        // SAFETY: as in `by_id`.
        let next = read(|entry, buffer, length, found| unsafe {
            libc::getpwent_r(entry, buffer, length, found)
        });
        match next {
            Ok(Some(account)) => add(account),
            Ok(None) => break Ok(()),
            Err(error) => break Err(error),
        }
    };
    // SAFETY: as above.
    unsafe { libc::endpwent() };
    result
}

/// `call` gets an entry to fill, a buffer for its strings and where to say that it did, as `getpwuid_r` does.
fn read(
    call: impl Fn(*mut libc::passwd, *mut c_char, usize, *mut *mut libc::passwd) -> c_int,
) -> io::Result<Option<Account>> {
    let mut buffer: Vec<c_char> = vec![0; 1024];
    loop {
        // SAFETY: null pointers and zeros are a valid passwd.
        let mut entry: libc::passwd = unsafe { std::mem::zeroed() };
        let mut found = null_mut();
        let error = call(
            &raw mut entry,
            buffer.as_mut_ptr(),
            buffer.len(),
            &raw mut found,
        );
        match error {
            0 if found.is_null() => return Ok(None),
            0 => {}
            libc::ENOENT => return Ok(None),
            libc::EINTR => continue,
            // The strings don't fit. libc stays at the same entry
            libc::ERANGE if buffer.len() < 1 << 20 => {
                buffer.resize(buffer.len() * 4, 0);
                continue;
            }
            error => return Err(io::Error::from_raw_os_error(error)),
        }
        let text = |text: *const c_char| {
            if text.is_null() {
                return String::new();
            }
            // SAFETY: a string in the buffer, which ends with zero and is still there.
            unsafe { CStr::from_ptr(text) }
                .to_string_lossy()
                .into_owned()
        };
        return Ok(Some(Account {
            uid: entry.pw_uid,
            name: text(entry.pw_name),
            comment: text(entry.pw_gecos),
            shell: text(entry.pw_shell),
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_root() {
        let root = by_id(0).unwrap().unwrap();
        assert_eq!(root.name, "root");
        let mut accounts = Vec::new();
        all(|account| accounts.push(account)).unwrap();
        assert!(accounts.contains(&root));
        assert_eq!(by_id(u32::MAX - 7).unwrap(), None);
    }

    #[test]
    fn long_entries_fit() {
        let length = std::cell::Cell::new(0);
        let result = read(|_, _, given, _| {
            length.set(given);
            if given < 5000 { libc::ERANGE } else { 0 }
        });
        assert_eq!((result.unwrap(), length.get()), (None, 16384));
        assert!(read(|_, _, _, _| libc::ERANGE).is_err());
    }
}
