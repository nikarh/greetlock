//! The lock screen and the login screen: a Wayland client that covers all outputs, takes what is typed and has it
//! checked.
//!
//! Everything runs on one thread around one loop. What may block (PAM, D-Bus, reading images, commands) runs in other
//! processes or threads, which send `Message`s.

mod capture;
mod seat;
mod shm;
mod surface;

use std::io;
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use greetlock_bus as bus;
use greetlock_gl::Gl;
use greetlock_keys::Key;
use greetlock_os::LocalTime;
use greetlock_os::process;
use greetlock_render::text::Fonts;
use greetlock_render::{Bitmap, cpu};
use greetlock_secret::Secret;
use rustix::event::{PollFd, PollFlags, Timespec};
use wayland_client::protocol::wl_compositor::WlCompositor;
use wayland_client::protocol::wl_output::{self, WlOutput};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_shm::WlShm;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum, delegate_noop,
};
use wayland_protocols::ext::image_capture_source::v1::client::ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1;
use wayland_protocols::ext::image_copy_capture::v1::client::ext_image_copy_capture_manager_v1::ExtImageCopyCaptureManagerV1;
use wayland_protocols::ext::session_lock::v1::client::{
    ext_session_lock_manager_v1::ExtSessionLockManagerV1,
    ext_session_lock_v1::{self, ExtSessionLockV1},
};
use wayland_protocols::wp::alpha_modifier::v1::client::wp_alpha_modifier_v1::WpAlphaModifierV1;
use wayland_protocols::wp::cursor_shape::v1::client::wp_cursor_shape_manager_v1::WpCursorShapeManagerV1;
use wayland_protocols::wp::fractional_scale::v1::client::wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1;
use wayland_protocols::wp::viewporter::client::wp_viewporter::WpViewporter;
use wayland_protocols::xdg::shell::client::xdg_wm_base::XdgWmBase;
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::ZwlrLayerShellV1;
use wayland_protocols_wlr::screencopy::v1::client::zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1;

use self::seat::{Repeat, Seat};
use self::surface::{Prelock, View};
use crate::auth::greetd::{Greetd, Login, Outcome};
use crate::auth::pam::Pam;
use crate::auth::{Event, fingerprint};
use crate::login1::{self, Presence, Sleep};
use crate::mailbox::{Inbox, Mailbox};
use crate::splash::Splash;
use crate::users::{self, Session, User};
use greetlock_scene::config::{Action, Config, Fade, Mode, Renderer, SCREENSHOT};
use greetlock_scene::images::{Decoded, Images};
use greetlock_scene::scene::{self, Field, OutputName, Scene, Size, State, Status};
use greetlock_scene::template::Variables;

/// How long the first frame may wait for images before the screen locks without them.
const IMAGES_TIMEOUT: Duration = Duration::from_secs(1);
const CAPTURE_TIMEOUT: Duration = Duration::from_millis(300);
/// After the lock and the fade, for outputs that don't show anything.
const SHOWN_TIMEOUT: Duration = Duration::from_millis(1500);
/// For the compositor to draw a frame with the transparent pixels.
const PRELOCK_TIMEOUT: Duration = Duration::from_millis(50);

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("can't connect to the compositor: {0}")]
    Connect(#[from] wayland_client::ConnectError),
    #[error("the compositor is gone: {0}")]
    Gone(String),
    #[error("the compositor doesn't support {0}")]
    Unsupported(&'static str),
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
    /// The right password, or a session was started
    Done,
    /// There was a request to lock again meanwhile, or the config changed while waiting for one
    LockAgain,
    /// Another lock screen is there already, or the compositor doesn't want one
    Refused,
}

/// What the lock screen tells who started it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Progress {
    /// Somebody wants the screen to be locked: from here on it has to be, whatever happens
    Asked,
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

enum Message {
    Image(Decoded),
    Auth(Event),
    Fingerprint(fingerprint::Event),
    Command(usize, String),
    Presence(String, Presence),
    /// The other session or login screen is shown, or why not
    Switched(Result<(), String>),
    Sleep(Sleep),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// Everything is ready, nothing is shown
    Standby,
    /// The compositor was asked, but the desktop may still be visible
    Locking,
    /// For the login screen: it is there
    Locked,
    /// Fades out since then
    Leaving(Instant),
}

enum Painter {
    Gl(Box<Gl>),
    Cpu(cpu::Painter),
}

#[derive(Default)]
struct Globals {
    compositor: Option<WlCompositor>,
    shm: Option<WlShm>,
    viewporter: Option<WpViewporter>,
    fractional: Option<WpFractionalScaleManagerV1>,
    cursor_shape: Option<WpCursorShapeManagerV1>,
    alpha: Option<WpAlphaModifierV1>,
    lock: Option<ExtSessionLockManagerV1>,
    layer_shell: Option<ZwlrLayerShellV1>,
    xdg_shell: Option<XdgWmBase>,
    copy: Option<ExtImageCopyCaptureManagerV1>,
    copy_sources: Option<ExtOutputImageCaptureSourceManagerV1>,
    screencopy: Option<ZwlrScreencopyManagerV1>,
}

struct Output {
    id: u32,
    output: WlOutput,
    name: OutputName,
    mode: (u32, u32),
    scale: i32,
    transform: wl_output::Transform,
    /// The exact scale, where the compositor has one
    fractional: Option<f32>,
    /// In logical pixels, as a surface that covers it was told
    known_size: Option<(u32, u32)>,
    /// All of the above is known
    done: bool,
    view: Option<View>,
    prelock: Option<Prelock>,
    capture: Option<capture::Capture>,
    desktop: Option<Rc<Bitmap>>,
    /// For the view, with what could be drawn ahead of it
    scene: Option<Scene>,
}

#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
impl Output {
    fn scale(&self) -> f32 {
        self.fractional.unwrap_or(self.scale.max(1) as f32)
    }

    fn logical_size(&self) -> Option<(u32, u32)> {
        use wl_output::Transform;
        self.known_size.or_else(|| {
            let sideways = matches!(
                self.transform,
                Transform::_90 | Transform::_270 | Transform::Flipped90 | Transform::Flipped270
            );
            let (width, height) = if sideways {
                (self.mode.1, self.mode.0)
            } else {
                self.mode
            };
            let logical = |pixels: u32| (pixels as f32 / self.scale()).round() as u32;
            (width > 0 && height > 0).then(|| (logical(width), logical(height)))
        })
    }

    /// In physical pixels, for a logical size or what it will probably be.
    fn size(&self, logical: Option<(u32, u32)>) -> Option<Size> {
        let (width, height) = logical.or_else(|| self.logical_size())?;
        let scale = self.scale();
        let physical = |x: u32| ((x as f32 * scale).round() as u32).max(1);
        Some(Size {
            width: physical(width),
            height: physical(height),
            scale,
        })
    }
}

/// Who checks what is typed.
enum Auth {
    Pam(Pam),
    Greetd(Greetd),
}

/// Whom to log in as.
struct People {
    users: Vec<User>,
    selected: usize,
    /// Whose lock screen it is
    own: Option<String>,
    sessions: Vec<Session>,
    session: usize,
    state: users::State,
    /// The session to go back to from the login screen
    from: Option<String>,
    /// PAM or greetd is waiting for an answer
    asked: bool,
}

impl People {
    fn user(&self) -> Option<&User> {
        self.users.get(self.selected)
    }

    fn is_other(&self) -> bool {
        self.own.is_some() && self.user().map(|u| &u.name) != self.own.as_ref()
    }
}

pub struct App {
    mode: Mode,
    config: Rc<Config>,
    /// The one of the config that is possible here
    fade: Fade,
    relock: bool,
    phase: Phase,
    exit: Option<Exit>,
    globals: Globals,
    outputs: Vec<Output>,
    seats: Vec<Seat>,
    lock: Option<ExtSessionLockV1>,
    /// Of a login screen that is a window
    window_size: (u32, u32),
    painter: Painter,
    fonts: Fonts,
    images: Images,
    state: State,
    secret: Secret,
    /// Or about to be. Nothing is typed
    asleep: bool,
    auth: Auth,
    people: People,
    /// What PAM or greetd said besides the result
    said: String,
    repeat: Option<Repeat>,
    /// When the first frame was shown
    shown: Option<Instant>,
    /// Or since when there is a login screen
    locked_at: Option<Instant>,
    said_shown: bool,
    splash: Option<Splash>,
    fail_until: Option<Instant>,
    /// What the fingerprint reader says
    reader: String,
    next_clock: Option<Instant>,
    clients: Vec<UnixStream>,
    progress: Box<dyn Fn(Progress)>,
    hint: Option<(mpsc::Sender<bool>, JoinHandle<()>)>,
    mailbox: Mailbox<Message>,
    qh: QueueHandle<App>,
}

struct Ui {
    connection: Connection,
    queue: EventQueue<App>,
    inbox: Inbox<Message>,
    listener: Option<UnixListener>,
    files: Vec<(PathBuf, Option<SystemTime>)>,
    app: App,
}

/// Shows the lock screen until the user is back.
pub fn lock(options: Options) -> Result<Exit, Error> {
    let own = users::current()?;
    let mut users = vec![own.clone()];
    if options.config.lock.switch_user {
        let all = users::all(&options.config.general.hidden_users);
        users.extend(all.into_iter().filter(|u| u.name != own.name));
    }
    let pam = Pam::start(&options.config.lock.pam_service, &own.name)?;
    let people = People {
        users,
        selected: 0,
        own: Some(own.name),
        sessions: Vec::new(),
        session: 0,
        state: users::State::default(),
        from: None,
        asked: false,
    };
    Ui::start(Mode::Lock, options, people, |_| Auth::Pam(pam))?.run()
}

/// For a login screen that doesn't come up.
pub fn end_compositor() -> Result<(), Error> {
    Ok(end_compositor_of(&Connection::connect_to_env()?)?)
}

fn end_compositor_of(connection: &Connection) -> io::Result<()> {
    let compositor = process::peer_pid(connection.as_fd())?;
    Ok(rustix::process::kill_process(
        compositor,
        rustix::process::Signal::TERM,
    )?)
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
    };
    if people.users.is_empty() {
        tracing::error!("there is nobody who can log in");
    }
    if people.sessions.is_empty() {
        tracing::error!("there are no sessions in {:?}", config.greeter.sessions);
    }
    Ui::start(Mode::Greeter, options, people, |mailbox| {
        Auth::Greetd(Greetd::start(mailbox, Message::Auth, authenticated))
    })?
    .run()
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

impl Ui {
    fn start(
        mode: Mode,
        options: Options,
        people: People,
        auth: impl FnOnce(Mailbox<Message>) -> Auth,
    ) -> Result<Self, Error> {
        let (mailbox, inbox) = Mailbox::new()?;
        let auth = auth(mailbox.clone());
        let sender = mailbox.clone();
        let images = Images::new(move |decoded| sender.send(Message::Image(decoded)));

        let connection = Connection::connect_to_env()?;
        let mut queue = connection.new_event_queue();
        let qh = queue.handle();
        let _registry = connection.display().get_registry(&qh, ());

        let config = Rc::new(options.config);
        let mut app = App {
            mode,
            fade: Fade::None,
            relock: options.relock,
            phase: if options.waits {
                Phase::Standby
            } else {
                Phase::Locking
            },
            exit: None,
            globals: Globals::default(),
            outputs: Vec::new(),
            seats: Vec::new(),
            lock: None,
            window_size: (0, 0),
            painter: Painter::Cpu(cpu::Painter::default()),
            fonts: Fonts::new(greetlock_fontconfig::find),
            images,
            state: State {
                variables: Variables::default(),
                commands: vec![String::new(); config.label.len()],
                field: Field::default(),
                progress: None,
                time: LocalTime::now(),
            },
            secret: Secret::new(),
            asleep: false,
            auth,
            people,
            said: String::new(),
            repeat: None,
            shown: None,
            locked_at: None,
            said_shown: false,
            splash: (mode == Mode::Greeter).then(Splash::find).flatten(),
            fail_until: None,
            reader: String::new(),
            next_clock: None,
            clients: Vec::new(),
            progress: options.progress,
            hint: None,
            mailbox,
            config,
            qh,
        };
        // The compositor may want to know who this is. There is nothing secret in memory yet
        process::with_open_proc(|| queue.roundtrip(&mut app))?;
        // The names, sizes and scales of the outputs
        queue.roundtrip(&mut app)?;
        app.check_globals()?;
        app.start_painter(&connection)?;

        let listener = options.requests;
        if let Some(listener) = &listener {
            listener.set_nonblocking(true)?;
        }
        let files = options.files.into_iter().map(|file| {
            let modified = modified(&file);
            (file, modified)
        });
        let mut ui = Self {
            connection,
            queue,
            inbox,
            listener,
            files: files.collect(),
            app,
        };
        ui.app.start_commands();
        ui.app.select_user(ui.app.people.selected);
        Ok(ui)
    }

    fn run(mut self) -> Result<Exit, Error> {
        let result = self.show();
        self.app.secret.clear();
        // The process ends now. Taking apart what EGL and the connection share is only a chance to crash
        std::mem::forget(self);
        result
    }

    fn show(&mut self) -> Result<Exit, Error> {
        if self.app.phase == Phase::Standby {
            self.app.warm_up(Instant::now())?;
        } else {
            self.app.warm_up_images();
            self.begin()?;
        }
        loop {
            let deadline = self.app.deadline(Instant::now());
            self.wait(deadline)?;
            if self.app.phase == Phase::Standby && self.is_asked() {
                if self
                    .files
                    .iter()
                    .any(|(file, then)| modified(file) != *then)
                {
                    return Ok(Exit::LockAgain);
                }
                self.begin()?;
            }
            let now = Instant::now();
            self.app.tick(now);
            if let Some(exit) = self.app.exit {
                return self.end(exit);
            }
            if self.app.phase != Phase::Standby {
                self.app.render(now, &self.queue.handle())?;
            }
        }
    }

    /// Whether somebody is waiting to be accepted.
    fn is_asked(&self) -> bool {
        self.listener.as_ref().is_some_and(|listener| {
            let mut poll = [PollFd::new(listener, PollFlags::IN)];
            rustix::event::poll(&mut poll, Some(&Timespec::default())).is_ok_and(|n| n > 0)
        })
    }

    /// Locks the screen, or shows the login screen.
    fn begin(&mut self) -> Result<(), Error> {
        (self.app.progress)(Progress::Asked);
        if self.app.is_lock() {
            process::outlive_parent();
        }
        self.app.phase = Phase::Locking;
        self.app.accept(self.listener.as_ref());
        let qh = self.queue.handle();
        let ids: Vec<u32> = self.app.outputs.iter().map(|o| o.id).collect();
        self.app.state.time = LocalTime::now();

        if !self.app.is_lock() {
            self.wait_until(Instant::now() + IMAGES_TIMEOUT, |app| {
                !app.images.are_loading()
            })?;
            for id in ids {
                self.app.show_greeter(id, &qh);
            }
            self.app.phase = Phase::Locked;
            self.app.locked_at = Some(Instant::now());
            self.app.watch_sleep();
            return Ok(());
        }

        if !self.app.relock {
            for id in &ids {
                self.app.add_prelock(*id, &qh);
            }
            if self.app.wants_desktop() {
                for id in &ids {
                    self.app.start_capture(*id, &qh);
                }
            }
            let images = |app: &App| !app.images.are_loading();
            self.wait_until(Instant::now() + IMAGES_TIMEOUT, images)?;
            let captures = |app: &App, how: fn(&capture::Capture) -> bool| {
                app.outputs
                    .iter()
                    .filter_map(|o| o.capture.as_ref())
                    .all(how)
            };
            self.wait_until(Instant::now() + CAPTURE_TIMEOUT, |app| {
                captures(app, capture::Capture::is_requested)
            })?;
            // While the compositor copies the picture and draws
            self.app.request_prelock_frames(&qh);
            self.flush()?;
            self.app.warm_up(Instant::now())?;
            self.wait_until(Instant::now() + CAPTURE_TIMEOUT, |app| {
                captures(app, capture::Capture::is_over)
            })?;
            self.app.finish_captures();
        }
        for id in &ids {
            self.app.add_view(*id, &qh);
            self.app.draw_ahead(*id, Instant::now())?;
        }
        // Right after the compositor drew a frame there is the most time to get ours into the next one. Two of them,
        // since the first may have been on its way already. That one passes above, if the surface was ready for it
        let deadline = Instant::now() + PRELOCK_TIMEOUT;
        for _ in 0..3 {
            self.wait_until(deadline, |app| {
                let mut prelocks = app.outputs.iter().filter_map(|o| o.prelock.as_ref());
                prelocks.all(|p| !p.is_waiting())
            })?;
            self.app.request_prelock_frames(&qh);
        }

        let manager = self.app.globals.lock.as_ref();
        self.app.lock = Some(
            manager
                .ok_or(Error::Unsupported("ext-session-lock"))?
                .lock(&qh, ()),
        );
        let ids: Vec<u32> = self.app.outputs.iter().map(|o| o.id).collect();
        for id in ids {
            self.app.show_on_lock(id, &qh);
        }
        Ok(())
    }

    fn end(&mut self, exit: Exit) -> Result<Exit, Error> {
        if matches!(exit, Exit::Done | Exit::LockAgain) && self.app.is_lock() {
            if let Some(lock) = self.app.lock.take() {
                lock.unlock_and_destroy();
            }
            // Leaving before the compositor got it would keep the screen locked
            self.queue.roundtrip(&mut self.app)?;
            (self.app.progress)(Progress::Unlocked);
            if let Some((hint, thread)) = self.app.hint.take() {
                let _ = hint.send(false);
                drop(hint);
                let _ = thread.join();
            }
        } else if self.app.mode == Mode::Greeter && exit == Exit::Done {
            self.end_compositor()?;
        }
        Ok(exit)
    }

    /// greetd starts the session when the login screen is gone, with the compositor it runs in.
    fn end_compositor(&mut self) -> Result<(), Error> {
        end_compositor_of(&self.connection)?;
        // Keeps the last frame until it is gone
        while self.queue.blocking_dispatch(&mut self.app).is_ok() {}
        Ok(())
    }

    fn wait_until(&mut self, deadline: Instant, over: impl Fn(&App) -> bool) -> Result<(), Error> {
        while !over(&self.app) && Instant::now() < deadline {
            self.wait(Some(deadline))?;
        }
        Ok(())
    }

    fn flush(&self) -> Result<(), Error> {
        match self.connection.flush() {
            Err(wayland_client::backend::WaylandError::Io(e))
                if e.kind() == io::ErrorKind::WouldBlock =>
            {
                Ok(())
            }
            result => Ok(result?),
        }
    }

    /// Waits for something to happen, no longer than until the deadline, and handles it.
    fn wait(&mut self, deadline: Option<Instant>) -> Result<(), Error> {
        // Drawing may have read the events already. Then there is something to do, and maybe nothing else to come
        let handled = self.queue.dispatch_pending(&mut self.app)?;
        self.flush()?;
        if handled > 0 {
            return Ok(());
        }
        let Some(guard) = self.queue.prepare_read() else {
            // There are events already
            self.queue.dispatch_pending(&mut self.app)?;
            return Ok(());
        };
        let timeout = deadline.map(|d| {
            let left = d.saturating_duration_since(Instant::now());
            // Never too early, that would only go around once more
            Timespec::try_from(left + Duration::from_micros(500)).unwrap_or_default()
        });
        let (wayland, pam, asked) = {
            let connection = guard.connection_fd();
            let nothing = self.inbox.fd();
            let pam: BorrowedFd = match &self.app.auth {
                Auth::Pam(pam) => pam.fd(),
                Auth::Greetd(_) => nothing,
            };
            // While it fades out, a request is for the next lock screen
            let listener = self
                .listener
                .as_ref()
                .filter(|_| !matches!(self.app.phase, Phase::Leaving(_)))
                .map_or(nothing, AsFd::as_fd);
            let mut polls = [connection, nothing, pam, listener]
                .map(|fd| PollFd::from_borrowed_fd(fd, PollFlags::IN));
            match rustix::event::poll(&mut polls, timeout.as_ref()) {
                Ok(_) | Err(rustix::io::Errno::INTR) => {}
                Err(error) => return Err(Error::Io(error.into())),
            }
            let [wayland, _, pam, asked] = polls.map(|p| !p.revents().is_empty());
            (wayland, pam, asked)
        };
        if wayland {
            match guard.read() {
                Err(wayland_client::backend::WaylandError::Io(e))
                    if e.kind() == io::ErrorKind::WouldBlock => {}
                result => {
                    result?;
                }
            }
        } else {
            drop(guard);
        }
        self.queue.dispatch_pending(&mut self.app)?;
        while let Some(message) = self.inbox.next() {
            self.app.message(message);
        }
        // Also true for `inbox`, which stands in for those that aren't there
        if pam && let Auth::Pam(pam) = &self.app.auth {
            // Without it nobody gets in any more: ends this process, and the next one starts a new one
            let event = pam.event()?;
            self.app.auth_event(event);
        }
        if asked && !matches!(self.app.phase, Phase::Standby | Phase::Leaving(_)) {
            self.app.accept(self.listener.as_ref());
        }
        Ok(())
    }
}

fn modified(file: &PathBuf) -> Option<SystemTime> {
    std::fs::metadata(file).ok()?.modified().ok()
}

impl App {
    fn is_lock(&self) -> bool {
        self.mode == Mode::Lock
    }

    fn check_globals(&mut self) -> Result<(), Error> {
        let globals = &mut self.globals;
        if globals.compositor.is_none() || globals.shm.is_none() {
            return Err(Error::Unsupported("wl_compositor and wl_shm"));
        }
        // One is of no use without the other
        if globals.viewporter.is_none() {
            globals.fractional = None;
        }
        match self.mode {
            Mode::Lock if globals.lock.is_none() => {
                return Err(Error::Unsupported("ext-session-lock"));
            }
            Mode::Greeter if globals.layer_shell.is_none() && globals.xdg_shell.is_none() => {
                return Err(Error::Unsupported("wlr-layer-shell or xdg-shell"));
            }
            _ => {}
        }
        if self.is_lock() && !self.relock {
            self.fade = match self.config.lock.fade {
                Fade::Compositor if self.globals.alpha.is_none() => {
                    tracing::warn!("the compositor can't fade surfaces (no alpha-modifier)");
                    Fade::None
                }
                fade => fade,
            };
        }
        Ok(())
    }

    fn start_painter(&mut self, connection: &Connection) -> Result<(), Error> {
        let wanted = self.config.general.renderer;
        if wanted == Renderer::Cpu {
            return Ok(());
        }
        match Gl::new(connection) {
            Ok(gl) => self.painter = Painter::Gl(Box::new(gl)),
            Err(error) if wanted == Renderer::Auto => {
                tracing::warn!("drawing without the GPU: {error}");
            }
            Err(error) => return Err(error.into()),
        }
        Ok(())
    }

    /// Starts reading all images, before the first frame asks for them.
    fn warm_up_images(&mut self) {
        let config = self.config.clone();
        let backgrounds = config.background.iter().filter_map(|b| b.path.as_deref());
        for path in backgrounds.filter(|p| *p != SCREENSHOT) {
            self.images.get(path);
        }
        for image in &config.image {
            let path = image.path.replace("{user}", &self.state.variables.user);
            self.images.get(&path);
        }
    }

    fn wants_desktop(&self) -> bool {
        let shown =
            |b: &greetlock_scene::config::Background| b.mode.is_none_or(|m| m == Mode::Lock);
        let screenshot =
            |b: &greetlock_scene::config::Background| b.path.as_deref() == Some(SCREENSHOT);
        self.fade == Fade::Capture
            || self
                .config
                .background
                .iter()
                .any(|b| shown(b) && screenshot(b))
    }

    fn start_commands(&self) {
        for (index, label) in self.config.label.iter().enumerate() {
            let shown = label.mode.is_none_or(|m| m == self.mode);
            let Some((program, arguments)) = label.command.split_first().filter(|_| shown) else {
                continue;
            };
            let (program, arguments) = (program.clone(), arguments.to_vec());
            let (mailbox, interval) = (self.mailbox.clone(), label.interval);
            std::thread::spawn(move || {
                loop {
                    let output = Command::new(&program)
                        .args(&arguments)
                        .stdin(Stdio::null())
                        .stderr(Stdio::null())
                        .output();
                    match output {
                        Ok(output) => {
                            let printed = output.stdout.get(..4096).unwrap_or(&output.stdout);
                            let text = String::from_utf8_lossy(printed).trim_end().to_owned();
                            mailbox.send(Message::Command(index, text));
                        }
                        Err(error) => {
                            tracing::warn!("{program}: {error}");
                            return;
                        }
                    }
                    if interval == 0 {
                        return;
                    }
                    std::thread::sleep(Duration::from_secs(interval));
                }
            });
        }
    }

    // Time

    fn is_fading(&self) -> bool {
        match self.phase {
            Phase::Leaving(_) => true,
            _ => self
                .shown
                .is_none_or(|shown| self.fade_in(shown.elapsed()) < 1.0),
        }
    }

    /// How far the lock screen or login screen has appeared.
    fn fade_in(&self, elapsed: Duration) -> f32 {
        let animation = match self.mode {
            Mode::Lock if self.fade == Fade::None => return 1.0,
            // The same picture is there already
            Mode::Greeter if self.splash.is_some() => return 1.0,
            Mode::Lock => self.config.animation.fade_in,
            Mode::Greeter | Mode::Splash => self.config.animation.greeter_fade_in,
        };
        match scene::progress(animation, elapsed) {
            progress if progress < 1.0 => scene::ease(animation.curve, progress).min(0.9999),
            _ => 1.0,
        }
    }

    fn opacity(&self, now: Instant) -> f32 {
        let since = |then: Instant| now.saturating_duration_since(then);
        match self.phase {
            Phase::Leaving(start) => {
                let animation = self.config.animation.fade_out;
                1.0 - scene::ease(animation.curve, scene::progress(animation, since(start)))
            }
            _ => self.fade_in(self.shown.map_or_default(since)),
        }
    }

    /// It is there on all outputs, without the desktop behind it. One that is off never draws it, and isn't waited for.
    fn is_complete(&self, now: Instant) -> bool {
        let mut views = self.outputs.iter().filter_map(|o| o.view.as_ref());
        let fade = Duration::from_millis(self.config.animation.fade_in.ms.into());
        let late = self
            .locked_at
            .is_some_and(|locked| now > locked + fade + SHOWN_TIMEOUT);
        late || self.shown.is_some() && views.all(View::is_complete)
    }

    fn fade_out_time(&self) -> Duration {
        match self.fade {
            Fade::None => Duration::ZERO,
            _ => Duration::from_millis(self.config.animation.fade_out.ms.into()),
        }
    }

    /// When the loop has something to do even if nothing happens.
    fn deadline(&self, now: Instant) -> Option<Instant> {
        if self.phase == Phase::Standby {
            return None;
        }
        let leaving = match self.phase {
            Phase::Leaving(start) => Some(start + self.fade_out_time()),
            _ => None,
        };
        let mut views = self.outputs.iter().filter_map(|o| o.view.as_ref());
        let fading = !self.said_shown || views.any(|v| v.shows_desktop);
        let shown = fading.then(|| now + Duration::from_millis(20));
        let repeat = self.repeat.as_ref().map(|r| r.next);
        [leaving, shown, repeat, self.fail_until, self.next_clock]
            .into_iter()
            .flatten()
            .min()
    }

    fn tick(&mut self, now: Instant) {
        if let Phase::Leaving(start) = self.phase
            && now >= start + self.fade_out_time()
        {
            self.exit = Some(Exit::Done);
        }
        if self.phase == Phase::Standby {
            return;
        }
        self.repeat_keys(now);
        if self.fail_until.is_some_and(|until| now >= until) {
            self.fail_until = None;
            if self.state.field.status == Status::Failed {
                self.ready();
            }
        }
        if self.next_clock.is_none_or(|next| now >= next) {
            self.state.time = LocalTime::now();
            let views = self.outputs.iter().filter_map(|o| o.view.as_ref());
            let next = views
                .filter_map(|v| v.scene.next_change(&self.state.time))
                .min();
            // At least every minute: after a suspend this clock is behind the real one
            let next = next.unwrap_or(Duration::MAX).min(Duration::from_secs(60));
            self.next_clock = Some(now + next);
            self.redraw();
        }
        if self.phase == Phase::Locked && !self.said_shown && self.is_complete(now) {
            self.said_shown = true;
            if let Some(splash) = &self.splash {
                splash.end();
            }
            (self.progress)(Progress::Shown);
            self.answer_clients();
        }
    }

    // Requests to lock

    fn accept(&mut self, listener: Option<&UnixListener>) {
        while let Some(Ok((mut client, _))) = listener.map(UnixListener::accept) {
            // Says that it is on it, and later that it is done
            if io::Write::write_all(&mut client, b"A").is_ok() {
                self.clients.push(client);
            }
        }
        if self.said_shown {
            self.answer_clients();
        }
    }

    fn answer_clients(&mut self) {
        for mut client in self.clients.drain(..) {
            let _ = io::Write::write_all(&mut client, b"L");
        }
    }

    /// The compositor shows nothing of the desktop any more.
    fn locked(&mut self) {
        if self.phase != Phase::Locking {
            return;
        }
        self.phase = Phase::Locked;
        self.locked_at = Some(Instant::now());
        (self.progress)(Progress::Locked);
        for output in &mut self.outputs {
            output.prelock = None;
        }
        // On one thread, so that the last word is the right one
        let (hint, hints) = mpsc::channel();
        let thread = std::thread::spawn(move || {
            while let Ok(locked) = hints.recv() {
                login1::set_locked(locked);
            }
        });
        let _ = hint.send(true);
        self.hint = Some((hint, thread));
        if self.config.lock.fingerprint {
            fingerprint::start(self.mailbox.clone(), Message::Fingerprint);
        }
        self.watch_sleep();
        tracing::info!("locked");
    }

    fn unlock(&mut self) {
        // Never before the compositor confirmed the lock, it can't be taken back before
        if self.is_lock() && self.phase == Phase::Locked {
            tracing::info!("unlocked");
            self.secret.clear();
            self.repeat = None;
            self.answer_clients();
            self.phase = Phase::Leaving(Instant::now());
            self.redraw();
        }
    }

    fn message(&mut self, message: Message) {
        match message {
            Message::Image(decoded) => {
                self.images.loaded(decoded);
                if self.phase == Phase::Standby
                    && let Err(error) = self.warm_up(Instant::now())
                {
                    tracing::warn!("{error}");
                }
            }
            Message::Auth(event) => self.auth_event(event),
            Message::Fingerprint(event) => match event {
                fingerprint::Event::Status(text) => {
                    self.reader = text;
                    self.name_reader();
                }
                fingerprint::Event::Failure(text) => {
                    if self.state.field.status != Status::Checking {
                        self.failed(text);
                    }
                }
                fingerprint::Event::Match => self.unlock(),
            },
            Message::Command(index, text) => {
                if let Some(command) = self.state.commands.get_mut(index) {
                    *command = text;
                }
            }
            Message::Presence(user, presence) => self.presence(&user, presence),
            Message::Switched(result) => self.switched(result),
            Message::Sleep(sleep) => self.sleep(sleep),
        }
        self.redraw();
    }

    fn watch_sleep(&self) {
        let mailbox = self.mailbox.clone();
        std::thread::spawn(move || {
            let say = |sleep| mailbox.send(Message::Sleep(sleep));
            if let Err(error) = login1::watch_sleep(say) {
                tracing::warn!("can't tell when the machine sleeps: {error}");
                say(Sleep::CanHibernate(true));
                say(Sleep::Over);
            }
        });
    }

    /// Nothing that was typed gets into the picture of the memory that hibernating writes to the disk. Memory that can't
    /// get there would do that too, but keep the machine from hibernating.
    fn sleep(&mut self, sleep: Sleep) {
        match sleep {
            Sleep::CanHibernate(can) => self.secret.set_unreachable(!can),
            Sleep::Soon(delay) => {
                self.asleep = true;
                self.secret.clear();
                self.state.field.typed = 0;
                drop(delay);
            }
            Sleep::Over => self.asleep = false,
        }
    }

    // Keys and clicks

    fn key(&mut self, key: Key) {
        // Nothing is typed while it is checked, nor when it is over
        if self.asleep
            || self.phase != Phase::Locked && self.phase != Phase::Locking
            || self.state.field.status == Status::Checking
        {
            return;
        }
        match key {
            Key::Enter => return self.submit(),
            Key::Escape if self.secret.is_empty() && !self.people.asked => return self.back(),
            Key::Up => return self.move_user(false),
            Key::Down => return self.move_user(true),
            Key::Tab => return,
            Key::Left => return self.move_session(false),
            Key::Right => return self.move_session(true),
            // Nobody asks for a password
            _ if self.state.field.status == Status::Switch => return,
            Key::Character(c) => {
                if !self.secret.push(c) {
                    return;
                }
            }
            Key::Delete => self.secret.pop(),
            Key::Clear | Key::Escape => self.secret.clear(),
        }
        if self.state.field.status == Status::Failed {
            self.ready();
        }
        let field = &mut self.state.field;
        field.typed = self.secret.count();
        field.strokes = field.strokes.wrapping_add(1);
        self.redraw();
    }

    fn action_at(&self, surface: &WlSurface, x: f64, y: f64) -> Option<Action> {
        let output = self
            .outputs
            .iter()
            .find(|o| o.view.as_ref().is_some_and(|v| v.surface == *surface))?;
        let scale = f64::from(output.scale());
        #[allow(clippy::cast_possible_truncation)]
        let (x, y) = ((x * scale) as f32, (y * scale) as f32);
        output.view.as_ref()?.scene.action_at(x, y)
    }

    fn click(&mut self, surface: &WlSurface, x: f64, y: f64) {
        if self.phase != Phase::Locked || self.state.field.status == Status::Checking {
            return;
        }
        let power = match self.action_at(surface, x, y) {
            None => return,
            Some(Action::NextUser) => return self.move_user(true),
            Some(Action::PreviousUser) => return self.move_user(false),
            Some(Action::NextSession) => return self.move_session(true),
            Some(Action::PreviousSession) => return self.move_session(false),
            Some(Action::Suspend) => login1::Power::Suspend,
            Some(Action::Reboot) => login1::Power::Reboot,
            Some(Action::PowerOff) => login1::Power::Off,
        };
        std::thread::spawn(move || {
            if let Err(error) = login1::power(power) {
                tracing::error!("{power:?}: {error}");
            }
        });
    }

    // Users and sessions

    fn move_user(&mut self, forward: bool) {
        let count = self.people.users.len();
        // A question of PAM or greetd is for the one it was asked for
        if count < 2 || self.people.asked {
            return;
        }
        let step = if forward { 1 } else { count - 1 };
        self.select_user((self.people.selected + step) % count);
    }

    /// A finger unlocks this session, whoever is selected. Next to the name of somebody else it would say otherwise.
    fn name_reader(&mut self) {
        self.state.variables.fingerprint = if self.people.is_other() {
            String::new()
        } else {
            self.reader.clone()
        };
    }

    fn select_user(&mut self, index: usize) {
        self.people.selected = index;
        self.secret.clear();
        self.state.field.typed = 0;
        let Some(user) = self.people.user().cloned() else {
            return;
        };
        let variables = &mut self.state.variables;
        variables.user.clone_from(&user.name);
        variables.name.clone_from(&user.full_name);
        if self.people.from.is_some() {
            variables.back = "Esc to go back".into();
        }
        if !self.is_lock() {
            let last = self.people.state.sessions.get(&user.name);
            let session = self
                .people
                .sessions
                .iter()
                .position(|s| Some(&s.id) == last);
            self.people.session = session.unwrap_or(0);
            self.name_session();
            let mailbox = self.mailbox.clone();
            std::thread::spawn(move || {
                let presence = login1::presence(&user.name);
                mailbox.send(Message::Presence(user.name, presence));
            });
        }
        self.name_reader();
        self.ready();
    }

    fn move_session(&mut self, forward: bool) {
        let count = self.people.sessions.len();
        if count < 2 || self.is_lock() {
            return;
        }
        let step = if forward { 1 } else { count - 1 };
        self.people.session = (self.people.session + step) % count;
        self.name_session();
        self.redraw();
    }

    fn name_session(&mut self) {
        let session = self.people.sessions.get(self.people.session);
        self.state.variables.session = session.map_or_default(|s| s.name.clone());
    }

    /// On the login screen: a session that is locked asks for the password itself.
    fn presence(&mut self, user: &str, presence: Presence) {
        let selected = self.people.user().is_some_and(|u| u.name == user);
        if selected && presence == Presence::Locked && self.state.field.status == Status::Ready {
            self.secret.clear();
            self.state.field.typed = 0;
            self.state.field.status = Status::Switch;
        }
    }

    /// Escape, when there is nothing to delete.
    fn back(&mut self) {
        if self.is_lock() {
            if self.people.is_other() {
                self.select_user(0);
            }
        } else if let Some(from) = self.people.from.clone() {
            self.switch(move || login1::show_locked_session(&from));
        }
    }

    fn switch(&mut self, switch: impl FnOnce() -> bus::Result<()> + Send + 'static) {
        self.state.field.status = Status::Checking;
        let mailbox = self.mailbox.clone();
        std::thread::spawn(move || {
            let result = switch().map_err(|error| {
                tracing::error!("can't switch the user: {error}");
                "Can't switch the user".into()
            });
            mailbox.send(Message::Switched(result));
        });
        self.redraw();
    }

    fn switched(&mut self, result: Result<(), String>) {
        match result {
            // This one was only there for the visit
            Ok(()) if self.people.from.is_some() => self.exit = Some(Exit::Done),
            // Whoever comes back finds it as it was
            Ok(()) => {
                let own = if self.is_lock() {
                    0
                } else {
                    self.people.selected
                };
                self.select_user(own);
            }
            Err(error) => self.failed(error),
        }
    }

    // Passwords

    fn ready(&mut self) {
        self.state.field.status = if self.people.is_other() {
            Status::Switch
        } else {
            Status::Ready
        };
        self.state.variables.error.clear();
        self.redraw();
    }

    fn submit(&mut self) {
        // The compositor hasn't confirmed the lock yet
        if self.phase != Phase::Locked {
            return;
        }
        let Some(user) = self.people.user().cloned() else {
            return;
        };
        if self.state.field.status == Status::Switch {
            let lock = self.is_lock();
            return self.switch(move || {
                if lock {
                    login1::switch_to(&user.name)
                } else {
                    login1::show_session(&user.name, false).map(|_| ())
                }
            });
        }
        if self.secret.is_empty() && self.config.general.ignore_empty && !self.people.asked {
            return;
        }
        let answered = match &self.auth {
            Auth::Pam(pam) => pam.answer(&self.secret),
            Auth::Greetd(greetd) => {
                let secret = self.secret.take();
                if self.people.asked {
                    greetd.answer(secret);
                } else if let Some(session) = self.people.sessions.get(self.people.session) {
                    greetd.log_in(
                        Login {
                            user: user.name.clone(),
                            command: session.command.clone(),
                            environment: session.environment(),
                        },
                        secret,
                    );
                }
                Ok(())
            }
        };
        self.secret.clear();
        self.said.clear();
        self.people.asked = false;
        self.state.variables.prompt.clear();
        self.state.variables.info.clear();
        self.state.variables.error.clear();
        self.fail_until = None;
        if let Err(error) = answered {
            tracing::error!("can't check the password: {error}");
            return self.failed("Can't check the password".into());
        }
        if !self.is_lock() && self.people.sessions.is_empty() {
            return self.failed("There are no sessions to start".into());
        }
        self.state.field.status = Status::Checking;
        self.redraw();
    }

    fn auth_event(&mut self, event: Event) {
        match event {
            Event::Prompt(question) => {
                self.people.asked = true;
                self.state.variables.prompt = question;
                self.state.field.typed = 0;
                self.state.field.status = Status::Ready;
            }
            Event::Info(text) => self.state.variables.info = text,
            Event::Error(text) => {
                self.state.variables.info.clone_from(&text);
                self.said = text;
            }
            Event::Failure(error) => {
                self.people.asked = false;
                self.state.variables.prompt.clear();
                let count = self.state.variables.attempts.parse().unwrap_or(0) + 1;
                self.state.variables.attempts = count.to_string();
                let said = std::mem::take(&mut self.said);
                self.failed(if said.is_empty() { error } else { said });
            }
            Event::Success if self.is_lock() => self.unlock(),
            Event::Success => {
                self.remember();
                self.exit = Some(Exit::Done);
            }
            Event::Switched => {
                self.remember();
                self.switched(Ok(()));
            }
        }
        self.redraw();
    }

    fn remember(&mut self) {
        let Some(user) = self.people.user().map(|u| u.name.clone()) else {
            return;
        };
        let state = &mut self.people.state;
        state.user.clone_from(&user);
        if let Some(session) = self.people.sessions.get(self.people.session) {
            state.sessions.insert(user, session.id.clone());
        }
        state.save(&self.config.greeter.state);
    }

    fn failed(&mut self, error: String) {
        self.state.variables.error = error;
        self.state.field.typed = self.secret.count();
        self.state.field.status = Status::Failed;
        self.fail_until =
            Some(Instant::now() + Duration::from_millis(self.config.general.fail_timeout));
        self.redraw();
    }
}

impl Dispatch<WlRegistry, ()> for App {
    fn event(
        app: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        (): &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } => app.global(registry, name, &interface, version, qh),
            wl_registry::Event::GlobalRemove { name } => {
                app.remove_view(name);
                if let Some(at) = app.outputs.iter().position(|o| o.id == name) {
                    let output = app.outputs.remove(at);
                    output.output.release();
                }
                app.seats.retain(|s| s.id != name);
            }
            _ => {}
        }
    }
}

impl App {
    fn global(
        &mut self,
        registry: &WlRegistry,
        name: u32,
        interface: &str,
        version: u32,
        qh: &QueueHandle<Self>,
    ) {
        /// Binds it if it is the wanted one.
        macro_rules! bind {
            ($($field:ident: $type:ty, $most:literal;)*) => {
                $(if interface == <$type>::interface().name && self.globals.$field.is_none() {
                    let version = version.min($most);
                    self.globals.$field = Some(registry.bind::<$type, _, _>(name, version, qh, ()));
                })*
            };
        }
        bind! {
            compositor: WlCompositor, 4;
            shm: WlShm, 1;
            viewporter: WpViewporter, 1;
            fractional: WpFractionalScaleManagerV1, 1;
            cursor_shape: WpCursorShapeManagerV1, 1;
            alpha: WpAlphaModifierV1, 1;
            lock: ExtSessionLockManagerV1, 1;
            layer_shell: ZwlrLayerShellV1, 4;
            xdg_shell: XdgWmBase, 1;
            copy: ExtImageCopyCaptureManagerV1, 1;
            copy_sources: ExtOutputImageCaptureSourceManagerV1, 1;
            screencopy: ZwlrScreencopyManagerV1, 3;
        }
        if interface == WlOutput::interface().name && version >= 3 {
            let output = registry.bind(name, version.min(4), qh, name);
            self.outputs.push(Output {
                id: name,
                output,
                name: OutputName::default(),
                mode: (0, 0),
                scale: 1,
                transform: wl_output::Transform::Normal,
                fractional: None,
                known_size: None,
                done: false,
                view: None,
                prelock: None,
                capture: None,
                desktop: None,
                scene: None,
            });
        } else if interface == wayland_client::protocol::wl_seat::WlSeat::interface().name
            && version >= 5
        {
            let seat = registry.bind(name, version.min(7), qh, name);
            self.seats.push(Seat::new(name, seat));
        }
    }
}

impl Dispatch<WlOutput, u32> for App {
    fn event(
        app: &mut Self,
        _: &WlOutput,
        event: wl_output::Event,
        id: &u32,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        let Some(output) = app.outputs.iter_mut().find(|o| o.id == *id) else {
            return;
        };
        match event {
            wl_output::Event::Name { name } => output.name.name = name,
            wl_output::Event::Description { description } => output.name.description = description,
            wl_output::Event::Scale { factor } => output.scale = factor,
            wl_output::Event::Geometry {
                transform: WEnum::Value(transform),
                ..
            } => output.transform = transform,
            wl_output::Event::Mode {
                flags: WEnum::Value(flags),
                width,
                height,
                ..
            } if flags.contains(wl_output::Mode::Current) => {
                let size = |x: i32| u32::try_from(x).unwrap_or(0);
                output.mode = (size(width), size(height));
                output.known_size = None;
            }
            wl_output::Event::Done => {
                let first = !std::mem::replace(&mut output.done, true);
                if let Some(view) = &mut output.view {
                    view.dirty = true;
                }
                // Plugged in while locked
                if first && app.lock.is_some() {
                    app.show_on_lock(*id, qh);
                } else if first && !app.is_lock() && app.phase == Phase::Locked {
                    app.show_greeter(*id, qh);
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<ExtSessionLockV1, ()> for App {
    fn event(
        app: &mut Self,
        _: &ExtSessionLockV1,
        event: ext_session_lock_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            ext_session_lock_v1::Event::Locked => app.locked(),
            ext_session_lock_v1::Event::Finished => {
                tracing::error!("the compositor doesn't let this lock the screen");
                app.exit = Some(Exit::Refused);
            }
            _ => {}
        }
    }
}

delegate_noop!(App: WlCompositor);
delegate_noop!(App: ExtSessionLockManagerV1);
