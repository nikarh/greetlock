//! The fingerprint reader, through fprintd, for the user who locked the screen.
//!
//! It runs on a thread of its own: starting fprintd takes about half a second, and stopping a scan may wait until the
//! finger is off the reader. When the process ends, fprintd notices and lets go of the reader.

use std::time::Duration;

use greetlock_bus::arg::{AppendAll, PropMap, prop_cast};
use greetlock_bus::{Bus, Result};
use greetlock_bus::{Message, Path};

use crate::mailbox::Mailbox;

const FPRINT: &str = "net.reactivated.Fprint";
const DEVICE: &str = "net.reactivated.Fprint.Device";
const LOGIN1: &str = "org.freedesktop.login1";
const MANAGER: &str = "org.freedesktop.login1.Manager";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
/// Of scans that don't match. After them only the password is left
const ATTEMPTS: u32 = 4;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// What to tell the user about the reader. Empty: nothing
    Status(String),
    /// The same, because somebody touched it
    Touched(String),
    Failure(String),
    Match,
}

pub fn start<M: Send + 'static>(mailbox: Mailbox<M>, message: fn(Event) -> M) {
    std::thread::spawn(move || {
        let say = |event| mailbox.send(message(event));
        if let Err(error) = run(&say) {
            tracing::warn!("fingerprint: {error}");
            say(Event::Status(String::new()));
        }
    });
}

fn run(say: &dyn Fn(Event)) -> Result<()> {
    let mut bus = Bus::connect()?;
    bus.subscribe(FPRINT, DEVICE, "VerifyStatus")?;
    bus.subscribe(FPRINT, PROPERTIES, "PropertiesChanged")?;
    bus.subscribe(LOGIN1, MANAGER, "PrepareForSleep")?;
    let mut reader = Reader::claim(bus)?;
    let mut failed = 0;
    say(Event::Status(READY.into()));

    loop {
        let Some(signal) = reader.bus.next_signal(None)? else {
            continue;
        };
        let (interface, member) = (signal.interface(), signal.member());
        let (Some(interface), Some(member)) = (interface.as_deref(), member.as_deref()) else {
            continue;
        };
        match (interface, member) {
            (DEVICE, "VerifyStatus") if failed < ATTEMPTS && reader.is_from_scan(&signal) => {
                let (result, done): (String, bool) = signal.read2()?;
                tracing::info!("fingerprint: {result}");
                match Scan::from(result.as_str()) {
                    Scan::Match => {
                        say(Event::Match);
                        return Ok(());
                    }
                    Scan::Retry(hint) => say(Event::Touched(hint.into())),
                    Scan::NoMatch => {
                        failed += 1;
                        reader.stop();
                        if failed == ATTEMPTS {
                            say(Event::Failure(
                                "Too many fingerprints, use the password".into(),
                            ));
                            say(Event::Status(String::new()));
                        } else {
                            say(Event::Failure("Fingerprint not recognized".into()));
                            // Otherwise the same touch counts again
                            std::thread::sleep(Duration::from_millis(250));
                            reader.scan()?;
                            say(Event::Status(READY.into()));
                        }
                    }
                    Scan::Broken => {
                        say(Event::Status(String::new()));
                        if done {
                            failed = ATTEMPTS;
                        }
                    }
                }
            }
            (PROPERTIES, _) if failed < ATTEMPTS && reader.is_from_scan(&signal) => {
                let (_, changed): (String, PropMap) = signal.read2()?;
                if let Some(present) = prop_cast::<bool>(&changed, "finger-present") {
                    say(if *present {
                        Event::Touched("Reading fingerprint…".into())
                    } else {
                        Event::Status(READY.into())
                    });
                }
            }
            (MANAGER, "PrepareForSleep") if reader.bus.is_from(&signal, LOGIN1) => {
                let asleep: bool = signal.read1()?;
                if !asleep && failed < ATTEMPTS {
                    // The reader was reset, and fprintd may have been restarted and know nothing about us
                    reader.release();
                    reader = Reader::claim(reader.bus)?;
                    say(Event::Status(READY.into()));
                }
            }
            _ => {}
        }
    }
}

const READY: &str = "Password or fingerprint";

#[derive(Debug, PartialEq, Eq)]
enum Scan {
    Match,
    NoMatch,
    Retry(&'static str),
    Broken,
}

impl From<&str> for Scan {
    fn from(result: &str) -> Self {
        match result {
            "verify-match" => Self::Match,
            "verify-no-match" => Self::NoMatch,
            "verify-retry-scan" => Self::Retry("Try again"),
            "verify-swipe-too-short" => Self::Retry("Swipe too short, try again"),
            "verify-finger-not-centered" => Self::Retry("Center the finger and try again"),
            "verify-remove-and-retry" => Self::Retry("Lift the finger and try again"),
            _ => Self::Broken,
        }
    }
}

struct Reader {
    bus: Bus,
    path: Path<'static>,
    /// Who scans, while it does
    scans: Option<String>,
}

impl Reader {
    fn claim(mut bus: Bus) -> Result<Self> {
        let reply = bus.call(
            FPRINT,
            "/net/reactivated/Fprint/Manager",
            "net.reactivated.Fprint.Manager",
            "GetDefaultDevice",
            (),
        )?;
        let mut reader = Self {
            bus,
            path: reply.read1::<Path>()?.into_static(),
            scans: None,
        };
        // The last lock screen may hold it for a moment longer
        let mut attempts = 0;
        // An empty name is the caller's own
        while let Err(error) = reader.call("Claim", ("",)) {
            attempts += 1;
            let in_use = error.name().is_some_and(|n| n.ends_with(".AlreadyInUse"));
            if attempts == 10 || !in_use {
                return Err(error);
            }
            std::thread::sleep(Duration::from_millis(300));
        }
        reader.scan()?;
        Ok(reader)
    }

    fn call(&mut self, method: &str, arguments: impl AppendAll) -> Result<Message> {
        self.bus.call(FPRINT, &self.path, DEVICE, method, arguments)
    }

    fn scan(&mut self) -> Result<()> {
        self.scans = None;
        let started = self.call("VerifyStart", ("any",))?;
        self.scans = started.sender().map(|sender| sender.to_string());
        // The bus keeps the order: what came before the answer is about another scan
        if let Some(scans) = &self.scans {
            self.bus.forget_signals_from(scans);
        }
        Ok(())
    }

    /// Everybody gets the signals of all scans. One of another user, on another reader or right before this scan,
    /// must not unlock the screen of this one.
    fn is_from_scan(&self, signal: &Message) -> bool {
        self.scans.is_some()
            && signal.sender().as_deref() == self.scans.as_deref()
            && signal.path().is_some_and(|path| path == self.path)
    }

    fn stop(&mut self) {
        self.scans = None;
        if let Err(error) = self.call("VerifyStop", ()) {
            tracing::info!("fingerprint: {error}");
        }
    }

    fn release(&mut self) {
        self.scans = None;
        if let Err(error) = self.call("Release", ()) {
            tracing::info!("fingerprint: {error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_match_matches() {
        assert_eq!(Scan::from("verify-match"), Scan::Match);
        for result in [
            "",
            "verify-no-match",
            "verify-matched",
            "verify-unknown-error",
            "verify-disconnected",
            "match",
        ] {
            assert_ne!(Scan::from(result), Scan::Match, "{result}");
        }
    }
}
