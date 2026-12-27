//! The boot splash that the login screen comes after. Its last picture stays until it hears that the login screen is
//! there.

use std::io::Write;
use std::os::unix::net::UnixStream;
use std::time::Duration;

use greetlock_os::process;

/// Plymouth's, in the abstract namespace.
const SOCKET: &[u8] = b"/org/freedesktop/plymouthd";
/// `plymouth quit --retain-splash`
const QUIT: &[u8] = b"Q\x02\x02\x01\0";
/// The login screen doesn't wait longer than this for one that is busy.
const PATIENCE: Duration = Duration::from_secs(1);

pub struct Splash(UnixStream);

impl Splash {
    /// `None` if there is none, which is usual.
    pub fn find() -> Option<Self> {
        process::connect_to_root(SOCKET, PATIENCE).ok().map(Self)
    }

    pub fn end(&self) {
        let _ = (&self.0).write_all(QUIT);
    }
}
