//! File descriptors that others only name by their number, and files that nobody else may have written.

use std::fs::{File, Metadata};
use std::io::{self, Read};
use std::os::fd::{FromRawFd, OwnedFd, RawFd};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

use rustix::fs::OFlags;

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

/// The text of a file, if that and its directory belong to the user this runs as.
pub fn read_own(path: &Path) -> io::Result<String> {
    let of_others = || {
        io::Error::new(
            io::ErrorKind::PermissionDenied,
            "it belongs to somebody else",
        )
    };
    // First, as in the directory of somebody else opening a file can take for ever
    if !is_own(&path.parent().unwrap_or(Path::new("/")).metadata()?) {
        return Err(of_others());
    }
    let mut file = File::open(path)?;
    if !is_own(&file.metadata()?) {
        return Err(of_others());
    }
    let mut text = String::new();
    file.read_to_string(&mut text)?;
    Ok(text)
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
        assert_eq!(read_own(&own).unwrap(), "own");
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
    fn duplicates_are_the_same_file() {
        let file = std::fs::File::open("/proc/self/comm").unwrap();
        let mut copy = std::fs::File::from(duplicate(file.as_raw_fd()).unwrap());
        drop(file);
        assert!(copy.read(&mut [0; 4]).unwrap() > 0);
        assert!(duplicate(-1).is_err());
    }
}
