//! What the kernel says about devices that come and go. From the kernel itself, so it doesn't matter whether udev runs.

use std::io;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};

use rustix::io::Errno;
use rustix::net::netlink::{KOBJECT_UEVENT, SocketAddrNetlink};
use rustix::net::{AddressFamily, RecvFlags, SocketFlags, SocketType};

/// The multicast group of the kernel. The next one is udev's.
const KERNEL: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Add,
    Remove,
    Change,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// With the name below `/dev`
    Device {
        action: Action,
        subsystem: String,
        name: String,
    },
    /// Some were lost: look at everything again
    Lost,
}

pub struct Uevents(OwnedFd);

impl Uevents {
    pub fn new() -> io::Result<Self> {
        let socket = rustix::net::socket_with(
            AddressFamily::NETLINK,
            SocketType::DGRAM,
            SocketFlags::CLOEXEC | SocketFlags::NONBLOCK,
            Some(KOBJECT_UEVENT),
        )?;
        rustix::net::bind(&socket, &SocketAddrNetlink::new(0, KERNEL))?;
        Ok(Self(socket))
    }

    /// The next one about a device. None when there is no more for now.
    pub fn next(&self) -> Option<Event> {
        // More than the kernel ever sends
        let mut buffer = [0; 8192];
        loop {
            match rustix::net::recvfrom(&self.0, &mut buffer, RecvFlags::empty()) {
                Ok((_, length, from)) => {
                    let from = from.and_then(|from| SocketAddrNetlink::try_from(from).ok());
                    // Programs may send here too, with their own number
                    if from.is_some_and(|from| from.pid() == 0)
                        && let Some(event) = buffer.get(..length).and_then(parse)
                    {
                        return Some(event);
                    }
                }
                Err(Errno::INTR) => {}
                Err(Errno::NOBUFS) => return Some(Event::Lost),
                Err(_) => return None,
            }
        }
    }
}

impl AsFd for Uevents {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}

/// `add@/devices/…`, and then `KEY=value`, each with a zero at the end.
fn parse(message: &[u8]) -> Option<Event> {
    let mut action = None;
    let mut subsystem = None;
    let mut name = None;
    for line in message.split(|b| *b == 0).skip(1) {
        let Some((key, value)) = std::str::from_utf8(line).ok()?.split_once('=') else {
            continue;
        };
        match key {
            "ACTION" => {
                action = match value {
                    "add" => Some(Action::Add),
                    "remove" => Some(Action::Remove),
                    "change" => Some(Action::Change),
                    _ => return None,
                }
            }
            "SUBSYSTEM" => subsystem = Some(value.to_owned()),
            "DEVNAME" => name = Some(value.to_owned()),
            _ => {}
        }
    }
    Some(Event::Device {
        action: action?,
        subsystem: subsystem?,
        name: name?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_what_the_kernel_sends() {
        let message = b"change@/devices/pci0000:00/0000:00:02.0/drm/card1\0ACTION=change\0\
            DEVPATH=/devices/pci0000:00/0000:00:02.0/drm/card1\0SUBSYSTEM=drm\0HOTPLUG=1\0MAJOR=226\0MINOR=1\0\
            DEVNAME=dri/card1\0DEVTYPE=drm_minor\0SEQNUM=4711\0";
        assert_eq!(
            parse(message),
            Some(Event::Device {
                action: Action::Change,
                subsystem: "drm".into(),
                name: "dri/card1".into(),
            })
        );
        assert_eq!(
            parse(b"add@/module/x\0ACTION=add\0SUBSYSTEM=module\0"),
            None
        );
        assert_eq!(parse(b"libudev\0\xfe\xed\xca\xfe"), None);
        assert_eq!(parse(b""), None);
    }
}
