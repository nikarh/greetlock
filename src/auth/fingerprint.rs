//! The fingerprint reader, through fprintd, for the user who locked the screen.
//!
//! It runs on a thread of its own: starting fprintd takes about half a second, and stopping a scan may wait until the
//! finger is off the reader. When the process ends, fprintd notices and lets go of the reader.

use std::collections::HashMap;
use std::time::Duration;

use futures_lite::StreamExt;
use futures_lite::future::or;
use zbus::{Connection, Message, MessageStream, OwnedObjectPath, Variant};

use crate::login1::{Result, connect, is_from, signals};
use crate::sys::Mailbox;

const FPRINT: &str = "net.reactivated.Fprint";
const DEVICE: &str = "net.reactivated.Fprint.Device";
const LOGIN1: &str = "org.freedesktop.login1";
/// Of scans that don't match. After them only the password is left
const ATTEMPTS: u32 = 4;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// What to tell the user about the reader. Empty: nothing
    Status(String),
    Failure(String),
    Match,
}

pub fn start<M: Send + 'static>(mailbox: Mailbox<M>, message: fn(Event) -> M) {
    std::thread::spawn(move || {
        let say = |event| mailbox.send(message(event));
        if let Err(error) = zbus::block_on(run(&say)) {
            tracing::warn!("fingerprint: {error}");
            say(Event::Status(String::new()));
        }
    });
}

enum Incoming {
    Status(Message),
    Properties(Message),
    Sleep(Message),
}

struct Signals {
    status: MessageStream,
    properties: MessageStream,
    sleep: MessageStream,
}

impl Signals {
    async fn next(&mut self) -> Result<Incoming> {
        async fn from(
            stream: &mut MessageStream,
            kind: fn(Message) -> Incoming,
        ) -> Result<Incoming> {
            match stream.next().await {
                Some(message) => message.map(kind),
                None => Err(zbus::Error::Failure(
                    "the connection to D-Bus is gone".into(),
                )),
            }
        }
        or(
            from(&mut self.sleep, Incoming::Sleep),
            or(
                from(&mut self.status, Incoming::Status),
                from(&mut self.properties, Incoming::Properties),
            ),
        )
        .await
    }
}

async fn run(say: &dyn Fn(Event)) -> Result<()> {
    let connection = connect().await?;
    let mut signals = Signals {
        status: signals(&connection, FPRINT, DEVICE, "VerifyStatus").await?,
        properties: signals(
            &connection,
            FPRINT,
            "org.freedesktop.DBus.Properties",
            "PropertiesChanged",
        )
        .await?,
        sleep: signals(
            &connection,
            LOGIN1,
            "org.freedesktop.login1.Manager",
            "PrepareForSleep",
        )
        .await?,
    };
    let mut reader = Reader::claim(&connection).await?;
    let mut failed = 0;
    say(Event::Status(READY.into()));

    loop {
        match signals.next().await? {
            Incoming::Status(message) if failed < ATTEMPTS && reader.is_from_scan(&message) => {
                let (result, done): (String, bool) = message.body().deserialize()?;
                tracing::info!("fingerprint: {result}");
                match Scan::from(result.as_str()) {
                    Scan::Match => {
                        say(Event::Match);
                        return Ok(());
                    }
                    Scan::Retry(hint) => say(Event::Status(hint.into())),
                    Scan::NoMatch => {
                        failed += 1;
                        reader.stop().await;
                        if failed == ATTEMPTS {
                            say(Event::Failure(
                                "Too many fingerprints, use the password".into(),
                            ));
                            say(Event::Status(String::new()));
                        } else {
                            say(Event::Failure("Fingerprint not recognized".into()));
                            // Otherwise the same touch counts again
                            std::thread::sleep(Duration::from_millis(250));
                            reader.scan().await?;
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
            Incoming::Properties(message) if failed < ATTEMPTS && reader.is_from_scan(&message) => {
                let body = message.body();
                let (_, changed, _): (String, HashMap<String, Variant>, Vec<String>) =
                    body.deserialize()?;
                if let Some(Variant::Bool(present)) = changed.get("finger-present") {
                    say(Event::Status(
                        if *present {
                            "Reading fingerprint…"
                        } else {
                            READY
                        }
                        .into(),
                    ));
                }
            }
            Incoming::Sleep(message) if is_from(&connection, &message, LOGIN1).await => {
                let asleep: bool = message.body().deserialize()?;
                if !asleep && failed < ATTEMPTS {
                    // The reader was reset, and fprintd may have been restarted and know nothing about us
                    reader.release().await;
                    reader = Reader::claim(&connection).await?;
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
    connection: Connection,
    path: OwnedObjectPath,
    /// The answer to the start of the scan
    started: Option<Message>,
}

impl Reader {
    async fn claim(connection: &Connection) -> Result<Self> {
        let reply = connection
            .call_method(
                Some(FPRINT),
                "/net/reactivated/Fprint/Manager",
                Some("net.reactivated.Fprint.Manager"),
                "GetDefaultDevice",
                &(),
            )
            .await?;
        let mut reader = Self {
            connection: connection.clone(),
            path: reply.body().deserialize()?,
            started: None,
        };
        // The last lock screen may hold it for a moment longer
        let mut attempts = 0;
        // An empty name is the caller's own
        while let Err(error) = reader.call("Claim", &"").await {
            attempts += 1;
            if attempts == 10 || !error.to_string().contains("AlreadyInUse") {
                return Err(error);
            }
            std::thread::sleep(Duration::from_millis(300));
        }
        reader.scan().await?;
        Ok(reader)
    }

    async fn call<B: serde::Serialize + zbus::DynamicType>(
        &self,
        method: &str,
        body: &B,
    ) -> Result<Message> {
        self.connection
            .call_method(Some(FPRINT), &self.path, Some(DEVICE), method, body)
            .await
    }

    async fn scan(&mut self) -> Result<()> {
        self.started = None;
        self.started = Some(self.call("VerifyStart", &"any").await?);
        Ok(())
    }

    /// Everybody gets the signals of all scans. One of another user, on another reader or right before this scan,
    /// must not unlock the screen of this one.
    fn is_from_scan(&self, signal: &Message) -> bool {
        self.started.as_ref().is_some_and(|started| {
            let (signal_header, header) = (signal.header(), started.header());
            header.sender().is_some()
                && signal_header.sender() == header.sender()
                && signal_header.path().map(zbus::ObjectPath::as_str) == Some(self.path.as_str())
                // The bus keeps the order
                && signal.recv_position() > started.recv_position()
        })
    }

    async fn stop(&mut self) {
        self.started = None;
        if let Err(error) = self.call("VerifyStop", &()).await {
            tracing::info!("fingerprint: {error}");
        }
    }

    async fn release(&mut self) {
        self.started = None;
        if let Err(error) = self.call("Release", &()).await {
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
