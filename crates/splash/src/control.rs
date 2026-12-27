//! Those who tell the splash something, or ask it, over Plymouth's socket.

use std::io::{self, ErrorKind, IoSlice, Read, Write};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::linux::net::SocketAddrExt;
use std::os::unix::net::{SocketAddr, UnixListener, UnixStream};
use std::time::Duration;

use greetlock_os::process;
use greetlock_secret::Secret;
use rustix::event::epoll::{self, CreateFlags, EventData, EventFlags};
use rustix::net::{SendAncillaryBuffer, SendFlags};
use rustix::process::Uid;

use crate::protocol::{self, Request};

/// The listener's number, clients count from there.
const LISTENER: u64 = 0;

pub struct Control {
    /// None if somebody else has the address
    listener: Option<UnixListener>,
    clients: Vec<Client>,
    last: u64,
    /// Readable when anything is
    ready: OwnedFd,
    /// Others than root may say that the splash is over
    pub for_all: bool,
    /// Root, but for the tests
    root: Uid,
}

/// So many at once are enough for everybody.
const MOST: usize = 64;
/// And so many for each other user than root. All they have to say is that the login screen is there.
const MOST_OF_OTHERS: usize = 8;
/// Of new ones in one round. The others get their turn after everything else that the splash has to do.
const NEW: usize = 16;
/// How much of one is read in one round.
const READ: usize = 4096;

struct Client {
    id: u64,
    stream: UnixStream,
    pid: Option<i32>,
    user: Uid,
    read: Vec<u8>,
}

/// A request of a client, by its number.
#[derive(Debug, PartialEq, Eq)]
pub struct Asked {
    pub client: u64,
    pub pid: Option<i32>,
    pub root: bool,
    pub request: Request,
}

impl Control {
    pub fn new(name: &[u8]) -> io::Result<Self> {
        let address = SocketAddr::from_abstract_name(name)?;
        let listener = match UnixListener::bind_addr(&address) {
            Ok(listener) => Some(listener),
            // Without that nobody can tell the splash anything, but it can still be there
            Err(error) if error.kind() == ErrorKind::AddrInUse && !is_of_root(name) => {
                tracing::warn!("a program that isn't root has the address of the splash");
                None
            }
            Err(error) => return Err(error),
        };
        let ready = epoll::create(CreateFlags::CLOEXEC)?;
        if let Some(listener) = &listener {
            listener.set_nonblocking(true)?;
            let data = EventData::new_u64(LISTENER);
            epoll::add(&ready, listener, data, EventFlags::IN)?;
        }
        Ok(Self {
            listener,
            clients: Vec::new(),
            last: LISTENER,
            ready,
            for_all: false,
            root: Uid::ROOT,
        })
    }

    /// What was asked since the last time. Not all of it if that is a lot: then this is still readable.
    pub fn read(&mut self) -> Vec<Asked> {
        let mut asked = Vec::new();
        let mut events = Vec::with_capacity(16);
        let now = rustix::event::Timespec::default();
        let buffer = rustix::buffer::spare_capacity(&mut events);
        if epoll::wait(&self.ready, buffer, Some(&now)).is_err() {
            return asked;
        }
        for event in events {
            let id = event.data.u64();
            if id == LISTENER {
                let before = self.last;
                self.accept();
                for id in before..self.last {
                    self.read_from(id + 1, &mut asked);
                }
            } else {
                self.read_from(id, &mut asked);
            }
        }
        asked
    }

    fn accept(&mut self) {
        for _ in 0..NEW {
            let Some(Ok((stream, _))) = self.listener.as_ref().map(UnixListener::accept) else {
                return;
            };
            self.last += 1;
            let id = self.last;
            let added = stream.set_nonblocking(true).and_then(|()| {
                epoll::add(&self.ready, &stream, EventData::new_u64(id), EventFlags::IN)?;
                Ok(rustix::net::sockopt::socket_peercred(&stream)?)
            });
            match added {
                Ok(peer) if peer.uid != self.root && !self.for_all => {
                    tracing::warn!("process {:?} isn't root", peer.pid);
                }
                Ok(peer) if self.has_enough(peer.uid) => {
                    tracing::debug!("too many clients of user {}", peer.uid);
                }
                Ok(peer) => self.clients.push(Client {
                    id,
                    stream,
                    pid: Some(peer.pid.as_raw_nonzero().get()),
                    user: peer.uid,
                    read: Vec::new(),
                }),
                Err(error) => tracing::warn!("a client got lost: {error}"),
            }
        }
    }

    /// Nobody takes the place of somebody else.
    fn has_enough(&self, user: Uid) -> bool {
        let most = if user == self.root {
            MOST
        } else {
            MOST_OF_OTHERS
        };
        self.clients.iter().filter(|c| c.user == user).count() >= most
    }

    fn read_from(&mut self, id: u64, asked: &mut Vec<Asked>) {
        let Some(client) = self.clients.iter_mut().find(|c| c.id == id) else {
            return;
        };
        let mut buffer = [0; 1024];
        let mut left = READ;
        let open = loop {
            match client.stream.read(&mut buffer) {
                Ok(0) => break false,
                Ok(length) => {
                    let read = buffer.get(..length).unwrap_or_default();
                    client.read.extend_from_slice(read);
                    left = left.saturating_sub(length);
                    if left == 0 {
                        break true;
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => break error.kind() == io::ErrorKind::WouldBlock,
            }
        };
        // systemd sends and leaves, and that counts too
        let mut parsed = 0;
        let done = loop {
            match protocol::parse(client.read.get(parsed..).unwrap_or_default()) {
                Ok(Some((request, length))) => {
                    parsed += length;
                    let root = client.user == self.root;
                    let quits = matches!(request, Request::Quit { .. });
                    if !root && !quits {
                        let _ = client.stream.write(&[protocol::REFUSED]);
                        break true;
                    }
                    asked.push(Asked {
                        client: id,
                        pid: client.pid,
                        root,
                        request,
                    });
                    if !root {
                        // Once is enough
                        parsed = client.read.len();
                        break false;
                    }
                }
                Ok(None) => break false,
                Err(()) => break true,
            }
        };
        client.read.drain(..parsed);
        if !open || done {
            self.close(id);
        }
    }

    pub fn is_open(&self, client: u64) -> bool {
        self.clients.iter().any(|c| c.id == client)
    }

    pub fn close(&mut self, client: u64) {
        self.clients.retain(|c| c.id != client);
    }

    /// Those who wait for the end of the splash learn it that way.
    pub fn close_all(&mut self) {
        self.clients.clear();
    }

    /// One of the bytes that are an answer by themselves.
    pub fn reply(&mut self, client: u64, reply: u8) {
        self.send(client, &[IoSlice::new(&[reply])]);
    }

    /// What was typed, straight from its page into the kernel.
    pub fn answer(&mut self, client: u64, secret: &Secret) -> bool {
        let text = secret.bytes();
        // Plymouth's client takes the end of the text for an end of it
        let length = u32::try_from(text.len()).unwrap_or(0).to_ne_bytes();
        self.send(
            client,
            &[
                IoSlice::new(&[protocol::ANSWER]),
                IoSlice::new(&length),
                IoSlice::new(text),
            ],
        )
    }

    fn send(&mut self, client: u64, parts: &[IoSlice<'_>]) -> bool {
        let Some(found) = self.clients.iter().find(|c| c.id == client) else {
            return false;
        };
        let length: usize = parts.iter().map(|part| part.len()).sum();
        let sent = rustix::net::sendmsg(
            &found.stream,
            parts,
            &mut SendAncillaryBuffer::default(),
            SendFlags::NOSIGNAL,
        );
        // Answers are short and the first thing a client reads. One that doesn't isn't waited for
        let all = sent == Ok(length);
        if !all {
            self.close(client);
        }
        all
    }
}

fn is_of_root(name: &[u8]) -> bool {
    process::connect_to_root(name, Duration::from_millis(100)).is_ok()
}

impl AsFd for Control {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.ready.as_fd()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn connect(name: &[u8]) -> UnixStream {
        UnixStream::connect_addr(&SocketAddr::from_abstract_name(name).unwrap()).unwrap()
    }

    #[test]
    fn talks_to_several() {
        let name = format!("greetlock-test-{}", std::process::id());
        let mut control = Control::new(name.as_bytes()).unwrap();
        control.root = rustix::process::geteuid();
        assert_eq!(control.read(), []);
        let (mut a, mut b) = (connect(name.as_bytes()), connect(name.as_bytes()));
        a.write_all(b"*\x02\x05PI").unwrap();
        b.write_all(b"M\x02\x03hi\0a\0").unwrap();
        drop(b);
        let asked = control.read();
        let requests: Vec<_> = asked.iter().map(|a| &a.request).collect();
        assert_eq!(
            requests,
            [&Request::Message("hi".into()), &Request::Ignored('a')]
        );
        assert!(!control.is_open(asked[0].client));

        a.write_all(b"N?\0").unwrap();
        let asked = control.read();
        assert_eq!(asked[0].request, Request::Password("PIN?".into()));
        assert_eq!(
            asked[0].pid,
            i32::try_from(std::process::id()).ok(),
            "who asks again got a wrong answer"
        );
        let mut secret = Secret::new();
        assert!("1234".chars().all(|c| secret.push(c)));
        assert!(control.answer(asked[0].client, &secret));
        let mut answer = [0; 9];
        a.read_exact(&mut answer).unwrap();
        assert_eq!(&answer[..1], [2]);
        assert_eq!(&answer[1..5], 4u32.to_ne_bytes());
        assert_eq!(&answer[5..], b"1234");

        control.close_all();
        assert_eq!(a.read(&mut answer).unwrap(), 0);
        assert!(!control.answer(asked[0].client, &secret));
    }

    #[test]
    fn only_root_may_ask() {
        let name = format!("greetlock-root-{}", std::process::id());
        let mut control = Control::new(name.as_bytes()).unwrap();
        let mut client = connect(name.as_bytes());
        client.write_all(b"*\x02\x05PIN?\0").unwrap();
        // Tests don't run as root
        assert_eq!(control.read(), []);
        assert!(!client.read(&mut [0; 9]).is_ok_and(|length| length > 0));
    }

    #[test]
    fn others_can_only_say_that_it_is_over() {
        let name = format!("greetlock-others-{}", std::process::id());
        let mut control = Control::new(name.as_bytes()).unwrap();
        control.for_all = true;
        // Tests don't run as root
        let mut clients: Vec<_> = (0..20).map(|_| connect(name.as_bytes())).collect();
        for client in &mut clients {
            client.write_all(b"Q\0Q\0").unwrap();
        }
        let asked: Vec<_> = (0..3).flat_map(|_| control.read()).collect();
        assert_eq!(asked.len(), MOST_OF_OTHERS, "each of them once");
        assert!(asked.iter().all(|a| !a.root && control.is_open(a.client)));
        control.close_all();
        let mut client = connect(name.as_bytes());
        client.write_all(b"*\x02\x05PIN?\0Q\0").unwrap();
        assert_eq!(control.read(), []);
        let mut answer = [0; 9];
        assert_eq!(client.read(&mut answer).unwrap(), 1);
        assert_eq!(answer[0], protocol::REFUSED);
    }

    #[test]
    fn nobody_fills_the_memory() {
        let name = format!("greetlock-much-{}", std::process::id());
        let mut control = Control::new(name.as_bytes()).unwrap();
        control.root = rustix::process::geteuid();
        let mut client = connect(name.as_bytes());
        client.set_nonblocking(true).unwrap();
        let pings = b"P\0".repeat(1 << 16);
        let sent = client.write(&pings).unwrap() / 2;
        let first = control.read().len();
        assert!(first < 4096 && first < sent, "{first} of {sent} at once");
        // The rest comes later
        let rest: usize = (0..sent).map(|_| control.read().len()).sum();
        assert_eq!(first + rest, sent);
    }

    #[test]
    fn works_when_somebody_else_has_the_address() {
        let name = format!("greetlock-taken-{}", std::process::id());
        let address = SocketAddr::from_abstract_name(&name).unwrap();
        // Tests don't run as root
        let _other = UnixListener::bind_addr(&address).unwrap();
        let mut control = Control::new(name.as_bytes()).unwrap();
        assert_eq!(control.read(), []);
    }

    #[test]
    fn nonsense_ends_a_client() {
        let name = format!("greetlock-nonsense-{}", std::process::id());
        let mut control = Control::new(name.as_bytes()).unwrap();
        control.root = rustix::process::geteuid();
        let mut client = connect(name.as_bytes());
        client.write_all(b"GET / HTTP/1.1\r\n").unwrap();
        assert_eq!(control.read(), []);
        // It sees that as an end or as an error, but not as an answer
        assert!(!client.read(&mut [0; 9]).is_ok_and(|length| length > 0));
    }
}
