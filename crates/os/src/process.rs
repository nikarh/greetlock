//! Processes: their memory, forking them, and who is at the other end of a socket.

use std::io;
use std::os::fd::{AsRawFd, BorrowedFd};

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

/// Fails when there is more than one thread: the child has only that one, and whatever another held locked would
/// stay locked in it.
pub fn fork() -> io::Result<Fork> {
    let threads = std::fs::read_dir("/proc/self/task")?.count();
    if threads != 1 {
        return Err(io::Error::other(format!(
            "can't fork with {threads} threads"
        )));
    }
    // SAFETY: single-threaded, see above.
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

/// Ends this process when the one that started it is gone.
pub fn die_with_parent() {
    let _ = rustix::process::set_parent_process_death_signal(Some(rustix::process::Signal::KILL));
}

pub fn outlive_parent() {
    let _ = rustix::process::set_parent_process_death_signal(None);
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
