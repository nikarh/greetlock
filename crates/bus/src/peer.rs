//! D-Bus without a bus: straight to who offers a socket, such as systemd before there is any bus. Nothing in here waits.

use std::collections::HashSet;
use std::io::{self, ErrorKind, Read, Write};
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::net::UnixStream;
use std::path::Path;

use dbus::arg::AppendAll;
use dbus::{Message, MessageType};

/// Not even the list of all units comes near it.
const LONGEST: usize = 16 << 20;

pub struct Peer {
    stream: UnixStream,
    /// Whether it has let us in
    open: bool,
    input: Vec<u8>,
    output: Vec<u8>,
    serial: u32,
    waiting: HashSet<u32>,
}

/// The number of a call, which its answer has as well.
pub type Call = u32;

/// What came in.
pub enum News {
    Signal(Message),
    Answer(Call, Result<Message, dbus::Error>),
}

impl Peer {
    pub fn connect(path: &Path, uid: u32) -> io::Result<Self> {
        let stream = UnixStream::connect(path)?;
        stream.set_nonblocking(true)?;
        // The digits of the number in hexadecimal
        let id: String = uid.to_string().chars().flat_map(|c| ['3', c]).collect();
        let mut peer = Self {
            stream,
            open: false,
            input: Vec::new(),
            output: format!("\0AUTH EXTERNAL {id}\r\nBEGIN\r\n").into(),
            serial: 0,
            waiting: HashSet::new(),
        };
        peer.flush()?;
        Ok(peer)
    }

    pub fn call(
        &mut self,
        service: &str,
        path: &str,
        interface: &str,
        method: &str,
        arguments: impl AppendAll,
    ) -> io::Result<Call> {
        let mut message =
            Message::new_method_call(service, path, interface, method).map_err(io::Error::other)?;
        message.append_all(arguments);
        self.serial += 1;
        message.set_serial(self.serial);
        message.marshal(|bytes| {
            self.output.extend_from_slice(bytes);
            Ok::<_, io::Error>(())
        })?;
        self.waiting.insert(self.serial);
        self.flush()?;
        Ok(self.serial)
    }

    /// Whether something still has to be written once there is room.
    #[must_use]
    pub fn is_full(&self) -> bool {
        !self.output.is_empty()
    }

    fn flush(&mut self) -> io::Result<()> {
        while !self.output.is_empty() {
            match self.stream.write(&self.output) {
                Ok(0) => return Err(ErrorKind::WriteZero.into()),
                Ok(length) => drop(self.output.drain(..length)),
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    /// Everything that is there. An error means that the connection is gone.
    pub fn read(&mut self) -> io::Result<Vec<News>> {
        self.flush()?;
        let mut news = Vec::new();
        let mut buffer = [0; 16 << 10];
        loop {
            match self.stream.read(&mut buffer) {
                // What came before still counts, the next time says it again
                Ok(0) if news.is_empty() => return Err(ErrorKind::UnexpectedEof.into()),
                Ok(0) => break,
                Ok(length) => {
                    self.input
                        .extend_from_slice(buffer.get(..length).unwrap_or_default());
                    self.take(&mut news)?;
                }
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                Err(error) => return Err(error),
            }
        }
        Ok(news)
    }

    fn take(&mut self, news: &mut Vec<News>) -> io::Result<()> {
        let invalid = || io::Error::from(ErrorKind::InvalidData);
        if !self.open {
            let Some(end) = self.input.windows(2).position(|w| w == b"\r\n") else {
                return Ok(());
            };
            if !self.input.starts_with(b"OK ") {
                return Err(ErrorKind::PermissionDenied.into());
            }
            self.input.drain(..end + 2);
            self.open = true;
        }
        let mut done = 0;
        loop {
            let rest = self.input.get(done..).unwrap_or_default();
            let length = Message::demarshal_bytes_needed(rest).map_err(|()| invalid())?;
            if length > LONGEST {
                return Err(invalid());
            }
            let Some(bytes) = rest.get(..length) else {
                break;
            };
            let mut message = Message::demarshal(bytes).map_err(io::Error::other)?;
            done += length;
            match message.msg_type() {
                MessageType::Signal => news.push(News::Signal(message)),
                MessageType::MethodReturn | MessageType::Error => {
                    let call = message.get_reply_serial().unwrap_or_default();
                    if self.waiting.remove(&call) {
                        let error = message.as_result().err();
                        news.push(News::Answer(call, error.map_or(Ok(message), Err)));
                    }
                }
                MessageType::MethodCall => {}
            }
        }
        self.input.drain(..done);
        Ok(())
    }
}

impl AsFd for Peer {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.stream.as_fd()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;

    #[test]
    fn calls_and_signals() {
        let path = std::env::temp_dir().join(format!("greetlock-peer-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path).unwrap();
        let mut peer = Peer::connect(&path, 0).unwrap();
        let (mut other, _) = listener.accept().unwrap();
        std::fs::remove_file(&path).unwrap();
        let call = peer.call("a.b", "/", "a.b", "Greet", ("hello",)).unwrap();

        let mut buffer = [0; 1024];
        let length = other.read(&mut buffer).unwrap();
        let hello = b"\0AUTH EXTERNAL 30\r\nBEGIN\r\n";
        let rest = buffer[..length].strip_prefix(hello).unwrap();
        // The call may come a bit later than the greeting
        let mut rest = rest.to_vec();
        while rest.len() < 16 || rest.len() < Message::demarshal_bytes_needed(&rest).unwrap() {
            let length = other.read(&mut buffer).unwrap();
            rest.extend_from_slice(&buffer[..length]);
        }
        let asked = Message::demarshal(&rest).unwrap();
        assert_eq!(asked.read1::<&str>().unwrap(), "hello");

        let mut answer = b"OK 1234\r\n".to_vec();
        let mut signal = Message::new_signal("/x", "a.b", "Rang")
            .unwrap()
            .append1(7u32);
        signal.set_serial(1);
        let mut reply = Message::new_method_return(&asked).unwrap().append1("hi");
        reply.set_serial(2);
        for message in [signal, reply] {
            message
                .marshal(|bytes| {
                    answer.extend_from_slice(bytes);
                    Ok::<_, ()>(())
                })
                .unwrap();
        }
        // In pieces that don't end where the messages do
        let mut news = Vec::new();
        for piece in answer.chunks(7) {
            other.write_all(piece).unwrap();
            news.extend(peer.read().unwrap());
        }
        let [News::Signal(signal), News::Answer(answered, Ok(reply))] = &news[..] else {
            panic!("{} messages", news.len())
        };
        assert_eq!(signal.read1::<u32>().unwrap(), 7);
        assert_eq!((*answered, reply.read1::<&str>().unwrap()), (call, "hi"));

        drop(other);
        assert!(peer.read().is_err());
    }

    #[test]
    fn who_is_refused_is_told() {
        let path = std::env::temp_dir().join(format!("greetlock-refuse-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path).unwrap();
        let mut peer = Peer::connect(&path, 1000).unwrap();
        let (mut other, _) = listener.accept().unwrap();
        std::fs::remove_file(&path).unwrap();
        other.write_all(b"REJECTED EXTERNAL\r\n").unwrap();
        let error = peer.read().err().unwrap();
        assert_eq!(error.kind(), ErrorKind::PermissionDenied);
    }
}
