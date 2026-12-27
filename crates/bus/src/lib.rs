//! Calls and signals on the system bus, through libdbus.

#![forbid(unsafe_code)]

use std::collections::{HashMap, VecDeque};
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
const NO_OWNER: &str = "org.freedesktop.DBus.Error.NameHasNoOwner";

/// Who has the names of the services whose signals are wanted. The bus says when that changes, so nothing has to be
/// asked about a signal: any program can send them, as many as it likes.
#[derive(Default)]
struct Owners(HashMap<String, Option<String>>);

impl Owners {
    /// Whether it comes from one of the services.
    fn admit(&mut self, signal: &Message) -> bool {
        let sender = signal.sender();
        let Some(sender) = sender.as_deref() else {
            return false;
        };
        // Nobody else can have this one
        if sender == BUS {
            if let Ok((name, _, owner)) = signal.read3::<&str, &str, &str>()
                && signal.member().as_deref() == Some("NameOwnerChanged")
                && let Some(known) = self.0.get_mut(name)
            {
                *known = (!owner.is_empty()).then(|| owner.to_owned());
            }
            return false;
        }
        let mut owners = self.0.values().flatten();
        owners.any(|owner| owner == sender)
    }
}

pub struct Bus {
    channel: Channel,
    owners: Owners,
    /// Those that came while a call waited for its answer
    signals: VecDeque<Message>,
}

impl Bus {
    pub fn connect() -> Result<Self> {
        Ok(Self {
            channel: Channel::get_private(BusType::System)?,
            owners: Owners::default(),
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
                    MessageType::Signal => {
                        if self.owners.admit(&message) {
                            self.signals.push_back(message);
                        }
                    }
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

    /// Asks for a signal. There are none of other programs than the services it was called for, see also `is_from`.
    pub fn subscribe(&mut self, service: &str, interface: &str, member: &str) -> Result<()> {
        if !self.owners.0.contains_key(service) {
            self.follow(service)?;
        }
        let rule =
            format!("type='signal',sender='{service}',interface='{interface}',member='{member}'");
        self.ask_bus("AddMatch", &rule)?;
        Ok(())
    }

    fn follow(&mut self, service: &str) -> Result<()> {
        let rule = format!(
            "type='signal',sender='{BUS}',interface='{BUS}',member='NameOwnerChanged',arg0='{service}'"
        );
        self.ask_bus("AddMatch", &rule)?;
        // What changes after the answer comes after it
        let owner = match self.ask_bus("GetNameOwner", service) {
            Ok(reply) => Some(reply.read1::<String>()?),
            // It starts when somebody calls it
            Err(error) if error.name() == Some(NO_OWNER) => None,
            Err(error) => return Err(error),
        };
        self.owners.0.insert(service.into(), owner);
        Ok(())
    }

    fn ask_bus(&mut self, method: &str, about: &str) -> Result<Message> {
        self.call(BUS, "/org/freedesktop/DBus", BUS, method, (about,))
    }

    /// Waits for one, no longer than until then.
    pub fn next_signal(&mut self, until: Option<Instant>) -> Result<Option<Message>> {
        if let Some(signal) = self.signals.pop_front() {
            return Ok(Some(signal));
        }
        loop {
            while let Some(message) = self.channel.pop_message() {
                if message.msg_type() == MessageType::Signal && self.owners.admit(&message) {
                    return Ok(Some(message));
                }
            }
            let left = until.map(|until| until.saturating_duration_since(Instant::now()));
            if left.is_some_and(|left| left.is_zero()) {
                return Ok(None);
            }
            // Never too early, that would only go around once more
            let left = left.map(|left| left + Duration::from_millis(1));
            self.channel
                .read_write(left)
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
            if message.msg_type() == MessageType::Signal && self.owners.admit(&message) {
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

    /// Which of the services it is from.
    pub fn is_from(&self, message: &Message, service: &str) -> bool {
        let owner = self.owners.0.get(service).and_then(Option::as_deref);
        owner.is_some() && message.sender().as_deref() == owner
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn signal(sender: &str, member: &str) -> Message {
        let mut signal = Message::new_signal("/", BUS, member).unwrap();
        signal.set_sender(Some(sender.into()));
        signal
    }

    fn changed(sender: &str, name: &str, owner: &str) -> Message {
        signal(sender, "NameOwnerChanged").append3(name, "", owner)
    }

    #[test]
    fn only_services_are_heard() {
        let mut owners = Owners::default();
        assert!(!owners.admit(&signal(":1.1", "Lock")), "nobody is known");
        owners.0.insert("a.service".into(), Some(":1.1".into()));
        owners.0.insert("a.stopped".into(), None);
        assert!(owners.admit(&signal(":1.1", "Lock")));
        assert!(!owners.admit(&signal(":1.10", "Lock")));
        assert!(!owners.admit(&signal(BUS, "Lock")));
    }

    #[test]
    fn follows_a_service_that_starts_again() {
        let mut owners = Owners::default();
        owners.0.insert("a.service".into(), Some(":1.1".into()));
        assert!(!owners.admit(&changed(BUS, "a.service", "")));
        assert!(!owners.admit(&signal(":1.1", "Lock")), "it is gone");
        assert!(!owners.admit(&changed(BUS, "a.service", ":1.7")));
        assert!(owners.admit(&signal(":1.7", "Lock")));
        // Only the bus knows
        assert!(!owners.admit(&changed(":1.9", "a.service", ":1.9")));
        assert!(!owners.admit(&signal(":1.9", "Lock")));
        // Somebody else's name
        assert!(!owners.admit(&changed(BUS, "a.program", ":1.9")));
        assert!(!owners.admit(&signal(":1.9", "Lock")));
    }
}
