//! logind: which users have a session on this machine, and showing it. Changing to another user from the lock screen
//! always leaves this session locked, and their password is only ever typed into a program that runs as them or into
//! the login screen, never into one of this user.

use std::collections::HashMap;
use std::time::Duration;

use futures_lite::StreamExt;
use zbus::{Connection, MatchRule, MessageStream, OwnedObjectPath, OwnedVariant, Variant};

const SERVICE: &str = "org.freedesktop.login1";
const MANAGER_PATH: &str = "/org/freedesktop/login1";
const MANAGER: &str = "org.freedesktop.login1.Manager";
const SESSION: &str = "org.freedesktop.login1.Session";
/// The session of the caller, or for a service of the user the one on the screen
const OWN_SESSION: &str = "/org/freedesktop/login1/session/auto";

pub type Result<T> = std::result::Result<T, zbus::Error>;

pub async fn connect() -> Result<Connection> {
    zbus::connection::Builder::system()
        .method_timeout(Duration::from_secs(5))
        .build()
        .await
}

/// Any program can send signals. Only the owner of the service's name counts.
pub async fn is_from(connection: &Connection, message: &zbus::Message, service: &str) -> bool {
    let owner = async {
        let reply = connection
            .call_method(
                Some("org.freedesktop.DBus"),
                "/org/freedesktop/DBus",
                Some("org.freedesktop.DBus"),
                "GetNameOwner",
                &service,
            )
            .await?;
        reply.body().deserialize::<String>()
    };
    match (message.header().sender(), owner.await) {
        (Some(sender), Ok(owner)) => sender.as_str() == owner,
        _ => false,
    }
}

pub async fn signals(
    connection: &Connection,
    service: &str,
    interface: &str,
    member: &str,
) -> Result<MessageStream> {
    let rule = MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .sender(service)
        .interface(interface)
        .member(member)
        .build()?;
    MessageStream::for_match_rule(rule, connection, None).await
}

async fn property(
    connection: &Connection,
    path: &str,
    interface: &str,
    name: &str,
) -> Result<OwnedVariant> {
    let reply = connection
        .call_method(
            Some(SERVICE),
            path,
            Some("org.freedesktop.DBus.Properties"),
            "Get",
            &(interface, name),
        )
        .await?;
    reply.body().deserialize()
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Session {
    id: String,
    user: String,
    seat: String,
    kind: String,
    class: String,
    state: String,
    locked: bool,
}

impl Session {
    fn is_greeter(&self, seat: &str) -> bool {
        self.class == "greeter" && self.seat == seat && self.state != "closing"
    }

    fn is_desktop_of(&self, user: &str, seat: &str) -> bool {
        self.user == user
            && self.seat == seat
            && self.state != "closing"
            && self.class.starts_with("user")
            && matches!(self.kind.as_str(), "wayland" | "x11" | "mir")
    }
}

async fn sessions(connection: &Connection) -> Result<Vec<Session>> {
    let reply = connection
        .call_method(
            Some(SERVICE),
            MANAGER_PATH,
            Some(MANAGER),
            "ListSessions",
            &(),
        )
        .await?;
    let list: Vec<(String, u32, String, String, OwnedObjectPath)> = reply.body().deserialize()?;
    let mut sessions = Vec::new();
    for (id, _, user, seat, path) in list {
        if seat.is_empty() {
            continue;
        }
        let reply = connection
            .call_method(
                Some(SERVICE),
                &path,
                Some("org.freedesktop.DBus.Properties"),
                "GetAll",
                &SESSION,
            )
            .await;
        // It may have ended since the list was made
        let Ok(reply) = reply else { continue };
        let body = reply.body();
        let properties: HashMap<String, Variant> = body.deserialize()?;
        let text = |name: &str| match properties.get(name) {
            Some(Variant::Str(text)) => text.to_string(),
            _ => String::new(),
        };
        sessions.push(Session {
            id,
            user,
            seat,
            kind: text("Type"),
            class: text("Class"),
            state: text("State"),
            locked: matches!(properties.get("LockedHint"), Some(Variant::Bool(true))),
        });
    }
    Ok(sessions)
}

fn seat() -> String {
    std::env::var("XDG_SEAT")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "seat0".into())
}

async fn activate(connection: &Connection, id: &str) -> Result<()> {
    connection
        .call_method(
            Some(SERVICE),
            MANAGER_PATH,
            Some(MANAGER),
            "ActivateSession",
            &id,
        )
        .await?;
    Ok(())
}

/// Whether a user is logged in here with a desktop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Presence {
    No,
    /// With one that says it is locked
    Locked,
    Unlocked,
}

pub fn presence(user: &str) -> Presence {
    let look = async {
        let sessions = sessions(&connect().await?).await?;
        let seat = seat();
        let own: Vec<_> = sessions
            .iter()
            .filter(|s| s.is_desktop_of(user, &seat))
            .collect();
        Result::Ok(match own.as_slice() {
            [] => Presence::No,
            own if own.iter().any(|s| s.locked) => Presence::Locked,
            _ => Presence::Unlocked,
        })
    };
    zbus::block_on(look).unwrap_or_else(|error| {
        tracing::warn!("logind: {error}");
        Presence::No
    })
}

/// From the login screen: shows the session of a user. An unlocked one only for who gave the password.
pub fn show_session(user: &str, authenticated: bool) -> Result<bool> {
    zbus::block_on(async {
        let connection = connect().await?;
        let seat = seat();
        let sessions = sessions(&connection).await?;
        let mut own = sessions.iter().filter(|s| s.is_desktop_of(user, &seat));
        let Some(session) = own.find(|s| s.locked || authenticated) else {
            return Ok(false);
        };
        activate(&connection, &session.id).await?;
        Ok(true)
    })
}

/// From the login screen, back to the session it was called from, without a password. It was locked then, but its user
/// may have come back in the meantime.
pub fn show_locked_session(id: &str) -> Result<()> {
    zbus::block_on(async {
        let connection = connect().await?;
        let sessions = sessions(&connection).await?;
        if !sessions.iter().any(|s| s.id == id && s.locked) {
            return Err(zbus::Error::Failure(format!("session {id} isn't locked")));
        }
        activate(&connection, id).await
    })
}

/// Whether another login screen may be started from this session: it is the one on the screen of its seat, and there is
/// no login screen that waits already. Otherwise anybody could fill all virtual terminals with them.
pub fn may_open_greeter(from: &str) -> Result<bool> {
    zbus::block_on(async {
        let sessions = sessions(&connect().await?).await?;
        Ok(may_open(&sessions, from))
    })
}

fn may_open(sessions: &[Session], from: &str) -> bool {
    let from = sessions
        .iter()
        .find(|s| s.id == from && s.state == "active");
    from.is_some_and(|from| !sessions.iter().any(|s| s.is_greeter(&from.seat)))
}

/// From the lock screen: shows the locked session of another user, or a login screen for them.
pub fn switch_to(user: &str) -> Result<()> {
    zbus::block_on(async {
        let connection = connect().await?;
        let seat = seat();
        let sessions = sessions(&connection).await?;
        // An unlocked one is behind the login screen, which shows it to who knows the password
        if let Some(session) = sessions
            .iter()
            .find(|s| s.is_desktop_of(user, &seat) && s.locked)
        {
            return activate(&connection, &session.id).await;
        }
        // One that waits already, so that there is never more than one of them
        if let Some(greeter) = sessions.iter().find(|s| s.is_greeter(&seat)) {
            return activate(&connection, &greeter.id).await;
        }
        let own = property(&connection, OWN_SESSION, SESSION, "Id").await?;
        let own = String::try_from(own)?;
        // Allowed by polkit for who sits in front of the machine, see dist/polkit.rules
        connection
            .call_method(
                Some("org.freedesktop.systemd1"),
                "/org/freedesktop/systemd1",
                Some("org.freedesktop.systemd1.Manager"),
                "StartUnit",
                &(
                    format!(
                        "greetlock-greeter@{}.service",
                        escape(&format!("{own}:{user}"))
                    ),
                    "replace",
                ),
            )
            .await?;
        Ok(())
    })
}

/// systemd's escaping of the name of an instance.
fn escape(text: &str) -> String {
    use std::fmt::Write;
    let mut escaped = String::new();
    for (i, byte) in text.bytes().enumerate() {
        match byte {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b':' | b'_' => escaped.push(char::from(byte)),
            b'.' if i > 0 => escaped.push('.'),
            b'/' => escaped.push('-'),
            _ => {
                let _ = write!(escaped, "\\x{byte:02x}");
            }
        }
    }
    escaped
}

/// Tells logind, and through it others, whether this session is locked.
pub fn set_locked(locked: bool) {
    let set = async {
        connect()
            .await?
            .call_method(
                Some(SERVICE),
                OWN_SESSION,
                Some(SESSION),
                "SetLockedHint",
                &locked,
            )
            .await
    };
    if let Err(error) = zbus::block_on(set) {
        tracing::warn!(
            "can't tell logind that the session is {}locked: {error}",
            if locked { "" } else { "un" }
        );
    }
}

/// Calls `lock` whenever logind wants this session to lock, as with `loginctl lock-session`. Only returns when that
/// doesn't work any more.
///
/// There is no counterpart for unlocking: any program of the user can ask logind for that.
pub fn watch_lock_requests(lock: impl Fn()) -> Result<()> {
    zbus::block_on(async {
        let connection = connect().await?;
        let reply = connection
            .call_method(
                Some(SERVICE),
                MANAGER_PATH,
                Some(MANAGER),
                "GetSession",
                &"auto",
            )
            .await?;
        let own: OwnedObjectPath = reply.body().deserialize()?;
        let mut requests = signals(&connection, SERVICE, SESSION, "Lock").await?;
        while let Some(request) = requests.next().await {
            let request = request?;
            if request
                .header()
                .path()
                .is_some_and(|path| path.as_str() == own.as_str())
                && is_from(&connection, &request, SERVICE).await
            {
                lock();
            }
        }
        Err(zbus::Error::Failure(
            "the connection to D-Bus is gone".into(),
        ))
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Power {
    Suspend,
    Reboot,
    Off,
}

pub fn power(power: Power) -> Result<()> {
    let method = match power {
        Power::Suspend => "Suspend",
        Power::Reboot => "Reboot",
        Power::Off => "PowerOff",
    };
    zbus::block_on(async {
        connect()
            .await?
            .call_method(Some(SERVICE), MANAGER_PATH, Some(MANAGER), method, &false)
            .await?;
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_like_systemd() {
        assert_eq!(escape("4:alice"), "4:alice");
        assert_eq!(escape("c1:a.b-c"), "c1:a.b\\x2dc");
        assert_eq!(escape(".ü"), "\\x2e\\xc3\\xbc");
    }

    #[test]
    fn login_screens_only_from_the_session_on_the_screen() {
        let session = |id: &str, class: &str, state: &str| Session {
            id: id.into(),
            user: "alice".into(),
            seat: "seat0".into(),
            kind: "wayland".into(),
            class: class.into(),
            state: state.into(),
            locked: false,
        };
        let mut all = vec![
            session("2", "user", "active"),
            session("3", "user", "online"),
            session("4", "greeter", "closing"),
        ];
        assert!(may_open(&all, "2"));
        assert!(!may_open(&all, "3"), "it isn't on the screen");
        assert!(!may_open(&all, "9"), "there is no such session");
        all.push(session("5", "greeter", "online"));
        assert!(!may_open(&all, "2"), "one waits already");
    }

    #[test]
    fn only_desktops_count() {
        let desktop = Session {
            id: "2".into(),
            user: "bob".into(),
            seat: "seat0".into(),
            kind: "wayland".into(),
            class: "user".into(),
            state: "online".into(),
            locked: true,
        };
        assert!(desktop.is_desktop_of("bob", "seat0"));
        assert!(!desktop.is_desktop_of("alice", "seat0"));
        assert!(!desktop.is_desktop_of("bob", "seat1"));
        for other in [
            Session {
                kind: "tty".into(),
                ..desktop.clone()
            },
            Session {
                class: "greeter".into(),
                ..desktop.clone()
            },
            Session {
                state: "closing".into(),
                ..desktop.clone()
            },
        ] {
            assert!(!other.is_desktop_of("bob", "seat0"), "{other:?}");
        }
    }
}
