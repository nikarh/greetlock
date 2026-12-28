//! Processes: their memory, forking them, and who is at the other end of a socket.

use std::io;
use std::os::fd::{AsRawFd, BorrowedFd};
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use rustix::net::sockopt::{self, Timeout};
use rustix::net::{AddressFamily, SocketAddrUnix, SocketFlags, SocketType};
use rustix::process::{DumpableBehavior, Resource, Rlimit};

/// Closes the memory of this process to others of the same user: no ptrace, no `/proc/<pid>/mem`, no core dump.
///
/// Children made by `fork` stay closed, a program started with `exec` doesn't.
pub fn close_memory() -> io::Result<()> {
    rustix::process::setrlimit(
        Resource::Core,
        Rlimit {
            current: Some(0),
            maximum: Some(0),
        },
    )?;
    rustix::process::set_dumpable_behavior(DumpableBehavior::NotDumpable)?;
    Ok(())
}

/// Where the graphics driver keeps the shaders it compiled, for a user without a home of its own, as that of greetd is.
/// Does nothing if there is a place already, if `directory` doesn't belong to this user, or once there are threads.
pub fn keep_shaders_in(directory: &Path) {
    let set = |name| std::env::var_os(name).is_some_and(|value| !value.is_empty());
    if set("XDG_CACHE_HOME") || set("MESA_SHADER_CACHE_DIR") {
        return;
    }
    let ours = |path: &Path| {
        let user = rustix::process::getuid().as_raw();
        std::fs::metadata(path).is_ok_and(|of| of.is_dir() && of.uid() == user)
    };
    let home = std::env::var_os("HOME").is_some_and(|home| ours(Path::new(&home)));
    let threads = std::fs::read_dir("/proc/self/task").map_or(0, Iterator::count);
    if !home && ours(directory) && threads == 1 {
        // SAFETY: nothing else reads the environment meanwhile, this is the only thread.
        unsafe { std::env::set_var("XDG_CACHE_HOME", directory) };
    }
}

/// Opens it for as long as `f` runs, before there is anything secret in it. A compositor may look into `/proc/<pid>`
/// for who is connecting, which is closed along with the memory.
///
/// With Yama other programs of the user can't use that moment. Without it they could, and keep the access they got, so
/// then the compositor doesn't get to know.
pub fn with_open_proc<T>(f: impl FnOnce() -> T) -> T {
    let scope = std::fs::read_to_string("/proc/sys/kernel/yama/ptrace_scope");
    if !scope.is_ok_and(|scope| matches!(scope.trim(), "1" | "2" | "3")) {
        return f();
    }
    let _ = rustix::process::set_dumpable_behavior(DumpableBehavior::Dumpable);
    let result = f();
    if let Err(error) = rustix::process::set_dumpable_behavior(DumpableBehavior::NotDumpable) {
        // Never with passwords in reach of others
        tracing::error!("can't close the memory again: {error}");
        std::process::exit(1);
    }
    result
}

pub enum Fork {
    Child,
    Parent(rustix::process::Pid),
}

static NOT_INHERITED: AtomicUsize = AtomicUsize::new(0);

/// Goes with memory that a child doesn't get. There is no `fork` as long as there is one of these: something else could
/// be in that place in the child, which would take it for its own.
#[derive(Debug)]
pub struct NotInherited(());

impl NotInherited {
    #[must_use]
    #[allow(clippy::new_without_default)] // It does something
    pub fn new() -> Self {
        NOT_INHERITED.fetch_add(1, Ordering::Relaxed);
        Self(())
    }
}

impl Drop for NotInherited {
    fn drop(&mut self) {
        NOT_INHERITED.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Fails when there is more than one thread: the child has only that one, and whatever another held locked would
/// stay locked in it. Fails also when there is memory that the child wouldn't have, see `NotInherited`.
pub fn fork() -> io::Result<Fork> {
    let threads = std::fs::read_dir("/proc/self/task")?.count();
    if threads != 1 {
        return Err(io::Error::other(format!(
            "can't fork with {threads} threads"
        )));
    }
    if NOT_INHERITED.load(Ordering::Relaxed) != 0 {
        return Err(io::Error::other("can't fork with a password in memory"));
    }
    // SAFETY: single-threaded, and the child has all memory that anything here points to, see above.
    match unsafe { libc::fork() } {
        -1 => Err(io::Error::last_os_error()),
        0 => Ok(Fork::Child),
        pid => rustix::process::Pid::from_raw(pid)
            .map(Fork::Parent)
            .ok_or_else(|| io::Error::other("no pid")),
    }
}

/// Who listens at the other end of a Unix socket.
pub fn peer_pid(socket: BorrowedFd) -> io::Result<rustix::process::Pid> {
    let mut credentials = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut len = libc::socklen_t::try_from(size_of::<libc::ucred>()).map_err(io::Error::other)?;
    // SAFETY: the kernel writes at most `len` bytes, a ucred, which any bytes are valid for.
    let result = unsafe {
        libc::getsockopt(
            socket.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&raw mut credentials).cast(),
            &raw mut len,
        )
    };
    if result != 0 {
        return Err(io::Error::last_os_error());
    }
    rustix::process::Pid::from_raw(credentials.pid)
        .ok_or_else(|| io::Error::other("no process at the other end"))
}

/// To a program of root's that listens at an abstract address, which anybody can take while it is free. Waits for so long
/// at most until there is room, and later to write.
pub fn connect_to_root(name: &[u8], patience: Duration) -> io::Result<UnixStream> {
    let address = SocketAddrUnix::new_abstract_name(name)?;
    let socket = rustix::net::socket_with(
        AddressFamily::UNIX,
        SocketType::STREAM,
        SocketFlags::CLOEXEC,
        None,
    )?;
    sockopt::set_socket_timeout(&socket, Timeout::Send, Some(patience))?;
    rustix::net::connect(&socket, &address)?;
    if !sockopt::socket_peercred(&socket)?.uid.is_root() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "who listens there isn't root",
        ));
    }
    Ok(socket.into())
}

/// Ends this process when the one that started it is gone.
pub fn die_with_parent() {
    let _ = rustix::process::set_parent_process_death_signal(Some(rustix::process::Signal::KILL));
}

/// Ends this process right here: nothing of the libraries in it gets a last word.
pub fn end_now() -> ! {
    // SAFETY: only takes a number, and never returns.
    unsafe { libc::_exit(0) }
}

pub fn outlive_parent() {
    let _ = rustix::process::set_parent_process_death_signal(None);
}

/// What the kernel tells the first process when somebody presses Ctrl+Alt+Del.
pub fn signal_ctrl_alt_del() -> io::Result<()> {
    Ok(rustix::process::kill_process(
        rustix::process::Pid::INIT,
        rustix::process::Signal::INT,
    )?)
}

/// Asks systemd for one of its units, by a signal of its own: `SIGRTMIN+n`, see systemd(1).
pub fn signal_systemd(n: i32) -> io::Result<()> {
    // SAFETY: only numbers. The process with the number 1 is always there.
    match unsafe { libc::kill(1, libc::SIGRTMIN() + n) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}
/// The files of all libraries this program runs with, by the names it looked for. The dynamic loader is one of them.
#[must_use]
pub fn libraries() -> Vec<std::path::PathBuf> {
    unsafe extern "C" fn add(
        library: *mut libc::dl_phdr_info,
        _: libc::size_t,
        all: *mut libc::c_void,
    ) -> libc::c_int {
        // SAFETY: `all` is the vector below, which nobody else uses during the call, and the C library passes a valid
        // struct, whose name is null or a string.
        let (all, name) = unsafe {
            let all = &mut *all.cast::<Vec<std::path::PathBuf>>();
            ((all), (*library).dlpi_name)
        };
        if !name.is_null() {
            // SAFETY: see above.
            let name = unsafe { std::ffi::CStr::from_ptr(name) };
            // The program itself has no name, and what the kernel provides has no path
            if name.to_bytes().starts_with(b"/") {
                let name =
                    <std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(name.to_bytes());
                all.push(name.into());
            }
        }
        0
    }
    let mut all = Vec::new();
    // SAFETY: `add` gets the vector that it expects, and doesn't unwind but for a lack of memory, which aborts.
    unsafe { libc::dl_iterate_phdr(Some(add), (&raw mut all).cast()) };
    all
}
