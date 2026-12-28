//! Keeps the lock screen running.
//!
//! When a lock screen crashes the compositor keeps the screen locked, but there is nothing left to unlock it with. So
//! it runs in a child of this process, which does nothing but wait and start another one that takes the lock over.
//!
//! ```text
//! greetlock ─ supervisor ─ lock screen ─ PAM
//! ```

use std::fs::TryLockError;
use std::io::{Read, Write};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use greetlock_os::process::{self, Fork};
use rustix::event::{PollFd, PollFlags, Timespec};
use rustix::process::{Pid, PidfdFlags, WaitOptions, WaitStatus};

use crate::login1;
use crate::ui::{self, Exit, Progress};
use greetlock_scene::config::{Config, Renderer, SCREENSHOT};

/// How a lock screen says why it ended. Everything else is a crash.
const DONE: i32 = 0;
const LOCK_AGAIN: i32 = 10;
const REFUSED: i32 = 11;
const NO_COMPOSITOR: i32 = 12;
const UNSUPPORTED: i32 = 13;

const ASKED: u8 = b'A';
const REQUESTED: u8 = b'R';
const LOCKED: u8 = b'L';
const SHOWN: u8 = b'S';
const UNLOCKED: u8 = b'U';
/// The number of the compositor's process follows
const COMPOSITOR: u8 = b'C';

/// After so many crashes in a row it is tried without the GPU, and then without the config.
const CRASHES_WITH_GPU: u32 = 2;
const CRASHES_WITH_CONFIG: u32 = 4;
/// A screen that was never locked isn't worth more. One that was gets tried for as long as it takes.
const CRASHES_UNLOCKED: u32 = 6;
/// One that ran this long and then crashed says nothing about the next one.
const WORKS: Duration = Duration::from_mins(1);
/// After so many in a row, about half a minute, there is no compositor if nothing tells whether its process is gone, and
/// a screen that may be locked is locked by somebody else.
const REFUSALS: u32 = 30;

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

/// What is known about the screen from the children so far.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Screen {
    #[default]
    Unlocked,
    /// One ended before it knew what came of its request, or logind says so
    MaybeLocked,
    Locked,
    /// The lock screen just unlocked it, and has nothing left to do but to end
    Over,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct Lock {
    screen: Screen,
    asked: bool,
    /// The one that runs asked the compositor for it, and didn't say yet what came of it
    requested: bool,
    crashes: u32,
    /// How often in a row it couldn't take over a screen that is locked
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
    /// Then somebody has to be there who can unlock it.
    fn may_be_locked(&self) -> bool {
        self.requested || matches!(self.screen, Screen::MaybeLocked | Screen::Locked)
    }

    fn progress(&mut self, byte: u8) {
        match byte {
            ASKED => self.asked = true,
            REQUESTED => self.requested = true,
            LOCKED => {
                (self.screen, self.requested) = (Screen::Locked, false);
                self.refusals = 0;
            }
            UNLOCKED => {
                *self = Self {
                    screen: Screen::Over,
                    ..Self::default()
                };
            }
            _ => {}
        }
    }

    /// None as code: killed by a signal.
    ///
    /// The code alone never says that the screen was locked or unlocked: some library can have ended the process.
    fn ended(&mut self, code: Option<i32>) -> Next {
        if self.screen == Screen::Over {
            let again = code == Some(LOCK_AGAIN);
            *self = Self {
                asked: again,
                ..Self::default()
            };
            return if again {
                Next::Again(Duration::ZERO)
            } else {
                Next::Over
            };
        }
        let (refused, locked) = (code == Some(REFUSED), self.screen == Screen::Locked);
        // A refusal is an answer, but maybe only because the compositor still thought that the last one is there
        if std::mem::take(&mut self.requested) && !refused && !locked {
            self.screen = Screen::MaybeLocked;
        }
        let is_theirs = refused && !locked && self.refusals >= REFUSALS;
        match code {
            // The compositor may need a moment to notice that the last one is gone, or can't be reached for a while.
            // Without a lock screen nobody could unlock it afterwards
            Some(REFUSED | NO_COMPOSITOR | UNSUPPORTED) if self.may_be_locked() && !is_theirs => {
                self.refusals += 1;
                Next::Again(Duration::from_millis(200) * self.refusals.min(5))
            }
            Some(NO_COMPOSITOR) => Next::Failed(Error::NoCompositor),
            Some(UNSUPPORTED) => Next::Failed(Error::Unsupported),
            Some(REFUSED) => {
                *self = Self::default();
                Next::Failed(Error::Refused)
            }
            _ => {
                self.crashes += 1;
                if !self.may_be_locked() && self.crashes >= CRASHES_UNLOCKED {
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

/// Whether the compositor has ended, and the lock with it.
fn is_gone(compositor: Option<&OwnedFd>, code: Option<i32>, lock: &Lock) -> bool {
    let Some(process) = compositor else {
        return code == Some(NO_COMPOSITOR) && lock.refusals >= REFUSALS;
    };
    let mut poll = [PollFd::new(process, PollFlags::IN)];
    rustix::event::poll(&mut poll, Some(&Timespec::default())).is_ok_and(|ended| ended > 0)
}

pub struct Supervisor {
    pub config: PathBuf,
    /// Where requests to lock arrive. None: locks right away, once
    pub standby: Option<Standby>,
    /// Told once that the lock screen is there
    pub waiting: Option<OwnedFd>,
    /// Asks for a lock when logind wants one, only with `standby`
    pub watcher: Option<Watcher>,
    /// The process of the compositor, readable once it has ended
    pub compositor: Option<OwnedFd>,
}

/// The socket for requests, of the only one that waits for them on this compositor.
pub struct Standby {
    path: PathBuf,
    listener: UnixListener,
    /// Another one was there, and left the screen locked
    left_locked: bool,
    /// Locked for as long as any process that was forked from this one lives
    _turn: std::fs::File,
}

impl Standby {
    /// Waits until the last one is gone. When its service was stopped while the screen was locked, that is its lock
    /// screen, which goes on taking requests until then.
    pub fn listen(path: &Path) -> std::io::Result<Self> {
        let turn = std::fs::File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(path.with_extension("lock"))?;
        if let Err(TryLockError::WouldBlock) = turn.try_lock() {
            tracing::info!("another one is there, waiting for its end");
            turn.lock()?;
        }
        // Also if nobody was there: all of them can have been killed at once
        let left_locked = login1::is_locked();
        match std::fs::remove_file(path) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
        Ok(Self {
            path: path.into(),
            listener: UnixListener::bind(path)?,
            left_locked,
            _turn: turn,
        })
    }
}

impl Drop for Standby {
    fn drop(&mut self) {
        // While nobody else can have made it
        let _ = std::fs::remove_file(&self.path);
    }
}

/// A process that waits for `loginctl lock-session` and asks for the lock like everybody else, over the socket. So no
/// request is lost while a lock screen ends and the next one starts.
pub struct Watcher {
    socket: PathBuf,
    process: Option<(Pid, OwnedFd)>,
}

impl Watcher {
    pub fn new(socket: PathBuf) -> Self {
        Self {
            socket,
            process: None,
        }
    }

    /// Asks until the request has arrived somewhere: when a service is started again while the screen is locked, its
    /// socket belongs to the lock screen that is there, and to the new one only after that has ended.
    fn ask(&self) {
        loop {
            // While it fades out it answers nobody, and then it does or is gone
            match ask(&self.socket, None) {
                Answer::Locked => return,
                Answer::Late => {
                    return tracing::error!("logind wanted a lock, but there was no answer");
                }
                Answer::Nobody => std::thread::sleep(Duration::from_millis(50)),
            }
        }
    }

    /// Must be called while there is only one thread.
    fn start(&mut self, delay: Duration) {
        let start = || {
            let pid = match process::fork()? {
                Fork::Child => {
                    process::die_with_parent();
                    std::thread::sleep(delay);
                    let error = login1::watch_lock_requests(|| self.ask());
                    if let Err(error) = error {
                        tracing::error!("logind can't ask for locking: {error}");
                    }
                    std::process::exit(1);
                }
                Fork::Parent(pid) => pid,
            };
            let handle = rustix::process::pidfd_open(pid, PidfdFlags::empty())?;
            std::io::Result::Ok((pid, handle))
        };
        self.process = match start() {
            Ok(process) => Some(process),
            Err(error) => {
                tracing::error!("logind can't ask for locking: {error}");
                None
            }
        };
    }

    /// Starts one if there is none, or it ended.
    pub fn check(&mut self) {
        let Some((pid, _)) = &self.process else {
            return self.start(Duration::ZERO);
        };
        let ended = rustix::process::waitpid(Some(*pid), WaitOptions::NOHANG);
        if !matches!(ended, Ok(None)) {
            self.start(Duration::from_secs(1));
        }
    }
}

impl Supervisor {
    pub fn run(mut self) -> Result<(), Error> {
        let left_locked = self.standby.as_ref().is_some_and(|s| s.left_locked);
        let mut lock = Lock {
            asked: self.standby.is_none() || left_locked,
            ..Lock::default()
        };
        if left_locked {
            lock.screen = Screen::MaybeLocked;
        }
        loop {
            let (code, lived) = match self.child(&mut lock) {
                Ok(ended) => ended,
                Err(error) => {
                    tracing::error!("can't start the lock screen: {error}");
                    (None, Duration::ZERO)
                }
            };
            if lived > WORKS {
                lock.crashes = 0;
            }
            if lock.may_be_locked() && is_gone(self.compositor.as_ref(), code, &lock) {
                return Err(Error::NoCompositor);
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
        if let Some(watcher) = &mut self.watcher {
            watcher.check();
        }
        let (progress, says) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::CLOEXEC)?;
        let child = match process::fork()? {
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
        loop {
            self.watch_until(&progress);
            if progress.read_exact(&mut byte).is_err() {
                break;
            }
            lock.progress(byte[0]);
            if byte[0] == COMPOSITOR {
                self.compositor = compositor(&mut progress);
            }
            if byte[0] == SHOWN
                && let Some(waiting) = self.waiting.take()
            {
                let _ = rustix::io::write(&waiting, &[SHOWN]);
            }
        }
        let status = wait_for(child)?;
        let code = status.exit_status();
        if !matches!(code, Some(DONE | LOCK_AGAIN)) {
            log_end(status);
        }
        Ok((code, start.elapsed()))
    }

    /// Until there is something to read. Sees to it that there is a watcher.
    fn watch_until(&mut self, progress: &std::fs::File) {
        while let Some(watcher) = &mut self.watcher {
            let Some((_, handle)) = &watcher.process else {
                return;
            };
            let mut polls = [
                PollFd::new(progress, PollFlags::IN),
                PollFd::new(handle, PollFlags::IN),
            ];
            let polled = rustix::event::poll(&mut polls, None);
            let [progress, ended] = polls.map(|p| !p.revents().is_empty());
            if progress || !matches!(polled, Ok(_) | Err(rustix::io::Errno::INTR)) {
                return;
            }
            if ended {
                watcher.check();
            }
        }
    }

    /// The child.
    fn lock_screen(&self, lock: Lock, says: OwnedFd) -> i32 {
        let waits = self.standby.is_some() && !lock.asked;
        if waits {
            process::die_with_parent();
        }
        let config = config_after(lock.crashes, &self.config);
        let images = config
            .background
            .iter()
            .filter_map(|b| b.path.as_deref())
            .filter(|p| *p != SCREENSHOT)
            .map(PathBuf::from);
        let theme = config.theme_file().map(PathBuf::from);
        let shaders = config.background.iter().filter_map(|b| b.shader_file());
        let shaders: Vec<_> = shaders.map(PathBuf::from).collect();
        let others = theme.into_iter().chain(images).chain(shaders);
        let options = ui::Options {
            files: std::iter::once(self.config.clone()).chain(others).collect(),
            config,
            relock: lock.may_be_locked(),
            waits,
            requests: self
                .standby
                .as_ref()
                .and_then(|s| s.listener.try_clone().ok()),
            progress: Box::new(move |progress| {
                let byte = match progress {
                    Progress::Connected(compositor) => {
                        let [a, b, c, d] = compositor.as_raw_pid().to_ne_bytes();
                        let _ = rustix::io::write(says.as_fd(), &[COMPOSITOR, a, b, c, d]);
                        return;
                    }
                    Progress::Asked => ASKED,
                    Progress::Requested => REQUESTED,
                    Progress::Locked => LOCKED,
                    Progress::Shown => SHOWN,
                    Progress::Unlocked => UNLOCKED,
                };
                let _ = rustix::io::write(says.as_fd(), &[byte]);
            }),
        };
        match ui::lock(options) {
            Ok(Exit::Done | Exit::Session) => DONE,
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

/// The process whose number the lock screen writes.
fn compositor(from: &mut std::fs::File) -> Option<OwnedFd> {
    let mut number = [0; 4];
    from.read_exact(&mut number).ok()?;
    let pid = Pid::from_raw(i32::from_ne_bytes(number))?;
    rustix::process::pidfd_open(pid, PidfdFlags::empty()).ok()
}

fn config_after(crashes: u32, file: &Path) -> Config {
    let mut config = if crashes >= CRASHES_WITH_CONFIG {
        Config::built_in()
    } else {
        Config::load_or_built_in(file)
    };
    if crashes >= CRASHES_WITH_GPU {
        config.general.renderer = Renderer::Cpu;
    }
    config
}

fn wait_for(child: Pid) -> std::io::Result<WaitStatus> {
    loop {
        match rustix::process::waitpid(Some(child), WaitOptions::empty()) {
            Ok(Some((_, status))) => return Ok(status),
            Ok(None) | Err(rustix::io::Errno::INTR) => {}
            Err(error) => return Err(error.into()),
        }
    }
}

/// The login screen. One that crashes is replaced by another one, in the end without the GPU and the config, because
/// without a login screen nobody can use the machine.
pub fn greet(config: &Path) -> Result<(), Error> {
    let mut crashes = 0;
    loop {
        let start = Instant::now();
        let child = match process::fork() {
            Ok(Fork::Child) => {
                process::die_with_parent();
                let options = ui::Options {
                    config: config_after(crashes, config),
                    files: Vec::new(),
                    relock: false,
                    waits: false,
                    requests: None,
                    progress: Box::new(|_| {}),
                };
                std::process::exit(match ui::greet(options) {
                    Ok(_) => DONE,
                    Err(error) => {
                        tracing::error!("{error}");
                        match error {
                            ui::Error::Connect(_) => NO_COMPOSITOR,
                            _ => 1,
                        }
                    }
                });
            }
            Ok(Fork::Parent(child)) => child,
            Err(error) => {
                tracing::error!("can't start the login screen: {error}");
                return Err(Error::Crashed);
            }
        };
        let status = wait_for(child).map_err(|_| Error::Crashed)?;
        match status.exit_status() {
            Some(DONE) => return Ok(()),
            Some(NO_COMPOSITOR) => return Err(Error::NoCompositor),
            _ => log_end(status),
        }
        crashes = if start.elapsed() > WORKS {
            1
        } else {
            crashes + 1
        };
        if crashes >= CRASHES_UNLOCKED {
            // Then greetd starts everything again
            if ui::in_a_compositor()
                && let Err(error) = ui::end_compositor()
            {
                tracing::error!("can't end the compositor: {error}");
            }
            return Err(Error::Crashed);
        }
    }
}

fn log_end(status: WaitStatus) {
    if let Some(signal) = status.terminating_signal() {
        tracing::error!("the screen was killed by signal {signal}");
    } else {
        let code = status.exit_status().unwrap_or(-1);
        tracing::error!("the screen exited with {code}");
    }
}

/// Of the process that waits for requests, one per compositor. None if nothing says which one it is.
pub fn socket_path() -> Option<PathBuf> {
    let variable = |name| std::env::var_os(name).filter(|value| !value.is_empty());
    // A connection that is there already, to whomever
    if variable("WAYLAND_SOCKET").is_some() {
        return None;
    }
    let folder = PathBuf::from(variable("XDG_RUNTIME_DIR")?);
    let display = variable("WAYLAND_DISPLAY").unwrap_or_else(|| "wayland-0".into());
    Some(socket_of(&folder, Path::new(&display)))
}

/// Others can have a socket with the same name in another folder.
fn socket_of(folder: &Path, display: &Path) -> PathBuf {
    let path = folder.join(display);
    let own = path.strip_prefix(folder).unwrap_or(&path);
    let name = login1::escape(&own.to_string_lossy());
    folder.join(format!("greetlock-{name}.sock"))
}

/// What became of a request to lock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Answer {
    Locked,
    /// It arrived, but took too long
    Late,
    /// There is no socket, or it was closed before anybody saw the request
    Nobody,
}

/// `patience`: for how long at most nobody may see the request.
fn ask(path: &Path, patience: Option<Duration>) -> Answer {
    let Ok(mut standby) = UnixStream::connect(path) else {
        return Answer::Nobody;
    };
    let mut answer = |wanted: u8, patience: Option<Duration>| {
        let mut byte = [0];
        standby.set_read_timeout(patience)?;
        standby.read_exact(&mut byte)?;
        std::io::Result::Ok(byte[0] == wanted)
    };
    match answer(ASKED, patience) {
        Ok(true) => {}
        Err(error) if error.kind() != std::io::ErrorKind::WouldBlock => return Answer::Nobody,
        _ => return Answer::Late,
    }
    match answer(LOCKED, Some(Duration::from_secs(5))) {
        Ok(true) => Answer::Locked,
        _ => Answer::Late,
    }
}

/// Asks the process that waits for it. False if there is none, or it doesn't get it done.
pub fn ask_standby(path: &Path) -> bool {
    // It answers at once unless it hangs, or was just started
    ask(path, Some(Duration::from_secs(1))) == Answer::Locked
}

/// Goes to the background. The caller returns once the screen is locked.
pub fn lock_in_background(config: PathBuf) -> Result<(), Error> {
    let start = || -> std::io::Result<Option<OwnedFd>> {
        let (reader, writer) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::CLOEXEC)?;
        match process::fork()? {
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
                    watcher: None,
                    compositor: None,
                };
                let result = supervisor.run();
                let byte = result.map_or_else(error_byte, |()| UNLOCKED);
                let _ = std::fs::File::from(failed).write_all(&[byte]);
                if let Err(error) = result {
                    tracing::error!("{error}");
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
        // It may be unlocked before the lock screen had faded in
        Some(Ok(())) if matches!(byte[0], SHOWN | UNLOCKED) => Ok(()),
        Some(Ok(())) => Err(error_from(byte[0])),
        // It was killed, and who called this may be about to suspend the machine
        _ => Err(Error::Crashed),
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
        let codes = [101, DONE, LOCK_AGAIN, REFUSED, NO_COMPOSITOR, UNSUPPORTED].map(Some);
        for code in [&codes[..], &[None]].concat().repeat(50) {
            assert!(matches!(lock.ended(code), Next::Again(_)));
            assert!(lock.asked && lock.screen == Screen::Locked);
            // The next one took over, and crashes as well
            lock.progress(LOCKED);
        }
        assert!(lock.crashes >= CRASHES_WITH_CONFIG, "{lock:?}");
    }

    #[test]
    fn a_crash_after_the_request_is_like_one_while_locked() {
        let mut lock = Lock::default();
        lock.progress(ASKED);
        for code in [None, Some(1), Some(DONE), Some(NO_COMPOSITOR)].repeat(20) {
            lock.progress(REQUESTED);
            assert!(matches!(lock.ended(code), Next::Again(_)), "{code:?}");
            // The next one crashes before it gets there
            assert!(matches!(lock.ended(None), Next::Again(_)));
            assert!(lock.asked);
            assert_eq!(lock.screen, Screen::MaybeLocked);
        }
        // The compositor hasn't noticed yet that the last one is gone
        lock.refusals = 0;
        lock.progress(REQUESTED);
        assert!(matches!(lock.ended(Some(REFUSED)), Next::Again(_)));
        lock.progress(REQUESTED);
        lock.progress(LOCKED);
        lock.progress(UNLOCKED);
        assert_eq!(lock.ended(Some(DONE)), Next::Over);
        assert_eq!(lock, Lock::default());
    }

    #[test]
    fn a_screen_that_somebody_else_locked_is_left_to_them() {
        let mut lock = Lock {
            asked: true,
            screen: Screen::MaybeLocked,
            ..Lock::default()
        };
        let ends = std::iter::from_fn(|| {
            lock.progress(REQUESTED);
            Some(lock.ended(Some(REFUSED)))
        });
        let ends: Vec<_> = ends.take(REFUSALS as usize + 1).collect();
        let (last, before) = ends.split_last().unwrap();
        assert!(before.iter().all(|next| matches!(next, Next::Again(_))));
        assert_eq!(*last, Next::Failed(Error::Refused));
        assert_eq!(lock, Lock::default());
    }

    #[test]
    fn it_ends_when_it_was_unlocked() {
        let mut lock = Lock::default();
        for byte in [ASKED, LOCKED, SHOWN, UNLOCKED] {
            lock.progress(byte);
        }
        assert_eq!(lock.ended(Some(DONE)), Next::Over);
    }

    #[test]
    fn a_crash_before_the_lock_locks_at_once() {
        let mut lock = Lock::default();
        lock.progress(ASKED);
        assert_eq!(lock.ended(None), NOW);
        assert!(lock.asked && lock.screen == Screen::Unlocked);
    }

    #[test]
    fn a_crash_after_unlocking_does_not_lock() {
        let mut lock = Lock::default();
        for byte in [ASKED, LOCKED, SHOWN, UNLOCKED] {
            lock.progress(byte);
        }
        assert_eq!(lock.ended(None), Next::Over);
        assert_eq!(lock, Lock::default());
    }

    #[test]
    fn a_code_alone_is_no_success() {
        for before in [&[][..], &[ASKED]] {
            for code in [DONE, LOCK_AGAIN] {
                let mut lock = Lock::default();
                for byte in before {
                    lock.progress(*byte);
                }
                let ends = std::iter::from_fn(|| Some(lock.ended(Some(code))));
                let last = ends.take(CRASHES_UNLOCKED as usize).last();
                assert_eq!(last, Some(Next::Failed(Error::Crashed)), "{code}");
            }
        }
    }

    #[test]
    fn locks_again_when_it_is_asked_to() {
        let mut lock = Lock::default();
        lock.progress(UNLOCKED);
        assert_eq!(lock.ended(Some(LOCK_AGAIN)), NOW);
        assert!(lock.asked && lock.screen == Screen::Unlocked);
    }

    #[test]
    fn every_compositor_has_a_socket_of_its_own() {
        let folder = Path::new("/run/user/1000");
        let name = |display: &str| socket_of(folder, Path::new(display));
        let own = name("wayland-1");
        assert_eq!(own, folder.join(r"greetlock-wayland\x2d1.sock"));
        assert_eq!(name("/run/user/1000/wayland-1"), own);
        let others = [
            "wayland-2",
            "/tmp/wayland-1",
            "/tmp/a/wayland-1",
            "/tmp/a-wayland-1",
        ];
        let all: std::collections::HashSet<_> = others.map(name).into_iter().chain([own]).collect();
        assert_eq!(all.len(), 5, "{all:?}");
    }

    #[test]
    fn a_compositor_is_gone_when_its_process_is() {
        let mut process = std::process::Command::new("cat")
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let pid = i32::try_from(process.id()).unwrap();
        let handle = rustix::process::pidfd_open(Pid::from_raw(pid).unwrap(), PidfdFlags::empty());
        let handle = handle.unwrap();
        let mut lock = Lock {
            screen: Screen::Locked,
            refusals: 1000,
            ..Lock::default()
        };
        let code = Some(NO_COMPOSITOR);
        assert!(!is_gone(Some(&handle), code, &lock));
        process.kill().unwrap();
        process.wait().unwrap();
        assert!(is_gone(Some(&handle), None, &lock));
        // Without knowing the process
        assert!(is_gone(None, code, &lock) && !is_gone(None, None, &lock));
        lock.refusals = 1;
        assert!(!is_gone(None, code, &lock));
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
        lock.progress(REQUESTED);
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
