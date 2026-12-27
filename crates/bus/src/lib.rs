//! Calls and signals on the system bus, through libdbus.

#![forbid(unsafe_code)]

use std::collections::VecDeque;
use std::io;
use std::os::fd::OwnedFd;
use std::time::{Duration, Instant};

use dbus::MessageType;
use dbus::arg::AppendAll;
use dbus::channel::{BusType, Channel};

pub mod peer;

pub use dbus::arg;
pub use dbus::{Error, Message, Path};

pub type Result<T> = std::result::Result<T, Error>;

const TIMEOUT: Duration = Duration::from_secs(5);
const BUS: &str = "org.freedesktop.DBus";

pub struct Bus {
    channel: Channel,
    /// Those that came while a call waited for its answer
    signals: VecDeque<Message>,
}

impl Bus {
    pub fn connect() -> Result<Self> {
        Ok(Self {
            channel: Channel::get_private(BusType::System)?,
            signals: VecDeque::new(),
        })
    }

    pub fn call(
        &mut self,
        service: &str,
        path: &str,
        interface: &str,
        method: &str,
        arguments: impl AppendAll,
    ) -> Result<Message> {
        let mut message = Message::new_method_call(service, path, interface, method)
            .map_err(|e| Error::new_failed(&e))?;
        message.append_all(arguments);
        let gone = |()| Error::new_failed("the connection to D-Bus is gone");
        let serial = self.channel.send(message).map_err(gone)?;
        let deadline = Instant::now() + TIMEOUT;
        loop {
            // In the order they were sent, which is how others tell what a signal is about
            while let Some(mut message) = self.channel.pop_message() {
                match message.msg_type() {
                    MessageType::Signal => self.signals.push_back(message),
                    MessageType::MethodReturn | MessageType::Error
                        if message.get_reply_serial() == Some(serial) =>
                    {
                        message.as_result()?;
                        return Ok(message);
                    }
                    _ => {}
                }
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(Error::new_failed(&format!("no answer to {method}")));
            }
            // Never too early, that would only go around once more
            let left = left + Duration::from_millis(1);
            self.channel.read_write(Some(left)).map_err(gone)?;
        }
    }

    /// Asks for a signal. Any program can send them, see `is_from`.
    pub fn subscribe(&mut self, service: &str, interface: &str, member: &str) -> Result<()> {
        let rule =
            format!("type='signal',sender='{service}',interface='{interface}',member='{member}'");
        self.call(BUS, "/org/freedesktop/DBus", BUS, "AddMatch", (rule,))?;
        Ok(())
    }

    /// Waits for one.
    pub fn next_signal(&mut self) -> Result<Message> {
        if let Some(signal) = self.signals.pop_front() {
            return Ok(signal);
        }
        loop {
            while let Some(message) = self.channel.pop_message() {
                if message.msg_type() == MessageType::Signal {
                    return Ok(message);
                }
            }
            self.channel
                .read_write(None)
                .map_err(|()| Error::new_failed("the connection to D-Bus is gone"))?;
        }
    }

    /// Can be read when there is something new, for a loop that waits for other things too. What a call left behind is
    /// only in `try_signal`.
    pub fn file(&mut self) -> io::Result<OwnedFd> {
        self.channel.set_watch_enabled(true);
        greetlock_os::files::duplicate(self.channel.watch().fd)
    }

    /// One that is there already.
    pub fn try_signal(&mut self) -> Result<Option<Message>> {
        if let Some(signal) = self.signals.pop_front() {
            return Ok(Some(signal));
        }
        self.channel
            .read_write(Some(Duration::ZERO))
            .map_err(|()| Error::new_failed("the connection to D-Bus is gone"))?;
        while let Some(message) = self.channel.pop_message() {
            if message.msg_type() == MessageType::Signal {
                return Ok(Some(message));
            }
        }
        Ok(None)
    }

    /// Forgets the signals from a sender that came before the answer to the last call.
    pub fn forget_signals_from(&mut self, sender: &str) {
        self.signals
            .retain(|signal| signal.sender().is_none_or(|s| &*s != sender));
    }

    /// Only the owner of the service's name counts.
    pub fn is_from(&mut self, message: &Message, service: &str) -> bool {
        let reply = self.call(
            BUS,
            "/org/freedesktop/DBus",
            BUS,
            "GetNameOwner",
            (service,),
        );
        let owner = reply.and_then(|reply| Ok(reply.read1::<String>()?));
        match (message.sender(), owner) {
            (Some(sender), Ok(owner)) => *sender == *owner,
            _ => false,
        }
    }
}
