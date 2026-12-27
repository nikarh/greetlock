//! The boot splash that the login screen comes after. Its last picture stays until it hears that the login screen is
//! there.

use std::io::Write;
use std::os::linux::net::SocketAddrExt;
use std::os::unix::net::{SocketAddr, UnixStream};

/// Plymouth's, in the abstract namespace.
const SOCKET: &[u8] = b"/org/freedesktop/plymouthd";
/// `plymouth quit --retain-splash`
const QUIT: &[u8] = b"Q\x02\x02\x01\0";

pub struct Splash(UnixStream);

impl Splash {
    /// `None` if there is none, which is usual.
    pub fn find() -> Option<Self> {
        let socket = SocketAddr::from_abstract_name(SOCKET).ok()?;
        UnixStream::connect_addr(&socket).ok().map(Self)
    }

    pub fn end(&self) {
        let _ = (&self.0).write_all(QUIT);
    }
}
