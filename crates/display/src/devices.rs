//! Where the displays and keyboards come from.

use std::fs::File;
use std::io;
use std::os::fd::OwnedFd;

use rustix::fs::{CWD, Dir, Mode, OFlags};

/// Gives the cards to `Cards`.
pub trait Open {
    /// The names below `/dev` of all in a directory of it.
    fn list(&self, directory: &str) -> Vec<String>;

    /// Like "dri/card0".
    fn open(&self, name: &str) -> io::Result<File>;

    /// What the kernel calls the driver of a card, if that can be told without opening it.
    fn driver(&self, _name: &str) -> Option<String> {
        None
    }

    /// Somebody else decides who may draw, and has done so.
    fn decides(&self) -> bool {
        false
    }
}

/// `/dev`, by a handle: it stays the same directory while the root changes around the splash.
pub struct Devices(OwnedFd);

impl Devices {
    pub fn new() -> io::Result<Self> {
        let flags = OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC;
        Ok(Self(rustix::fs::openat(CWD, "/dev", flags, Mode::empty())?))
    }
}

impl Open for Devices {
    fn open(&self, name: &str) -> io::Result<File> {
        let flags = OFlags::RDWR | OFlags::NONBLOCK | OFlags::CLOEXEC | OFlags::NOCTTY;
        Ok(rustix::fs::openat(&self.0, name, flags, Mode::empty())?.into())
    }

    fn driver(&self, name: &str) -> Option<String> {
        let card = name.strip_prefix("dri/")?;
        let driver = std::fs::read_link(format!("/sys/class/drm/{card}/device/driver")).ok()?;
        Some(driver.file_name()?.to_str()?.to_owned())
    }

    /// Nothing if it isn't there, which it only is once there is a device for it.
    fn list(&self, directory: &str) -> Vec<String> {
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
