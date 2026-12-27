//! systemd's own socket, which is there before any bus: every job that it begins and ends, as it happens.

use std::collections::HashMap;
use std::fmt::Write;
use std::io;
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, OwnedFd};
use std::path::Path;
use std::time::{Duration, Instant};

use greetlock_bus::arg::{PropMap, RefArg, Variant};
use greetlock_bus::peer::{Call, News, Peer};
use greetlock_bus::{Message, Path as ObjectPath};
use rustix::event::{PollFd, PollFlags};
use rustix::fs::inotify::{self, CreateFlags, WatchFlags};
use rustix::time::ClockId;

use crate::boot::{Boot, Job, Kind};

const DIRECTORY: &str = "/run/systemd";
const SOCKET: &str = "private";
const SERVICE: &str = "org.freedesktop.systemd1";
const PATH: &str = "/org/freedesktop/systemd1";
const MANAGER: &str = "org.freedesktop.systemd1.Manager";
const UNIT: &str = "org.freedesktop.systemd1.Unit";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
/// What systemd says instead of "for ever"
const FOREVER: u64 = u64::MAX;
/// After the socket appears and before systemd listens there
const RETRY: Duration = Duration::from_millis(50);

/// Names that others have as well, in the order in which they count. The first one is the login screen.
const GOALS: [&str; 2] = [LOGIN, "default.target"];
const LOGIN: &str = "display-manager.service";
/// dist/splash/greetd.service.d belongs to it
const GREETD: &str = "greetd.service";

/// What an answer is about.
enum About {
    Jobs,
    Goal(usize),
    After(String),
    Description(String),
    /// When systemd gives up on it
    Limits(String),
}

/// Something that the record of the boot wants to know.
#[derive(Debug, PartialEq, Eq)]
pub enum Happened {
    /// A job of this unit is over
    Ended { unit: String, needed: bool },
    /// Which jobs there are has changed
    Listed,
    /// No login screen will come, and nobody else takes over
    Hopeless,
    /// systemd changed over to the real system
    StartedOver,
}

pub struct Systemd {
    pub boot: Boot,
    peer: Option<Peer>,
    /// Tells when the socket appears again
    watch: OwnedFd,
    retry: Option<Instant>,
    asked: HashMap<Call, About>,
    goals: [Option<String>; GOALS.len()],
    limits: HashMap<String, Option<Duration>>,
    connected_before: bool,
}

pub fn now() -> Duration {
    let now = rustix::time::clock_gettime(ClockId::Monotonic);
    Duration::try_from(now).unwrap_or_default()
}

impl Systemd {
    pub fn new() -> io::Result<Self> {
        let watch = inotify::init(CreateFlags::CLOEXEC | CreateFlags::NONBLOCK)?;
        inotify::add_watch(&watch, DIRECTORY, WatchFlags::CREATE | WatchFlags::ONLYDIR)?;
        let mut systemd = Self {
            boot: Boot::default(),
            peer: None,
            watch,
            retry: None,
            asked: HashMap::new(),
            goals: [const { None }; GOALS.len()],
            limits: HashMap::new(),
            connected_before: false,
        };
        systemd.connect();
        Ok(systemd)
    }

    fn connect(&mut self) -> bool {
        self.retry = None;
        self.asked.clear();
        let connected =
            Peer::connect(&Path::new(DIRECTORY).join(SOCKET), 0).and_then(|mut peer| {
                for (index, name) in GOALS.iter().enumerate() {
                    let call = peer.call(SERVICE, PATH, MANAGER, "GetUnit", (*name,))?;
                    self.asked.insert(call, About::Goal(index));
                }
                let call = peer.call(SERVICE, PATH, MANAGER, "ListJobs", ())?;
                self.asked.insert(call, About::Jobs);
                Ok(peer)
            });
        match connected {
            Ok(peer) => {
                self.peer = Some(peer);
                std::mem::replace(&mut self.connected_before, true)
            }
            Err(error) => {
                tracing::debug!("systemd isn't there: {error}");
                // Later there is an event
                if error.kind() == io::ErrorKind::ConnectionRefused {
                    self.retry = Some(Instant::now() + RETRY);
                }
                false
            }
        }
    }

    pub fn poll_fds(&self) -> [PollFd<'_>; 2] {
        let mut events = PollFlags::IN;
        if self.peer.as_ref().is_some_and(Peer::is_full) {
            events |= PollFlags::OUT;
        }
        let watch = self.watch.as_fd();
        let peer = self.peer.as_ref().map_or(watch, |peer| peer.as_fd());
        [
            PollFd::from_borrowed_fd(watch, PollFlags::IN),
            PollFd::from_borrowed_fd(peer, events),
        ]
    }

    pub fn next_wake(&self) -> Option<Instant> {
        self.retry
    }

    /// Everything that is new.
    pub fn read(&mut self) -> Vec<Happened> {
        let mut happened = Vec::new();
        let mut buffer = [MaybeUninit::uninit(); 1024];
        let mut changes = inotify::Reader::new(&self.watch, &mut buffer);
        let mut appeared = false;
        while let Ok(change) = changes.next() {
            appeared |= change.file_name().is_some_and(|name| name == c"private");
        }
        if let Some(peer) = &mut self.peer {
            match peer.read() {
                Ok(news) => self.take(news, &mut happened),
                Err(error) => {
                    tracing::debug!("systemd is gone: {error}");
                    self.peer = None;
                    // Nobody hears when it is there again, if that was before this
                    appeared = true;
                }
            }
        }
        let again = appeared || self.retry.is_some_and(|at| at <= Instant::now());
        if self.peer.is_none() && again && self.connect() {
            tracing::info!("systemd started over");
            self.boot.starts_over();
            self.limits.clear();
            self.goals = [const { None }; GOALS.len()];
            happened.push(Happened::StartedOver);
        }
        happened
    }

    fn take(&mut self, news: Vec<News>, happened: &mut Vec<Happened>) {
        let mut look = false;
        for news in news {
            match news {
                News::Signal(signal) => match signal.member().as_deref() {
                    // It doesn't say what kind of job it is, and there are usually many
                    Some("JobNew") => look = true,
                    Some("JobRemoved") => {
                        let Ok((id, _, unit, result)) =
                            signal.read4::<u32, ObjectPath<'_>, String, String>()
                        else {
                            continue;
                        };
                        let needed = self.boot.job_ended(id, &unit, &result);
                        if !["done", "canceled", "skipped", "collected"].contains(&result.as_str())
                        {
                            tracing::info!("{unit}: {result}, needed: {needed}");
                        }
                        let last = self.goals.iter().flatten().next();
                        let hopeless = last == Some(&unit)
                            && ["failed", "timeout", "dependency", "assert"]
                                .contains(&result.as_str());
                        happened.push(Happened::Ended { unit, needed });
                        if hopeless {
                            happened.push(Happened::Hopeless);
                        }
                    }
                    Some("PropertiesChanged") => self.changed(&signal),
                    _ => {}
                },
                News::Answer(call, answer) => {
                    let Some(about) = self.asked.remove(&call) else {
                        continue;
                    };
                    match answer {
                        Ok(answer) => self.answered(about, &answer, happened),
                        // A display manager is no must, and units can be gone again
                        Err(error) => tracing::debug!("systemd says: {error}"),
                    }
                }
            }
        }
        if look {
            self.ask(About::Jobs, PATH, MANAGER, "ListJobs", ());
        }
    }

    fn ask(
        &mut self,
        about: About,
        path: &str,
        interface: &str,
        method: &str,
        arguments: impl greetlock_bus::arg::AppendAll,
    ) {
        let Some(peer) = &mut self.peer else { return };
        // If it fails, reading fails as well
        if let Ok(call) = peer.call(SERVICE, path, interface, method, arguments) {
            self.asked.insert(call, about);
        }
    }

    /// A job began to run.
    fn changed(&mut self, signal: &Message) {
        let path = signal.path();
        let job = path.as_deref().and_then(|path| path.rsplit_once("/job/"));
        let Some(id) = job.and_then(|(_, id)| id.parse().ok()) else {
            return;
        };
        let Ok((_, changed)) = signal.read2::<&str, PropMap>() else {
            return;
        };
        if changed.get("State").and_then(|state| state.0.as_str()) == Some("running") {
            self.boot.job_runs(id, now());
        }
    }

    fn answered(&mut self, about: About, answer: &Message, happened: &mut Vec<Happened>) {
        match about {
            About::Jobs => {
                type Listed<'a> = (u32, String, String, String, ObjectPath<'a>, ObjectPath<'a>);
                let Ok(jobs) = answer.read1::<Vec<Listed<'_>>>() else {
                    return;
                };
                let jobs = jobs.into_iter().map(|(id, unit, kind, state, _, _)| {
                    let kind = match kind.as_str() {
                        "start" | "verify-active" | "restart" => Kind::Start,
                        "stop" => Kind::Stop,
                        _ => Kind::Other,
                    };
                    let running = (state == "running").then_some(Duration::ZERO);
                    (
                        id,
                        Job {
                            unit,
                            kind,
                            running,
                        },
                    )
                });
                let new = self.boot.list_jobs(jobs, now());
                for unit in new {
                    let path = unit_path(&unit);
                    let get = (UNIT, "After");
                    self.ask(About::After(unit.clone()), &path, PROPERTIES, "Get", get);
                    let get = (UNIT, "Description");
                    self.ask(About::Description(unit), &path, PROPERTIES, "Get", get);
                }
                happened.push(Happened::Listed);
            }
            About::Goal(index) => {
                // The path has the name that systemd uses
                let path = answer.read1::<ObjectPath<'_>>();
                let unit = path.ok().and_then(|path| unit_of(&path));
                if let Some(goal) = self.goals.get_mut(index) {
                    *goal = unit;
                }
                self.boot
                    .set_goals(self.goals.iter().flatten().cloned().collect());
            }
            About::After(unit) => {
                if let Ok(Variant(after)) = answer.read1::<Variant<Vec<String>>>() {
                    self.boot.comes_after(&unit, after);
                }
            }
            About::Description(unit) => {
                if let Ok(Variant(description)) = answer.read1::<Variant<String>>() {
                    self.boot.describe(&unit, description);
                }
            }
            About::Limits(unit) => {
                let Ok(all) = answer.read1::<PropMap>() else {
                    return;
                };
                let starts = ["JobRunningTimeoutUSec", "TimeoutStartUSec", "TimeoutUSec"];
                let stops = ["TimeoutStopUSec", "TimeoutUSec"];
                let names = if self.boot.needed().is_some() {
                    starts.as_slice()
                } else {
                    stops.as_slice()
                };
                let limit = names
                    .iter()
                    .filter_map(|name| all.get(*name)?.0.as_u64())
                    .filter(|limit| ![0, FOREVER].contains(limit))
                    .min();
                self.limits.insert(unit, limit.map(Duration::from_micros));
            }
        }
    }

    /// The step in words, or when to look again.
    pub fn step(&mut self) -> Result<String, Option<Duration>> {
        let now = now();
        let limit = match self.boot.step() {
            Some((unit, since)) if now.saturating_sub(since) > Duration::from_secs(2) => {
                let unit = unit.to_owned();
                let known = self.limits.get(&unit).copied();
                if known.is_none() {
                    // Once, whatever becomes of it
                    self.limits.insert(unit.clone(), None);
                    let path = unit_path(&unit);
                    // Without an interface it is all of them
                    self.ask(About::Limits(unit), &path, PROPERTIES, "GetAll", ("",));
                }
                known.flatten()
            }
            _ => None,
        };
        self.boot.words(limit, now)
    }

    /// greetd is on its way, and says when it starts.
    pub fn greetd_comes(&self) -> bool {
        self.boot.has_job(GREETD)
    }

    /// A shell for root is on its way.
    pub fn shell_comes(&self) -> bool {
        let shells = ["emergency.service", "rescue.service"];
        shells.iter().any(|unit| self.boot.has_job(unit))
    }

    /// For when nothing else would start one.
    pub fn start_console(&mut self) {
        let Some(peer) = &mut self.peer else { return };
        let console = ("getty@tty1.service", "replace");
        if let Err(error) = peer.call(SERVICE, PATH, MANAGER, "StartUnit", console) {
            tracing::warn!("no console: {error}");
        }
    }
}

/// How systemd writes names into paths: `_2d` for "-".
fn unit_path(unit: &str) -> String {
    let mut path = format!("{PATH}/unit/");
    if unit.is_empty() {
        path.push('_');
    }
    for (index, byte) in unit.bytes().enumerate() {
        if byte.is_ascii_alphabetic() || (index > 0 && byte.is_ascii_digit()) {
            path.push(byte.into());
        } else {
            let _ = write!(path, "_{byte:02x}");
        }
    }
    path
}

fn unit_of(path: &str) -> Option<String> {
    let mut rest = path.rsplit('/').next()?.bytes();
    let mut name = Vec::new();
    while let Some(byte) = rest.next() {
        name.push(match byte {
            b'_' => {
                let digit = |byte: u8| char::from(byte).to_digit(16);
                let (high, low) = (digit(rest.next()?)?, digit(rest.next()?)?);
                u8::try_from(high * 16 + low).ok()?
            }
            _ => byte,
        });
    }
    String::from_utf8(name).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_and_names() {
        let path = "/org/freedesktop/systemd1/unit/dev_2dvda1_2edevice";
        assert_eq!(unit_path("dev-vda1.device"), path);
        assert_eq!(unit_of(path).unwrap(), "dev-vda1.device");
        let odd = r"systemd-fsck@dev-disk-by\x2duuid-ä_1.service";
        assert_eq!(unit_of(&unit_path(odd)).unwrap(), odd);
        assert!(unit_path("9p.mount").ends_with("/_39p_2emount"));
    }
}
