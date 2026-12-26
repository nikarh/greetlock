//! PAM, in a process of its own.
//!
//! Its modules run arbitrary code, may block for seconds and may crash. There they can't stop the lock screen from
//! drawing, nor see its memory. The process is forked before there are any threads, and gets the typed password over a
//! socket pair, one message per answer.

use std::io;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::path::Path;

use greetlock_os::process::{self, Fork};
use greetlock_pam::Conversation;
use greetlock_secret::Secret;
use rustix::net::{AddressFamily, RecvFlags, SendFlags, SocketFlags, SocketType};

use super::{Event, MAX_MESSAGE};

/// The end of the lock screen.
pub struct Pam {
    socket: OwnedFd,
}

impl Pam {
    /// Forks, so there must be no other threads yet.
    pub fn start(service: &str, user: &str) -> io::Result<Self> {
        let service = usable_service(service);
        let (ours, theirs) = rustix::net::socketpair(
            AddressFamily::UNIX,
            SocketType::SEQPACKET,
            SocketFlags::CLOEXEC,
            None,
        )?;
        match process::fork()? {
            Fork::Parent(_) => Ok(Self { socket: ours }),
            Fork::Child => {
                process::die_with_parent();
                drop(ours);
                serve(&theirs, service, user);
                std::process::exit(0);
            }
        }
    }

    pub fn fd(&self) -> BorrowedFd<'_> {
        self.socket.as_fd()
    }

    /// Starts checking, or answers what PAM asked.
    pub fn answer(&self, secret: &Secret) -> io::Result<()> {
        send_secret(&self.socket, secret)
    }

    /// What PAM says next. Call it when the socket is readable. An error means that the process is gone.
    pub fn event(&self) -> io::Result<Event> {
        let mut buffer = [0; MAX_MESSAGE];
        let (len, _) = rustix::net::recv(&self.socket, &mut buffer, RecvFlags::empty())?;
        let message = buffer.get(..len).unwrap_or_default();
        Event::decode(message).ok_or_else(|| io::Error::other("the process of PAM is gone"))
    }
}

/// Without a file for the service PAM uses `other`, which lets nobody in: the user would be locked out.
fn usable_service(service: &str) -> &str {
    let exists = |name: &str| {
        !name.contains('/')
            && ["/etc/pam.d", "/usr/lib/pam.d"]
                .iter()
                .any(|dir| Path::new(dir).join(name).exists())
    };
    if exists(service) {
        return service;
    }
    tracing::warn!("no PAM service {service:?}, using login");
    "login"
}

/// Never empty, an empty message would look like the end.
fn send_secret(socket: &OwnedFd, secret: &Secret) -> io::Result<()> {
    let mut message = Secret::new();
    if !(message.extend(b"A") && message.extend(secret.bytes())) {
        return Err(io::ErrorKind::OutOfMemory.into());
    }
    rustix::net::send(socket, message.bytes(), SendFlags::NOSIGNAL)?;
    Ok(())
}

fn receive_secret(socket: &OwnedFd) -> Option<Secret> {
    let mut buffer = [0; Secret::MAX_TYPED + 1];
    let received = loop {
        match rustix::net::recv(socket, &mut buffer, RecvFlags::empty()) {
            Err(rustix::io::Errno::INTR) => {}
            result => break result,
        }
    };
    let mut secret = Secret::new();
    let complete = match received {
        Ok((len, _)) if len > 0 => secret.extend(buffer.get(1..len)?),
        _ => false,
    };
    zeroize::Zeroize::zeroize(&mut buffer[..]);
    complete.then_some(secret)
}

struct Talk<'a> {
    socket: &'a OwnedFd,
    /// What was typed before PAM asked. Answers its first question
    typed: Option<Secret>,
    gone: bool,
}

impl Talk<'_> {
    fn say(&mut self, event: &Event) {
        if rustix::net::send(self.socket, &event.encode(), SendFlags::NOSIGNAL).is_err() {
            self.gone = true;
        }
    }
}

impl Conversation for Talk<'_> {
    fn ask(&mut self, question: String) -> Option<Secret> {
        if let Some(typed) = self.typed.take() {
            return Some(typed);
        }
        self.say(&Event::Prompt(question));
        let answer = receive_secret(self.socket);
        self.gone |= answer.is_none();
        answer
    }

    fn info(&mut self, text: String) {
        self.say(&Event::Info(text));
    }

    fn error(&mut self, text: String) {
        self.say(&Event::Error(text));
    }
}

fn serve(socket: &OwnedFd, service: &str, user: &str) {
    while let Some(secret) = receive_secret(socket) {
        let mut talk = Talk {
            socket,
            typed: Some(secret),
            gone: false,
        };
        let result = greetlock_pam::authenticate(service, user, &mut talk);
        talk.say(&result.map_or_else(Event::Failure, |()| Event::Success));
        if talk.gone {
            return;
        }
    }
}
