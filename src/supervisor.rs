//! Keeps the lock screen running.
//!
//! When a lock screen crashes the compositor keeps the screen locked, but there is nothing left to unlock it with. So
//! it runs in a child of this process, which does nothing but wait and start another one that takes the lock over.
//!
//! ```text
//! greetlock ─ supervisor ─ lock screen ─ PAM
//! ```

use std::io::{Read, Write};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rustix::process::{WaitOptions, WaitStatus};

use crate::config::{Config, Renderer, SCREENSHOT};
use crate::sys::{self, Fork};
use crate::ui::{self, Exit, Progress};

/// How a lock screen says why it ended. Everything else is a crash.
const DONE: i32 = 0;
const LOCK_AGAIN: i32 = 10;
const REFUSED: i32 = 11;
const NO_COMPOSITOR: i32 = 12;
const UNSUPPORTED: i32 = 13;

const ASKED: u8 = b'A';
const LOCKED: u8 = b'L';
const SHOWN: u8 = b'S';
const UNLOCKED: u8 = b'U';

/// After so many crashes in a row it is tried without the GPU, and then without the config.
const CRASHES_WITH_GPU: u32 = 2;
const CRASHES_WITH_CONFIG: u32 = 4;
/// A screen that was never locked isn't worth more. One that was gets tried for as long as it takes.
const CRASHES_UNLOCKED: u32 = 6;
const REFUSALS: u32 = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("the compositor refused the lock: another lock screen may be running")]
    Refused,
    #[error("the lock screen crashed too often")]
    Crashed,
    #[error("the lock screen doesn't work with this compositor")]
    Unsupported,
    #[error("there is no compositor")]
    NoCompositor,
}

/// What is known about the lock from the children so far.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct Lock {
    asked: bool,
    locked: bool,
    crashes: u32,
    refusals: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Next {
    /// The user is back
    Over,
    /// Another child, after a pause
    Again(Duration),
    Failed(Error),
}

impl Lock {
    fn progress(&mut self, byte: u8) {
        match byte {
            ASKED => self.asked = true,
            LOCKED => {
                self.locked = true;
                // Whatever went wrong before, this one works
                self.crashes = 0;
            }
            UNLOCKED => *self = Self::default(),
            _ => {}
        }
    }

    /// None as code: killed by a signal.
    fn ended(&mut self, code: Option<i32>) -> Next {
        match code {
            Some(DONE) => {
                *self = Self::default();
                Next::Over
            }
            Some(LOCK_AGAIN) => {
                *self = Self {
                    asked: true,
                    ..Self::default()
                };
                Next::Again(Duration::ZERO)
            }
            Some(NO_COMPOSITOR) => Next::Failed(Error::NoCompositor),
            Some(UNSUPPORTED) => Next::Failed(Error::Unsupported),
            // The compositor may need a moment to notice that the last one is gone
            Some(REFUSED) if self.locked && self.refusals < REFUSALS => {
                self.refusals += 1;
                Next::Again(Duration::from_millis(200))
            }
            Some(REFUSED) => {
                *self = Self::default();
                Next::Failed(Error::Refused)
            }
            _ => {
                self.crashes += 1;
                if !self.locked && self.crashes >= CRASHES_UNLOCKED {
                    return Next::Failed(Error::Crashed);
                }
                let pause = match self.crashes {
                    1 => 0,
                    n => (50 << n.min(5)).min(1000),
                };
                Next::Again(Duration::from_millis(pause))
            }
        }
    }
}

pub struct Supervisor {
    pub config: PathBuf,
    /// Where requests to lock arrive. None: locks right away, once
    pub standby: Option<UnixListener>,
    /// Told once that the lock screen is there
    pub waiting: Option<OwnedFd>,
}

impl Supervisor {
    pub fn run(mut self) -> Result<(), Error> {
        let mut lock = Lock {
            asked: self.standby.is_none(),
            ..Lock::default()
        };
        loop {
            let (code, lived) = match self.child(&mut lock) {
                Ok(ended) => ended,
                Err(error) => {
                    tracing::error!("can't start the lock screen: {error}");
                    (None, Duration::ZERO)
                }
            };
            // One that waited for hours and then crashed says nothing about the next one
            if !lock.asked && lived > Duration::from_mins(1) {
                lock.crashes = 0;
            }
            match lock.ended(code) {
                Next::Over if self.standby.is_none() => return Ok(()),
                Next::Over => {}
                Next::Again(pause) => std::thread::sleep(pause),
                Next::Failed(Error::Refused) if self.standby.is_some() => {
                    tracing::error!("{}", Error::Refused);
                }
                Next::Failed(error) => return Err(error),
            }
        }
    }

    /// Runs one lock screen until it ends. Returns its exit code, and how long it ran.
    fn child(&mut self, lock: &mut Lock) -> std::io::Result<(Option<i32>, Duration)> {
        let start = Instant::now();
        let (progress, says) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::CLOEXEC)?;
        let child = match sys::fork()? {
            Fork::Child => {
                drop(progress);
                std::process::exit(self.lock_screen(*lock, says));
            }
            Fork::Parent(child) => child,
        };
        drop(says);
        let mut progress = std::fs::File::from(progress);
        let mut byte = [0];
        // Until it ends, and its processes with it
        while progress.read_exact(&mut byte).is_ok() {
            lock.progress(byte[0]);
            if byte[0] == SHOWN
                && let Some(waiting) = self.waiting.take()
            {
                let _ = rustix::io::write(&waiting, &[SHOWN]);
            }
        }
        let status = loop {
            match rustix::process::waitpid(Some(child), WaitOptions::empty()) {
                Ok(Some((_, status))) => break status,
                Ok(None) | Err(rustix::io::Errno::INTR) => {}
                Err(error) => return Err(error.into()),
            }
        };
        let code = status.exit_status();
        if !matches!(code, Some(DONE | LOCK_AGAIN)) {
            log_end(status);
        }
        Ok((code, start.elapsed()))
    }

    /// The child.
    fn lock_screen(&self, lock: Lock, says: OwnedFd) -> i32 {
        let waits = self.standby.is_some() && !lock.asked;
        if waits {
            sys::die_with_parent();
        }
        let mut config = if lock.crashes >= CRASHES_WITH_CONFIG {
            Config::built_in()
        } else {
            Config::load_or_built_in(&self.config)
        };
        if lock.crashes >= CRASHES_WITH_GPU {
            config.general.renderer = Renderer::Cpu;
        }
        let images = config
            .background
            .iter()
            .filter_map(|b| b.path.as_deref())
            .filter(|p| *p != SCREENSHOT)
            .map(PathBuf::from);
        let options = ui::Options {
            files: std::iter::once(self.config.clone()).chain(images).collect(),
            config,
            relock: lock.locked,
            waits,
            requests: self.standby.as_ref().and_then(|s| s.try_clone().ok()),
            progress: Box::new(move |progress| {
                let byte = match progress {
                    Progress::Asked => ASKED,
                    Progress::Locked => LOCKED,
                    Progress::Shown => SHOWN,
                    Progress::Unlocked => UNLOCKED,
                };
                let _ = rustix::io::write(says.as_fd(), &[byte]);
            }),
        };
        match ui::lock(options) {
            Ok(Exit::Done) => DONE,
            Ok(Exit::LockAgain) => LOCK_AGAIN,
            Ok(Exit::Refused) => REFUSED,
            Err(error) => {
                tracing::error!("{error}");
                match error {
                    ui::Error::Connect(_) => NO_COMPOSITOR,
                    ui::Error::Unsupported(_) => UNSUPPORTED,
                    _ => 1,
                }
            }
        }
    }
}

fn log_end(status: WaitStatus) {
    if let Some(signal) = status.terminating_signal() {
        tracing::error!("the lock screen was killed by signal {signal}");
    } else {
        let code = status.exit_status().unwrap_or(-1);
        tracing::error!("the lock screen exited with {code}");
    }
}

/// Of the process that waits for requests, one per compositor.
pub fn socket_path() -> Option<PathBuf> {
    let display = std::env::var_os("WAYLAND_DISPLAY").unwrap_or_else(|| "wayland-0".into());
    let name = Path::new(&display)
        .file_name()?
        .to_string_lossy()
        .into_owned();
    let folder = std::env::var_os("XDG_RUNTIME_DIR").filter(|d| !d.is_empty())?;
    Some(Path::new(&folder).join(format!("greetlock-{name}.sock")))
}

pub fn listen(path: &Path) -> std::io::Result<UnixListener> {
    match UnixStream::connect(path) {
        Ok(_) => return Err(std::io::Error::other("it is running already")),
        Err(error) if error.kind() == std::io::ErrorKind::ConnectionRefused => {
            // Left behind by one that was killed
            std::fs::remove_file(path)?;
        }
        Err(_) => {}
    }
    UnixListener::bind(path)
}

/// Asks the process that waits for it. False if there is none, or it doesn't get it done.
pub fn ask_standby(path: &Path) -> bool {
    let Ok(mut standby) = UnixStream::connect(path) else {
        return false;
    };
    let mut answer = |wanted: u8, seconds: f32| {
        let mut byte = [0];
        standby
            .set_read_timeout(Some(Duration::from_secs_f32(seconds)))
            .is_ok()
            && standby.read_exact(&mut byte).is_ok()
            && byte[0] == wanted
    };
    // It answers at once unless it hangs, or was just started
    answer(b'A', 1.0) && answer(b'L', 5.0)
}

/// Goes to the background. The caller returns once the screen is locked.
pub fn lock_in_background(config: PathBuf) -> Result<(), Error> {
    let start = || -> std::io::Result<Option<OwnedFd>> {
        let (reader, writer) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::CLOEXEC)?;
        match sys::fork()? {
            Fork::Parent(_) => Ok(Some(reader)),
            Fork::Child => {
                drop(reader);
                // Closing the terminal must not end it
                rustix::process::setsid()?;
                // And who reads the output of the command must not wait until it is unlocked
                let nothing = std::fs::File::options()
                    .read(true)
                    .write(true)
                    .open("/dev/null")?;
                rustix::stdio::dup2_stdin(&nothing)?;
                rustix::stdio::dup2_stdout(&nothing)?;
                rustix::stdio::dup2_stderr(journal().as_ref().unwrap_or(&nothing))?;
                let failed = rustix::io::fcntl_dupfd_cloexec(&writer, 3)?;
                let supervisor = Supervisor {
                    config,
                    standby: None,
                    waiting: Some(writer),
                };
                if let Err(error) = supervisor.run() {
                    tracing::error!("{error}");
                    let _ = std::fs::File::from(failed).write_all(&[error_byte(error)]);
                    std::process::exit(1);
                }
                std::process::exit(0);
            }
        }
    };
    let reader = start().map_err(|error| {
        tracing::error!("{error}");
        Error::Crashed
    })?;
    let mut byte = [0];
    match reader.map(|reader| std::fs::File::from(reader).read_exact(&mut byte)) {
        Some(Ok(())) if byte[0] == SHOWN => Ok(()),
        Some(Ok(())) => Err(error_from(byte[0])),
        // Unlocked before the lock screen had faded in
        _ => Ok(()),
    }
}

/// Whatever is written there goes to the journal of systemd: `journalctl -t greetlock`.
fn journal() -> Option<std::fs::File> {
    let mut journal = UnixStream::connect("/run/systemd/journal/stdout").ok()?;
    // The name, the unit, the priority (6: info), whether lines start with their own one, and where else it goes
    journal.write_all(b"greetlock\n\n6\n0\n0\n0\n0\n").ok()?;
    Some(OwnedFd::from(journal).into())
}

const ERRORS: [Error; 4] = [
    Error::Refused,
    Error::Crashed,
    Error::Unsupported,
    Error::NoCompositor,
];

fn error_byte(error: Error) -> u8 {
    let position = ERRORS.iter().position(|e| *e == error).unwrap_or(1);
    u8::try_from(position).unwrap_or(1)
}

fn error_from(byte: u8) -> Error {
    ERRORS
        .get(usize::from(byte))
        .copied()
        .unwrap_or(Error::Crashed)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: Next = Next::Again(Duration::ZERO);

    #[test]
    fn a_crash_while_locked_is_never_the_end() {
        let mut lock = Lock::default();
        lock.progress(ASKED);
        lock.progress(LOCKED);
        assert_eq!(lock.ended(None), NOW);
        for _ in 0..100 {
            assert!(matches!(lock.ended(Some(101)), Next::Again(_)));
            assert!(lock.asked && lock.locked);
        }
    }

    #[test]
    fn a_crash_before_the_lock_locks_at_once() {
        let mut lock = Lock::default();
        lock.progress(ASKED);
        assert_eq!(lock.ended(None), NOW);
        assert!(lock.asked && !lock.locked);
    }

    #[test]
    fn a_crash_after_unlocking_does_not_lock() {
        let mut lock = Lock::default();
        for byte in [ASKED, LOCKED, SHOWN, UNLOCKED] {
            lock.progress(byte);
        }
        assert_eq!(lock.ended(None), NOW);
        assert!(!lock.asked);
    }

    #[test]
    fn gives_up_on_what_never_worked() {
        let mut lock = Lock::default();
        let ends = std::iter::from_fn(|| Some(lock.ended(Some(1))));
        let tries = ends.take_while(|n| matches!(n, Next::Again(_))).count();
        assert_eq!(tries, CRASHES_UNLOCKED as usize - 1);
    }

    #[test]
    fn a_refusal_counts_only_without_a_lock() {
        let mut lock = Lock::default();
        lock.progress(ASKED);
        assert_eq!(lock.ended(Some(REFUSED)), Next::Failed(Error::Refused));
        lock.progress(LOCKED);
        assert!(matches!(lock.ended(Some(REFUSED)), Next::Again(_)));
    }

    #[test]
    fn errors_survive_the_pipe() {
        for error in ERRORS {
            assert_eq!(error_from(error_byte(error)), error);
        }
    }
}
