//! The few system calls that need `unsafe`, or that everything else relies on for its security.
#![allow(unsafe_code)]

use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::sync::Arc;
use std::sync::mpsc;

use rustix::event::EventfdFlags;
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

/// Must be called while there is only one thread: the child has only that one, and whatever another held locked would
/// stay locked in it.
pub fn fork() -> io::Result<Fork> {
    let threads = std::fs::read_dir("/proc/self/task").map_or(1, Iterator::count);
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

/// Lets other threads send messages to the event loop, and wakes it up.
pub struct Mailbox<T> {
    sender: mpsc::Sender<T>,
    wake: Arc<OwnedFd>,
}

impl<T> Clone for Mailbox<T> {
    fn clone(&self) -> Self {
        Self {
            sender: self.sender.clone(),
            wake: self.wake.clone(),
        }
    }
}

impl<T> Mailbox<T> {
    pub fn new() -> io::Result<(Self, Inbox<T>)> {
        let wake = Arc::new(rustix::event::eventfd(
            0,
            EventfdFlags::CLOEXEC | EventfdFlags::NONBLOCK,
        )?);
        let (sender, receiver) = mpsc::channel();
        Ok((
            Self {
                sender,
                wake: wake.clone(),
            },
            Inbox { receiver, wake },
        ))
    }

    pub fn send(&self, message: T) {
        // The receiver is only gone when the process ends
        if self.sender.send(message).is_ok() {
            let _ = rustix::io::write(&*self.wake, &1u64.to_ne_bytes());
        }
    }
}

pub struct Inbox<T> {
    receiver: mpsc::Receiver<T>,
    wake: Arc<OwnedFd>,
}

impl<T> Inbox<T> {
    pub fn fd(&self) -> BorrowedFd<'_> {
        self.wake.as_fd()
    }

    pub fn next(&self) -> Option<T> {
        let mut count = [0; 8];
        let _ = rustix::io::read(&*self.wake, &mut count);
        self.receiver.try_recv().ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mailbox_wakes_up() {
        let (mailbox, inbox) = Mailbox::new().unwrap();
        assert_eq!(inbox.next(), None);
        let other = mailbox.clone();
        std::thread::spawn(move || (0..3).for_each(|i| other.send(i)))
            .join()
            .unwrap();
        let mut poll = [rustix::event::PollFd::from_borrowed_fd(
            inbox.fd(),
            rustix::event::PollFlags::IN,
        )];
        assert_eq!(rustix::event::poll(&mut poll, None).unwrap(), 1);
        assert_eq!(
            std::iter::from_fn(|| inbox.next()).collect::<Vec<_>>(),
            [0, 1, 2]
        );
    }
}
