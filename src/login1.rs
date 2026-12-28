//! logind: which users have a session on this machine, and showing it. Changing to another user from the lock screen
//! always leaves this session locked, and their password is only ever typed into a program that runs as them or into
//! the login screen, never into one of this user.

use std::cell::{Cell, RefCell};
use std::fs::File;
use std::io;
use std::os::fd::{AsFd, AsRawFd};
use std::os::unix::fs::MetadataExt;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use greetlock_bus::Path;
use greetlock_bus::arg::{OwnedFd, PropMap, Variant, prop_cast};
use greetlock_bus::{Bus, Error, Result};
use rustix::event::{PollFd, PollFlags, Timespec};

const SERVICE: &str = "org.freedesktop.login1";
const MANAGER_PATH: &str = "/org/freedesktop/login1";
const MANAGER: &str = "org.freedesktop.login1.Manager";
const SESSION: &str = "org.freedesktop.login1.Session";
const SEAT: &str = "org.freedesktop.login1.Seat";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
/// The session of the caller, or for a service of the user the one on the screen
const OWN_SESSION: &str = "/org/freedesktop/login1/session/auto";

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

fn sessions(bus: &mut Bus) -> Result<Vec<Session>> {
    let reply = bus.call(SERVICE, MANAGER_PATH, MANAGER, "ListSessions", ())?;
    let list: Vec<(String, u32, String, String, Path)> = reply.read1()?;
    let mut sessions = Vec::new();
    for (id, _, user, seat, path) in list {
        if seat.is_empty() {
            continue;
        }
        // It may have ended since the list was made
        let Ok(reply) = bus.call(SERVICE, &path, PROPERTIES, "GetAll", (SESSION,)) else {
            continue;
        };
        let properties: PropMap = reply.read1()?;
        let text = |name: &str| {
            let text = prop_cast::<String>(&properties, name);
            text.cloned().unwrap_or_default()
        };
        sessions.push(Session {
            id,
            user,
            seat,
            kind: text("Type"),
            class: text("Class"),
            state: text("State"),
            locked: prop_cast(&properties, "LockedHint") == Some(&true),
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

fn activate(bus: &mut Bus, id: &str) -> Result<()> {
    bus.call(SERVICE, MANAGER_PATH, MANAGER, "ActivateSession", (id,))?;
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
    let look = || {
        let sessions = sessions(&mut Bus::connect()?)?;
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
    look().unwrap_or_else(|error| {
        tracing::warn!("logind: {error}");
        Presence::No
    })
}

/// From the login screen: shows the session of a user. An unlocked one only for who gave the password.
pub fn show_session(user: &str, authenticated: bool) -> Result<bool> {
    let mut bus = Bus::connect()?;
    let seat = seat();
    let sessions = sessions(&mut bus)?;
    let mut own = sessions.iter().filter(|s| s.is_desktop_of(user, &seat));
    let Some(session) = own.find(|s| s.locked || authenticated) else {
        return Ok(false);
    };
    activate(&mut bus, &session.id)?;
    wait_for_switch(&mut bus, &session.id);
    Ok(true)
}

/// From the login screen, back to the session it was called from, without a password. It was locked then, but its user
/// may have come back in the meantime.
pub fn show_locked_session(id: &str) -> Result<()> {
    let mut bus = Bus::connect()?;
    if !sessions(&mut bus)?.iter().any(|s| s.id == id && s.locked) {
        let message = format!("session {id} isn't locked");
        return Err(Error::new_failed(&message));
    }
    activate(&mut bus, id)?;
    wait_for_switch(&mut bus, id);
    Ok(())
}

/// logind has agreed to the switch, so one that takes long is no error: it most likely still comes.
fn wait_for_switch(bus: &mut Bus, id: &str) {
    if let Err(error) = wait_until(bus, id, Duration::from_secs(10), true) {
        tracing::warn!("the switch takes long: {error}");
    }
}

/// Whether logind was told that this session is locked.
pub fn is_session_locked(id: &str) -> Result<bool> {
    let sessions = sessions(&mut Bus::connect()?)?;
    Ok(sessions.iter().any(|s| s.id == id && s.locked))
}

/// Until another terminal than the one of this session is on the screen, and logind knows that and has taken the devices
/// from it.
pub fn wait_until_away(id: &str, patience: Duration) -> Result<()> {
    wait_until(&mut Bus::connect()?, id, patience, false)
}

/// Until a session is on the screen, or not any more. `ActivateSession` returns before that.
fn wait_until(bus: &mut Bus, id: &str, patience: Duration, active: bool) -> Result<()> {
    let deadline = Instant::now() + patience;
    let reply = bus.call(SERVICE, MANAGER_PATH, MANAGER, "GetSession", (id,))?;
    let path: Path = reply.read1()?;
    loop {
        let reply = bus.call(SERVICE, &path, PROPERTIES, "Get", (SESSION, "Active"))?;
        let Variant(is_active): Variant<bool> = reply.read1()?;
        if is_active == active {
            return Ok(());
        }
        if Instant::now() > deadline {
            let message = format!("session {id} doesn't come to the screen, or doesn't leave it");
            return Err(Error::new_failed(&message));
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Until there is a login screen, or the process that should start it is gone.
pub fn wait_for_greeter(starter: &impl AsFd, patience: Duration) -> Result<()> {
    let failed = |error: &dyn std::fmt::Display| Error::new_failed(&error.to_string());
    let deadline = Instant::now() + patience;
    let mut bus = Bus::connect()?;
    bus.subscribe(SERVICE, MANAGER, "SessionNew")?;
    let new = bus.file().map_err(|e| failed(&e))?;
    let seat = seat();
    loop {
        if sessions(&mut bus)?.iter().any(|s| s.is_greeter(&seat)) {
            return Ok(());
        }
        // Some may have come in the meantime
        if bus.try_signal()?.is_some() {
            continue;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        let left = Timespec::try_from(left).unwrap_or_default();
        let mut polls = [
            PollFd::new(&new, PollFlags::IN),
            PollFd::new(starter, PollFlags::IN),
        ];
        match rustix::event::poll(&mut polls, Some(&left)) {
            Err(rustix::io::Errno::INTR) => {}
            Err(error) => return Err(failed(&error)),
            Ok(0) => return Err(failed(&"there is no login screen yet")),
            Ok(_) if !polls[1].revents().is_empty() => return Ok(()),
            Ok(_) => {}
        }
    }
}

/// Whether another login screen may be started from this session: it is the one on the screen of its seat, and there is
/// no login screen that waits already. Otherwise anybody could fill all virtual terminals with them.
pub fn may_open_greeter(from: &str) -> Result<bool> {
    Ok(may_open(&sessions(&mut Bus::connect()?)?, from))
}

fn may_open(sessions: &[Session], from: &str) -> bool {
    let from = sessions
        .iter()
        .find(|s| s.id == from && s.state == "active");
    from.is_some_and(|from| !sessions.iter().any(|s| s.is_greeter(&from.seat)))
}

/// Whether the last lock screen of this session ended without unlocking it.
pub fn is_locked() -> bool {
    let ask = || {
        let hint = (SESSION, "LockedHint");
        let reply = Bus::connect()?.call(SERVICE, OWN_SESSION, PROPERTIES, "Get", hint)?;
        let Variant(locked): Variant<bool> = reply.read1()?;
        Result::Ok(locked)
    };
    ask().unwrap_or_else(|error| {
        tracing::warn!("can't tell whether the screen is locked: {error}");
        false
    })
}

/// From the lock screen: shows the locked session of another user, or a login screen for them.
pub fn switch_to(user: &str) -> Result<()> {
    let mut bus = Bus::connect()?;
    let seat = seat();
    let sessions = sessions(&mut bus)?;
    // An unlocked one is behind the login screen, which shows it to who knows the password
    if let Some(session) = sessions
        .iter()
        .find(|s| s.is_desktop_of(user, &seat) && s.locked)
    {
        return activate(&mut bus, &session.id);
    }
    // One that waits already, so that there is never more than one of them
    if let Some(greeter) = sessions.iter().find(|s| s.is_greeter(&seat)) {
        return activate(&mut bus, &greeter.id);
    }
    let own = bus.call(SERVICE, OWN_SESSION, PROPERTIES, "Get", (SESSION, "Id"))?;
    let Variant(own): Variant<String> = own.read1()?;
    let instance = escape(&format!("{own}:{user}"));
    // Allowed by polkit for who sits in front of the machine, see dist/polkit.rules
    bus.call(
        "org.freedesktop.systemd1",
        "/org/freedesktop/systemd1",
        "org.freedesktop.systemd1.Manager",
        "StartUnit",
        (format!("greetlock-greeter@{instance}.service"), "replace"),
    )?;
    Ok(())
}

/// systemd's escaping of the name of an instance.
pub fn escape(text: &str) -> String {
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
pub fn set_locked(locked: bool) -> Result<()> {
    Bus::connect()?.call(SERVICE, OWN_SESSION, SESSION, "SetLockedHint", (locked,))?;
    Ok(())
}

/// Calls `lock` whenever logind wants this session to lock, as with `loginctl lock-session`. Only returns when that
/// doesn't work any more.
///
/// There is no counterpart for unlocking: any program of the user can ask logind for that.
pub fn watch_lock_requests(lock: impl Fn()) -> Result<()> {
    let mut bus = Bus::connect()?;
    let reply = bus.call(SERVICE, MANAGER_PATH, MANAGER, "GetSession", ("auto",))?;
    let own: Path = reply.read1()?;
    bus.subscribe(SERVICE, SESSION, "Lock")?;
    loop {
        let Some(signal) = bus.next_signal(None)? else {
            continue;
        };
        let wanted = |s: &greetlock_bus::Message| {
            s.interface().is_some_and(|i| &*i == SESSION)
                && s.member().is_some_and(|m| &*m == "Lock")
                && s.path().is_some_and(|p| p == own)
        };
        if wanted(&signal) {
            lock();
        }
    }
}

/// Says whether another session is on the displays, and whenever that changes. Only returns when that doesn't work any
/// more.
pub fn watch_turns(away: impl Fn(bool)) -> Result<()> {
    const ACTIVE: &str = "Active";
    let mut bus = Bus::connect()?;
    let reply = bus.call(SERVICE, MANAGER_PATH, MANAGER, "GetSession", ("auto",))?;
    let own: Path = reply.read1()?;
    bus.subscribe(SERVICE, PROPERTIES, "PropertiesChanged")?;
    let reply = bus.call(SERVICE, &own, PROPERTIES, "Get", (SESSION, ACTIVE))?;
    let Variant(active): Variant<bool> = reply.read1()?;
    away(!active);
    loop {
        let Some(signal) = bus.next_signal(None)? else {
            continue;
        };
        if !bus.is_from(&signal, SERVICE) || signal.path().is_none_or(|path| path != own) {
            continue;
        }
        let (_, changed): (String, PropMap) = signal.read2()?;
        if let Some(active) = prop_cast::<bool>(&changed, ACTIVE) {
            away(!active);
        }
    }
}

/// Until `Held`, and again after `Soon` and `Unknown`, the machine may sleep without waiting for anybody.
pub enum Sleep {
    /// From now on it waits, until `Soon` was answered. Once this is dropped logind is asked whether it can hibernate,
    /// which the kernel denies while anybody has memory that can't get into the picture of it
    Held(mpsc::Sender<()>),
    /// Whether the machine can hibernate
    CanHibernate(bool),
    /// It sleeps once this is dropped, or after a few seconds. Without one it doesn't wait
    Soon(Option<OwnedFd>),
    Over,
    /// The connection is lost
    Unknown,
}

const PAUSE: Duration = Duration::from_millis(250);
const LONGEST_PAUSE: Duration = Duration::from_mins(1);

/// Connects again when that is lost.
pub fn watch_sleep(say: impl Fn(Sleep)) {
    let (mut pause, mut told) = (PAUSE, false);
    loop {
        let known = Cell::new(false);
        let watched = follow_sleep(|sleep| {
            known.set(true);
            say(sleep);
        });
        if known.get() {
            say(Sleep::Unknown);
            (pause, told) = (PAUSE, false);
        }
        if let Err(error) = watched
            && !told
        {
            tracing::warn!("can't tell when the machine sleeps, trying again: {error}");
            told = true;
        }
        std::thread::sleep(pause);
        pause = (pause * 2).min(LONGEST_PAUSE);
    }
}

/// Only returns when it doesn't work any more.
///
/// logind refuses to hibernate if the kernel can't at that moment, without telling anybody that it was asked to.
fn follow_sleep(say: impl Fn(Sleep)) -> Result<()> {
    let mut bus = Bus::connect()?;
    bus.subscribe(SERVICE, MANAGER, "PrepareForSleep")?;
    loop {
        let delay = inhibit_or_sleep(&mut bus)?;
        if delay.is_some() {
            let (asked, answered) = mpsc::channel();
            say(Sleep::Held(asked));
            // Nobody sends anything
            let _ = answered.recv();
            let reply = bus.call(SERVICE, MANAGER_PATH, MANAGER, "CanHibernate", ())?;
            say(Sleep::CanHibernate(reply.read1::<&str>()? != "na"));
            wait_for_sleep(&mut bus, true, None)?;
        }
        say(Sleep::Soon(delay));
        wait_for_sleep(&mut bus, false, None)?;
        say(Sleep::Over);
    }
}

/// logind only has so many of them for everybody, so it may take some time to get one. None: the machine sleeps before
/// that.
fn inhibit_or_sleep(bus: &mut Bus) -> Result<Option<OwnedFd>> {
    let mut pause = PAUSE;
    loop {
        let reasons = ("sleep", "greetlock", "Forget what was typed", "delay");
        // The answer has the file too, and the machine sleeps once nobody has it any more
        let inhibited = bus.call(SERVICE, MANAGER_PATH, MANAGER, "Inhibit", reasons);
        match inhibited.and_then(|reply| Ok(reply.read1()?)) {
            Ok(delay) => return Ok(Some(delay)),
            Err(error) if pause == PAUSE => {
                tracing::warn!("the machine won't wait for this before it sleeps: {error}");
            }
            Err(_) => {}
        }
        if wait_for_sleep(bus, true, Some(Instant::now() + pause))? {
            return Ok(None);
        }
        pause = (pause * 2).min(LONGEST_PAUSE);
    }
}

/// False: not until then.
fn wait_for_sleep(bus: &mut Bus, starts: bool, until: Option<Instant>) -> Result<bool> {
    while let Some(signal) = bus.next_signal(until)? {
        if signal.read1::<bool>().is_ok_and(|s| s == starts) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The kernel's number for graphics cards.
const CARDS: u32 = 226;

/// The displays, keyboards and mice of the seat, for a session that draws on it by itself. logind opens them and takes
/// them away while another session is on the screen.
pub struct Seat {
    bus: RefCell<Bus>,
    session: String,
}

/// What logind does with a device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Turn {
    /// Another session is on the screen from now on
    Away,
    Back,
}

impl Seat {
    /// Only one program can have it.
    pub fn take() -> Result<Self> {
        let mut bus = Bus::connect()?;
        let session = match std::env::var("XDG_SESSION_ID") {
            Ok(id) if !id.is_empty() => id,
            _ => "auto".into(),
        };
        let reply = bus.call(SERVICE, MANAGER_PATH, MANAGER, "GetSession", (session,))?;
        let session: Path = reply.read1()?;
        for signal in ["PauseDevice", "ResumeDevice"] {
            bus.subscribe(SERVICE, SESSION, signal)?;
        }
        bus.call(SERVICE, &session, SESSION, "TakeControl", (false,))?;
        Ok(Self {
            bus: RefCell::new(bus),
            session: session.to_string(),
        })
    }

    pub fn name() -> String {
        seat()
    }

    /// To wait for `next`.
    pub fn file(&self) -> io::Result<std::os::fd::OwnedFd> {
        self.bus.borrow_mut().file()
    }

    pub fn open(&self, path: &std::path::Path) -> io::Result<File> {
        let (major, minor) = number(std::fs::metadata(path)?.rdev());
        let mut bus = self.bus.borrow_mut();
        let reply = bus.call(
            SERVICE,
            &self.session,
            SESSION,
            "TakeDevice",
            (major, minor),
        );
        let file: OwnedFd = reply
            .and_then(|reply| Ok(reply.read1()?))
            .map_err(io::Error::other)?;
        Ok(greetlock_os::files::duplicate(file.as_raw_fd())?.into())
    }

    /// It can be opened again after that.
    pub fn close(&self, file: &File) -> io::Result<()> {
        let device = number(file.metadata()?.rdev());
        let mut bus = self.bus.borrow_mut();
        let released = bus.call(SERVICE, &self.session, SESSION, "ReleaseDevice", device);
        released.map(|_| ()).map_err(io::Error::other)
    }

    /// Everything until now. The displays stand for the other devices: they go and come together.
    pub fn next(&self) -> Result<Option<Turn>> {
        let mut bus = self.bus.borrow_mut();
        let mut last = None;
        while let Some(signal) = bus.try_signal()? {
            if signal.path().is_none_or(|path| *path != *self.session) {
                continue;
            }
            match signal.member().as_deref() {
                Some("PauseDevice") => {
                    let (major, minor, how): (u32, u32, String) = signal.read3()?;
                    if how == "pause" {
                        let device = (major, minor);
                        bus.call(
                            SERVICE,
                            &self.session,
                            SESSION,
                            "PauseDeviceComplete",
                            device,
                        )?;
                    }
                    if major == CARDS && how != "gone" {
                        last = Some(Turn::Away);
                    }
                }
                Some("ResumeDevice") => {
                    let (major, _, _): (u32, u32, OwnedFd) = signal.read3()?;
                    if major == CARDS {
                        last = Some(Turn::Back);
                    }
                }
                _ => {}
            }
        }
        Ok(last)
    }

    /// Shows what is on another virtual terminal.
    pub fn show_terminal(&self, number: u32) -> Result<()> {
        let path = format!("{MANAGER_PATH}/seat/auto");
        let mut bus = self.bus.borrow_mut();
        bus.call(SERVICE, &path, SEAT, "SwitchTo", (number,))?;
        Ok(())
    }
}

fn number(device: u64) -> (u32, u32) {
    (rustix::fs::major(device), rustix::fs::minor(device))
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
    Bus::connect()?.call(SERVICE, MANAGER_PATH, MANAGER, method, (false,))?;
    Ok(())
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
