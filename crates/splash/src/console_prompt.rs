//! systemd's password prompt on the console, held back while the splash asks, as it is for Plymouth: by the file whose
//! absence that prompt's units make a condition. See `docs/boot-splash.md`.

use std::io;
use std::path::Path;
use std::time::Duration;

const PID: &str = "/run/plymouth/pid";
/// A question that no display shows for this long ends the splash, and the console asks.
pub const UNSEEN: Duration = Duration::from_secs(5);

/// Before systemd hears that the splash is ready: it starts the console's prompt after that.
pub fn hold() -> io::Result<()> {
    let path = Path::new(PID);
    std::fs::create_dir_all(path.parent().unwrap_or(path))?;
    std::fs::write(path, std::process::id().to_string())
}

/// Whoever starts the prompt's unit after this gets the prompt.
pub fn release() {
    match std::fs::remove_file(PID) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => {
            tracing::warn!("the console's prompt stays off: {error}");
        }
        _ => {}
    }
}
