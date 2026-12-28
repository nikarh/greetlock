//! File descriptors that others only name by their number, and files that nobody else may have written.

use std::fs::{File, Metadata};
use std::io::{self, Read, Write};
use std::os::fd::{FromRawFd, OwnedFd, RawFd};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

use rustix::fs::{AtFlags, FileType, FlockOperation, Mode, OFlags};

/// Whether it belongs to the user this runs as.
#[must_use]
pub fn is_own(of: &Metadata) -> bool {
    of.uid() == rustix::process::geteuid().as_raw()
}

/// Opens what somebody else may have put there. Not what isn't a file: a pipe or a device could be read for ever, and the
/// first already waits when it is opened.
pub fn open_file(path: &Path) -> io::Result<File> {
    let flags = OFlags::NONBLOCK | OFlags::NOCTTY;
    let mut options = File::options();
    let options = options.read(true).custom_flags(flags.bits().cast_signed());
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "it isn't a file",
        ));
    }
    Ok(file)
}

fn of_others() -> io::Error {
    let text = "it belongs to somebody else";
    io::Error::new(io::ErrorKind::PermissionDenied, text)
}

/// A directory that nobody but the user this runs as can write to. Everything goes by its descriptor, so it doesn't
/// matter what becomes of its path.
pub struct OwnDirectory(File);

impl OwnDirectory {
    /// What is being written. Only one process at a time does that
    const NEW: &str = "new";

    /// `below` is made if it isn't there, `base` has to be. All of them have to be this user's.
    pub fn make(base: &Path, below: &[&str]) -> io::Result<Self> {
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
        let own = |directory: OwnedFd| {
            let directory = File::from(directory);
            let of = directory.metadata()?;
            if is_own(&of) {
                Ok((directory, of.mode()))
            } else {
                Err(of_others())
            }
        };
        let (mut directory, mut mode) = own(rustix::fs::open(base, flags, Mode::empty())?)?;
        for name in below {
            match rustix::fs::mkdirat(&directory, *name, Mode::RWXU) {
                Ok(()) | Err(rustix::io::Errno::EXIST) => {}
                Err(error) => return Err(error.into()),
            }
            let next = rustix::fs::openat(&directory, *name, flags, Mode::empty())?;
            (directory, mode) = own(next)?;
        }
        if mode & 0o022 != 0 {
            return Err(of_others());
        }
        Ok(Self(directory))
    }

    /// Only a file, and only one of this user's.
    pub fn open(&self, name: &str) -> io::Result<File> {
        let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
        let file = File::from(rustix::fs::openat(&self.0, name, flags, Mode::empty())?);
        let of = file.metadata()?;
        if of.is_file() && is_own(&of) {
            Ok(file)
        } else {
            Err(of_others())
        }
    }

    /// All at once or not at all, and only if nobody else is writing here and there is not more than `most` in the end.
    pub fn write(&self, name: &str, content: &[u8], most: u64) -> io::Result<()> {
        // A descriptor of its own, as another one of this process would share the lock
        let turn = rustix::fs::openat(
            &self.0,
            ".",
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )?;
        rustix::fs::flock(&turn, FlockOperation::NonBlockingLockExclusive)?;
        let written = self.write_alone(name, content, most);
        // Closing it isn't enough: a child that was just started may still have a copy
        rustix::fs::flock(&turn, FlockOperation::Unlock)?;
        written
    }

    fn write_alone(&self, name: &str, content: &[u8], most: u64) -> io::Result<()> {
        // Somebody may have crashed here
        self.remove(Self::NEW)?;
        let used: u64 = self.files()?.iter().map(|(_, length)| length).sum();
        if used.saturating_add(content.len() as u64) > most {
            return Err(io::Error::new(io::ErrorKind::QuotaExceeded, "it is full"));
        }
        let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC;
        let new = rustix::fs::openat(&self.0, Self::NEW, flags, Mode::RUSR | Mode::WUSR)?;
        let written = File::from(new)
            .write_all(content)
            .and_then(|()| Ok(rustix::fs::renameat(&self.0, Self::NEW, &self.0, name)?));
        if written.is_err() {
            let _ = self.remove(Self::NEW);
        }
        written
    }

    /// If it is there.
    pub fn remove(&self, name: &str) -> io::Result<()> {
        match rustix::fs::unlinkat(&self.0, name, AtFlags::empty()) {
            Ok(()) | Err(rustix::io::Errno::NOENT) => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    /// The names of all files that were written, and their length.
    pub fn files(&self) -> io::Result<Vec<(String, u64)>> {
        let mut files = Vec::new();
        for entry in rustix::fs::Dir::read_from(&self.0)? {
            let entry = entry?;
            let Ok(name) = entry.file_name().to_str() else {
                continue;
            };
            let Ok(of) = rustix::fs::statat(&self.0, name, AtFlags::SYMLINK_NOFOLLOW) else {
                continue;
            };
            if name != Self::NEW && FileType::from_raw_mode(of.st_mode) == FileType::RegularFile {
                files.push((name.to_owned(), u64::try_from(of.st_size).unwrap_or(0)));
            }
        }
        Ok(files)
    }
}

/// The text of a file, if that and its directory belong to the user this runs as.
pub fn read_own(path: &Path) -> io::Result<Vec<u8>> {
    // First, as in the directory of somebody else opening a file can take for ever
    if !is_own(&path.parent().unwrap_or(Path::new("/")).metadata()?) {
        return Err(of_others());
    }
    let mut file = File::open(path)?;
    if !is_own(&file.metadata()?) {
        return Err(of_others());
    }
    let mut content = Vec::new();
    file.read_to_end(&mut content)?;
    Ok(content)
}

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
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn nothing_but_files_is_opened() {
        let path = std::env::temp_dir().join(format!("greetlock-pipe-{}", std::process::id()));
        rustix::fs::mkfifoat(rustix::fs::CWD, &path, 0o600.into()).unwrap();
        for not_a_file in [&path, Path::new("/dev/zero"), Path::new("/")] {
            let error = open_file(not_a_file).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        }
        std::fs::remove_file(path).unwrap();
        assert!(open_file(Path::new("/etc/passwd")).is_ok());
    }

    #[test]
    fn only_own_files_count() {
        if rustix::process::geteuid().is_root() {
            return;
        }
        let directory = std::env::temp_dir().join(format!("greetlock-own-{}", std::process::id()));
        std::fs::create_dir(&directory).unwrap();
        let own = directory.join("file");
        std::fs::write(&own, "own").unwrap();
        assert_eq!(read_own(&own).unwrap(), b"own");
        let refused = |path: &Path| read_own(path).unwrap_err().kind();
        assert_eq!(refused(&directory.join("none")), io::ErrorKind::NotFound);
        // Of root, in a directory of root's and in an own one
        assert_eq!(
            refused(Path::new("/etc/passwd")),
            io::ErrorKind::PermissionDenied
        );
        std::os::unix::fs::symlink("/etc/passwd", directory.join("link")).unwrap();
        assert_eq!(
            refused(&directory.join("link")),
            io::ErrorKind::PermissionDenied
        );
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn a_directory_nobody_else_can_write_to() {
        if rustix::process::geteuid().is_root() {
            return;
        }
        let base = std::env::temp_dir().join(format!("greetlock-directory-{}", std::process::id()));
        std::fs::create_dir(&base).unwrap();
        let open = || OwnDirectory::make(&base, &["a", "b"]);
        let directory = open().unwrap();
        let within = base.join("a/b");
        let mode = |path: &Path| path.metadata().unwrap().mode() & 0o777;
        assert_eq!((mode(&base.join("a")), mode(&within)), (0o700, 0o700));

        directory.write("one", b"12345", 10).unwrap();
        assert_eq!(mode(&within.join("one")), 0o600);
        // What a crash left is neither counted nor in the way
        std::fs::write(within.join("new"), "half of someth").unwrap();
        assert_eq!(directory.files().unwrap(), [("one".to_owned(), 5)]);
        directory.write("two", b"12345", 10).unwrap();
        let full = directory.write("three", b"1", 10).unwrap_err();
        assert_eq!(full.kind(), io::ErrorKind::QuotaExceeded);
        assert_eq!(std::fs::read_dir(&within).unwrap().count(), 2);
        directory.remove("two").unwrap();
        directory.remove("two").unwrap();

        // Somebody else is writing
        let other = File::open(&within).unwrap();
        other.lock().unwrap();
        assert!(directory.write("four", b"1", 10).is_err());
        drop(other);

        let mut text = String::new();
        let mut one = directory.open("one").unwrap();
        one.read_to_string(&mut text).unwrap();
        assert_eq!(text, "12345");
        std::os::unix::fs::symlink("/etc/passwd", within.join("link")).unwrap();
        rustix::fs::mkfifoat(rustix::fs::CWD, within.join("pipe"), 0o600.into()).unwrap();
        for name in ["link", "pipe", "none"] {
            assert!(directory.open(name).is_err(), "{name}");
        }

        std::fs::set_permissions(&within, std::fs::Permissions::from_mode(0o770)).unwrap();
        assert!(open().is_err(), "others can write to it");
        assert!(OwnDirectory::make(Path::new("/"), &["tmp"]).is_err());
        assert!(OwnDirectory::make(&base, &["link"]).is_ok());
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn children_do_not_keep_the_directory_locked() {
        let base = std::env::temp_dir().join(format!("greetlock-children-{}", std::process::id()));
        std::fs::create_dir(&base).unwrap();
        let directory = OwnDirectory::make(&base, &["a"]).unwrap();
        std::thread::scope(|scope| {
            let children = scope.spawn(|| {
                for _ in 0..200 {
                    let child = std::process::Command::new("true").status();
                    assert!(child.unwrap().success());
                }
            });
            while !children.is_finished() {
                directory.write("one", b"1", 10).unwrap();
            }
        });
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn duplicates_are_the_same_file() {
        let file = std::fs::File::open("/proc/self/comm").unwrap();
        let mut copy = std::fs::File::from(duplicate(file.as_raw_fd()).unwrap());
        drop(file);
        assert!(copy.read(&mut [0; 4]).unwrap() > 0);
        assert!(duplicate(-1).is_err());
    }
}
