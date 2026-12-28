//! The lock screen and the login screen: what is typed, and who checks it. The lock screen is a client of the compositor,
//! the login screen too or it draws itself.
//!
//! Everything runs on one thread around one loop. What may block (PAM, D-Bus, reading images, commands) runs in other
//! processes or threads, which send `Message`s.

mod core;
mod direct;
mod displays;
mod hint;
mod wayland;

use std::io;
use std::os::unix::net::UnixListener;
use std::path::PathBuf;

use greetlock_scene::config::{Config, Mode};

use self::core::{Auth, Message, People};
use crate::auth::greetd::{Greetd, Outcome};
use crate::auth::pam::Pam;
use crate::login1;
use crate::users;

pub use wayland::end_compositor;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("can't connect to the compositor: {0}")]
    Connect(#[from] wayland_client::ConnectError),
    #[error("the compositor is gone: {0}")]
    Gone(String),
    #[error("the compositor doesn't support {0}")]
    Unsupported(&'static str),
    #[error("can't have the displays and keyboards: {0}")]
    Seat(String),
    #[error("can't draw: {0}")]
    Draw(#[from] greetlock_render::Error),
    #[error(transparent)]
    Io(#[from] io::Error),
}

impl From<wayland_client::DispatchError> for Error {
    fn from(error: wayland_client::DispatchError) -> Self {
        Self::Gone(error.to_string())
    }
}

impl From<wayland_client::backend::WaylandError> for Error {
    fn from(error: wayland_client::backend::WaylandError) -> Self {
        Self::Gone(error.to_string())
    }
}

/// Why it ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    /// The right password, or the login screen isn't needed any more
    Done,
    /// The login screen makes room for a session, which draws next
    Session,
    /// There was a request to lock again meanwhile, or the config changed while waiting for one
    LockAgain,
    /// Another lock screen is there already, or the compositor doesn't want one
    Refused,
}

/// What the lock screen tells who started it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Progress {
    /// To the compositor, this process
    Connected(rustix::process::Pid),
    /// Somebody wants the screen to be locked: from here on it has to be, whatever happens
    Asked,
    /// The compositor is asked for it, and may have locked the screen from here on
    Requested,
    /// Nothing of the desktop can be seen or used any more
    Locked,
    /// And the lock screen is there completely
    Shown,
    Unlocked,
}

pub struct Options {
    pub config: Config,
    /// Files that make a waiting process start again when they change
    pub files: Vec<PathBuf>,
    /// Lock at once, without a look at the desktop: another process did, and crashed
    pub relock: bool,
    /// Get everything ready, but lock only when asked to
    pub waits: bool,
    /// Where requests to lock arrive
    pub requests: Option<UnixListener>,
    pub progress: Box<dyn Fn(Progress)>,
}

/// Counts whole steps of what comes in small parts.
#[derive(Debug, Default)]
struct Scroll(f64);

impl Scroll {
    /// A notch of a wheel, as libinput counts. Finer ones have parts of it.
    const NOTCH: f64 = 120.0;
    /// So far go two fingers for the same.
    const FINGERS: f64 = 50.0;

    fn add(&mut self, by: f64, step: f64) -> isize {
        // The other way counts from here
        if by * self.0 < 0.0 {
            self.0 = 0.0;
        }
        self.0 += by;
        let steps = (self.0 / step).trunc();
        self.0 -= steps * step;
        #[allow(clippy::cast_possible_truncation)]
        let steps = steps as isize;
        steps
    }
}

/// Shows the lock screen until the user is back.
pub fn lock(options: Options) -> Result<Exit, Error> {
    let own = users::current()?;
    let mut users = vec![own.clone()];
    if options.config.lock.switch_user {
        let all = users::all(&options.config.general.hidden_users);
        users.extend(all.into_iter().filter(|u| u.name != own.name));
    }
    let lock = &options.config.lock;
    let pam = Pam::start(&lock.pam_service, &own.name, lock.start_check)?;
    let people = People {
        selected: 0,
        users,
        own: Some(own.name),
        sessions: Vec::new(),
        session: 0,
        state: users::State::default(),
        from: None,
        asked: false,
        chosen: false,
    };
    wayland::Ui::start(Mode::Lock, options, people, |_| Auth::Pam(pam))?.run()
}

/// Shows the login screen until a session starts.
pub fn greet(options: Options) -> Result<Exit, Error> {
    let config = &options.config;
    let users = users::all(&config.general.hidden_users);
    let state = users::State::load(&config.greeter.state);
    let wanted = std::env::var("GREETLOCK_USER").unwrap_or_else(|_| state.user.clone());
    let people = People {
        selected: users.iter().position(|u| u.name == wanted).unwrap_or(0),
        users,
        own: None,
        sessions: users::sessions(&config.greeter.sessions),
        session: 0,
        state,
        from: std::env::var("GREETLOCK_FROM")
            .ok()
            .filter(|f| !f.is_empty()),
        asked: false,
        chosen: false,
    };
    if people.users.is_empty() {
        tracing::error!("there is nobody who can log in");
    }
    if people.sessions.is_empty() {
        tracing::error!("there are no sessions in {:?}", config.greeter.sessions);
    }
    let auth = |mailbox| Auth::Greetd(Greetd::start(mailbox, Message::Auth, authenticated));
    if in_a_compositor() {
        wayland::Ui::start(Mode::Greeter, options, people, auth)?.run()
    } else {
        direct::Direct::start(options, people, auth)?.run()
    }
}

/// The login screen draws by itself if greetd started it without one.
pub fn in_a_compositor() -> bool {
    ["WAYLAND_DISPLAY", "WAYLAND_SOCKET"]
        .iter()
        .any(|name| std::env::var_os(name).is_some_and(|value| !value.is_empty()))
}

/// Nobody gets a second desktop next to one they have already.
fn authenticated(user: &str) -> Outcome {
    match login1::show_session(user, true) {
        Ok(true) => Outcome::Existing,
        Ok(false) => Outcome::StartSession,
        Err(error) => {
            tracing::warn!("logind: {error}");
            Outcome::StartSession
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrolls_in_whole_steps() {
        let mut wheel = Scroll::default();
        assert_eq!(wheel.add(120.0, Scroll::NOTCH), 1);
        assert_eq!(wheel.add(-240.0, Scroll::NOTCH), -2);
        let mut fingers = Scroll::default();
        let steps: Vec<_> = (0..5).map(|_| fingers.add(20.0, Scroll::FINGERS)).collect();
        assert_eq!(steps, [0, 0, 1, 0, 1]);
        fingers.add(40.0, Scroll::FINGERS);
        // Turning around begins again
        assert_eq!(fingers.add(-45.0, Scroll::FINGERS), 0);
        assert_eq!(fingers.add(-10.0, Scroll::FINGERS), -1);
    }
}
