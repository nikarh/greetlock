//! `/dev`, by a handle: it stays the same directory while the root changes around the splash.

use std::fs::File;
use std::io;
use std::os::fd::OwnedFd;

use rustix::fs::{CWD, Dir, Mode, OFlags};

pub struct Devices(OwnedFd);

impl Devices {
    pub fn new() -> io::Result<Self> {
        let flags = OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC;
        Ok(Self(rustix::fs::openat(CWD, "/dev", flags, Mode::empty())?))
    }

    /// Like "dri/card0".
    pub fn open(&self, name: &str) -> io::Result<File> {
        let flags = OFlags::RDWR | OFlags::NONBLOCK | OFlags::CLOEXEC | OFlags::NOCTTY;
        Ok(rustix::fs::openat(&self.0, name, flags, Mode::empty())?.into())
    }

    /// The names of all in a directory of it, which isn't there before the first device is.
    pub fn list(&self, directory: &str) -> Vec<String> {
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
        let opened = rustix::fs::openat(&self.0, directory, flags, Mode::empty());
        let Ok(entries) = opened.and_then(Dir::new) else {
            return Vec::new();
        };
        let mut names: Vec<_> = entries
            .filter_map(|entry| {
                let entry = entry.ok()?;
                let name = entry.file_name().to_str().ok()?;
                (!name.starts_with('.')).then(|| format!("{directory}/{name}"))
            })
            .collect();
        names.sort();
        names
    }
}
