//! In front of a compositor: a Wayland client that covers all outputs, and draws with the GPU.

#[cfg(test)]
mod bench;
mod capture;
mod power;
mod seat;
mod shm;
mod surface;

use std::io;
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use greetlock_gl::Gl;
use greetlock_os::LocalTime;
use greetlock_os::process;
use greetlock_render::{Bitmap, cpu};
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
use wayland_protocols::wp::linux_dmabuf::zv1::client::zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1;
use wayland_protocols::wp::presentation_time::client::wp_presentation::WpPresentation;
use wayland_protocols::wp::viewporter::client::wp_viewporter::WpViewporter;
use wayland_protocols::xdg::shell::client::xdg_wm_base::XdgWmBase;
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::ZwlrLayerShellV1;
use wayland_protocols_wlr::output_power_management::v1::client::zwlr_output_power_manager_v1::ZwlrOutputPowerManagerV1;
use wayland_protocols_wlr::screencopy::v1::client::zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1;

use self::power::Power;
use self::seat::{Repeat, Seat};
use self::surface::{Prelock, View};
use super::core::{Auth, Core, IMAGES_TIMEOUT, LAST_TIMEOUT, Message, People, Phase};
use super::hint::Hint;
use super::{Error, Exit, Options, Progress};
use crate::auth::fingerprint;
use crate::mailbox::{Inbox, Mailbox};
use greetlock_display::monitor;
use greetlock_scene::config::{Action, Config, Fade, Mode, Renderer};
use greetlock_scene::images::Decoded;
use greetlock_scene::physical;
use greetlock_scene::scene::{OutputName, Scene, Size};

const CAPTURE_TIMEOUT: Duration = Duration::from_millis(300);
/// After the lock and the fade, for outputs that don't show anything.
const SHOWN_TIMEOUT: Duration = Duration::from_millis(1500);
/// To say whether a file has changed, which takes no time unless its disk hangs.
const FILES_TIMEOUT: Duration = Duration::from_millis(100);

/// Of a display that doesn't say how fast it is. A fast one, so that there is no black frame on it either.
const REFRESH: Duration = Duration::from_millis(7);
/// For the compositor to draw frames with the transparent pixels.
const PRELOCK_TIMEOUT: Duration = Duration::from_millis(50);

enum Painter {
    Gl(Box<Gl>),
    Cpu(cpu::Painter),
}

/// What has to be done before pictures can be shown that weren't there in time.
#[derive(Default)]
struct Arriving {
    /// Still to be uploaded
    pictures: Vec<Rc<Bitmap>>,
    /// To make them ready for
    displays: Vec<u32>,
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
    dmabuf: Option<ZwpLinuxDmabufV1>,
    power: Option<ZwlrOutputPowerManagerV1>,
    presentation: Option<WpPresentation>,
}

struct Output {
    id: u32,
    output: WlOutput,
    name: OutputName,
    mode: (u32, u32),
    millimeters: (u32, u32),
    scale: i32,
    transform: wl_output::Transform,
    /// The time of one frame
    refresh: Duration,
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
    /// The buffer that is in, if it is one of the GPU: can be shown as it is
    desktop_buffer: Option<capture::OnGpu>,
    /// For the view, with what could be drawn ahead of it
    scene: Option<Scene>,
    power: Option<Power>,
}

#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
impl Output {
    /// The compositor's: physical pixels for each logical one.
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

    /// Pixels that are drawn for each unit of the config's sizes.
    fn size_of_things(&self, config: &Config) -> f32 {
        // Without the exact scale more is drawn than the display has, and the compositor makes it smaller
        let drawn = match self.logical_size() {
            Some((width, height)) if self.fractional.is_none() => {
                let drawn = |x: u32| (x as f32 * self.scale()).round() as u32;
                (drawn(width), drawn(height))
            }
            _ => self.mode,
        };
        let size = Some(self.millimeters);
        physical::choose(&config.general, &self.name, drawn, size, self.scale())
    }

    /// In physical pixels, for a logical size or what it will probably be.
    fn size(&self, logical: Option<(u32, u32)>, config: &Config) -> Option<Size> {
        let (width, height) = logical.or_else(|| self.logical_size())?;
        let scale = self.scale();
        let physical = |x: u32| ((x as f32 * scale).round() as u32).max(1);
        Some(Size {
            width: physical(width),
            height: physical(height),
            scale: self.size_of_things(config),
        })
    }
}

pub struct App {
    core: Core,
    relock: bool,
    globals: Globals,
    outputs: Vec<Output>,
    seats: Vec<Seat>,
    lock: Option<ExtSessionLockV1>,
    /// Of a login screen that is a window
    window_size: (u32, u32),
    painter: Painter,
    arriving: Option<Arriving>,
    /// Nothing had come from the compositor yet, so what comes next is from after it
    quiet: Instant,
    /// How often the compositor was asked whether a frame is on the display
    questions: u32,
    repeat: Option<Repeat>,
    /// While the displays are off: the names of those that were there
    off: Option<Vec<String>>,
    /// Tells logind whether the session is locked
    hint: Option<Hint>,
    qh: QueueHandle<App>,
}

pub struct Ui {
    connection: Connection,
    queue: EventQueue<App>,
    inbox: Inbox<Message>,
    listener: Option<UnixListener>,
    files: Option<Watched>,
    app: App,
}

impl Drop for Ui {
    fn drop(&mut self) {
        self.app.forget_desktop();
        self.app.finish_drawing();
    }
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

impl Ui {
    pub fn start(
        mode: Mode,
        options: Options,
        people: People,
        auth: impl FnOnce(Mailbox<Message>) -> Auth,
    ) -> Result<Self, Error> {
        let (mailbox, inbox) = Mailbox::new()?;
        let auth = auth(mailbox.clone());
        // The compositor may want to know who this is, and look as soon as somebody connects. It has done so once it
        // answers. There is nothing secret in memory yet
        let connection = process::with_open_proc(|| {
            let connection = Connection::connect_to_env()?;
            connection.roundtrip()?;
            Ok::<_, Error>(connection)
        })?;
        if let Ok(compositor) = process::peer_pid(connection.as_fd()) {
            (options.progress)(Progress::Connected(compositor));
        }
        Self::on(connection, mode, options, people, auth, (mailbox, inbox))
    }

    fn on(
        connection: Connection,
        mode: Mode,
        options: Options,
        people: People,
        auth: Auth,
        (mailbox, inbox): (Mailbox<Message>, Inbox<Message>),
    ) -> Result<Self, Error> {
        let mut queue = connection.new_event_queue();
        let qh = queue.handle();
        let _registry = connection.display().get_registry(&qh, ());

        let mut core = Core::new(
            mode,
            options.config,
            options.waits,
            people,
            auth,
            options.progress,
            mailbox,
        );
        if core.is_lock() && !options.relock {
            core.fade = core.config.lock.fade;
        }
        let mut app = App {
            core,
            relock: options.relock,
            globals: Globals::default(),
            outputs: Vec::new(),
            seats: Vec::new(),
            lock: None,
            window_size: (0, 0),
            painter: Painter::Cpu(cpu::Painter::default()),
            arriving: None,
            quiet: Instant::now(),
            questions: 0,
            repeat: None,
            off: None,
            hint: None,
            qh,
        };
        queue.roundtrip(&mut app)?;
        // The names, sizes and scales of the outputs
        queue.roundtrip(&mut app)?;
        app.check_globals()?;
        app.start_painter(&connection)?;

        let listener = options.requests;
        if let Some(listener) = &listener {
            listener.set_nonblocking(true)?;
        }
        // Who locks right away has just read them
        let files = options.waits.then(|| Watched::new(options.files));
        let mut ui = Self {
            connection,
            queue,
            inbox,
            listener,
            files,
            app,
        };
        ui.app.core.start_commands();
        ui.app.core.select_user(ui.app.core.people.selected);
        ui.app.core.look_for_sessions();
        Ok(ui)
    }

    pub fn run(mut self) -> Result<Exit, Error> {
        let result = self.show();
        self.app.core.secret.clear();
        // The process ends now. Taking apart what EGL and the connection share is only a chance to crash
        std::mem::forget(self);
        result
    }

    fn show(&mut self) -> Result<Exit, Error> {
        if matches!(self.app.painter, Painter::Gl(_)) {
            self.app.core.watch_power_for_backgrounds();
        }
        self.app.core.watch_power_for_cursor();
        if self.app.core.phase == Phase::Standby {
            self.stand_by()?;
        } else {
            self.app.core.warm_up_images();
            self.begin()?;
        }
        loop {
            let deadline = self.app.deadline(Instant::now());
            self.wait(deadline)?;
            if self.app.core.phase == Phase::Standby && self.is_asked() {
                if self.files.as_ref().is_some_and(Watched::have_changed) {
                    return Ok(Exit::LockAgain);
                }
                self.begin()?;
            }
            let now = Instant::now();
            self.app.tick(now);
            self.app.turn_displays();
            if let Some(exit) = self.app.core.exit {
                self.flush()?;
                return self.end(exit);
            }
            if self.app.core.phase != Phase::Standby {
                if matches!(self.app.core.phase, Phase::Leaving(_)) {
                    self.app.say_unlocked();
                }
                self.app.take_in(now)?;
                self.app.render(now, &self.queue.handle())?;
                if self.app.core.is_lock() {
                    self.flush()?;
                    self.app.prepare_fade(now)?;
                }
            }
        }
    }

    /// Makes ready what can be, until somebody asks.
    fn stand_by(&mut self) -> Result<(), Error> {
        self.app.warm_up(Instant::now())?;
        self.app.prepare_captures();
        // With them the exact sizes are known, and nothing is seen of them
        let qh = self.queue.handle();
        for id in self.app.ids() {
            self.app.add_prelock(id, &qh);
        }
        Ok(())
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
        (self.app.core.progress)(Progress::Asked);
        if self.app.core.is_lock() {
            process::outlive_parent();
        }
        self.app.core.phase = Phase::Locking;
        self.app.core.start_backgrounds();
        self.app.core.repeat_commands(Instant::now());
        self.app.core.accept(self.listener.as_ref());
        let qh = self.queue.handle();
        let ids = self.app.ids();
        self.app.core.state.time = LocalTime::now();
        // The last one may have crashed while they were off. On the login screen nobody else could have wanted that
        if self.app.relock || !self.app.core.is_lock() {
            self.app.light_displays();
        }

        if !self.app.core.is_lock() {
            self.wait_until(Instant::now() + IMAGES_TIMEOUT, |app| {
                !app.core.images.are_loading()
            })?;
            for id in ids {
                self.app.show_greeter(id, &qh);
            }
            self.app.core.start();
            self.app.core.watch_turns();
            return Ok(());
        }

        if !self.app.relock {
            for id in &ids {
                self.app.add_prelock(*id, &qh);
            }
            // One frame after the other from now on, so that it is known when the compositor draws
            self.app.request_prelock_frames(&qh);
            if self.app.core.wants_desktop() {
                for id in &ids {
                    self.app.start_capture(*id, &qh);
                }
            }
            // The images are decoded and the desktop is copied meanwhile
            self.flush()?;
            self.app.compile_shaders()?;
            let images = |app: &App| !app.core.images.are_loading();
            self.wait_until(Instant::now() + IMAGES_TIMEOUT, images)?;
            tracing::debug!("the images are there");
            let captures = |app: &App, how: fn(&capture::Capture) -> bool| {
                app.outputs
                    .iter()
                    .filter_map(|o| o.capture.as_ref())
                    .all(how)
            };
            self.wait_until(Instant::now() + CAPTURE_TIMEOUT, |app| {
                captures(app, capture::Capture::is_requested)
            })?;
            tracing::debug!("pictures of the desktop are asked for");
            self.flush()?;
            self.app.warm_up(Instant::now())?;
            self.wait_until(Instant::now() + CAPTURE_TIMEOUT, |app| {
                captures(app, capture::Capture::is_over)
            })?;
            self.app.finish_captures();
            tracing::debug!("the desktop is captured");
        }
        for id in &ids {
            self.app.add_view(*id, &qh);
            if !self.app.starts_with_desktop(*id, Instant::now(), &qh) {
                self.app.draw_ahead(*id, Instant::now())?;
            }
        }
        tracing::debug!("the first pictures are on their way");
        // The desktop stays there until the first picture if the compositor fades, however long that takes
        if self.app.core.fade != Fade::Compositor {
            self.wait_for_a_frame()?;
        }
        tracing::debug!("asking for the lock");
        let manager = self.app.globals.lock.as_ref();
        let manager = manager.ok_or(Error::Unsupported("ext-session-lock"))?;
        // Before, since nothing can be said any more if it crashes
        (self.app.core.progress)(Progress::Requested);
        self.app.lock = Some(manager.lock(&qh, ()));
        for id in self.app.ids() {
            self.app.show_on_lock(id, &qh);
        }
        Ok(())
    }

    /// Until there is enough time to show the first pictures before the compositor draws the next frame, which would be black
    /// without them.
    fn wait_for_a_frame(&mut self) -> Result<(), Error> {
        // Those that the compositor drew itself are there
        let mut views = self.app.outputs.iter().filter_map(|o| o.view.as_ref());
        if views.any(|view| view.first.is_none()) {
            self.app.finish_drawing();
        }
        tracing::debug!("the first pictures are drawn");
        let deadline = Instant::now() + PRELOCK_TIMEOUT;
        self.wait_until(deadline, |app| {
            let now = Instant::now();
            app.outputs.iter().all(|output| {
                let prelock = output.prelock.as_ref();
                prelock.is_none_or(|p| p.has_time(now, output.refresh))
            })
        })
    }

    fn end(&mut self, exit: Exit) -> Result<Exit, Error> {
        if matches!(exit, Exit::Done | Exit::LockAgain) && self.app.core.is_lock() {
            // A display that somebody else turned off may have to be turned on
            if self.app.is_asking() {
                self.queue.roundtrip(&mut self.app)?;
            }
            if let Some(lock) = self.app.lock.take() {
                lock.unlock_and_destroy();
            }
            // Leaving before the compositor got it would keep the screen locked
            self.queue.roundtrip(&mut self.app)?;
            (self.app.core.progress)(Progress::Unlocked);
            self.app.say_unlocked();
            if let Some(hint) = self.app.hint.take() {
                hint.end();
            }
        } else if self.app.core.mode == Mode::Greeter && matches!(exit, Exit::Done | Exit::Session)
        {
            if exit == Exit::Session {
                self.app.core.forget_for_last();
                let shown = self.draw_last().unwrap_or_else(|error| {
                    tracing::warn!("can't draw the last picture: {error}");
                    false
                });
                self.app.core.hand_over(shown);
            }
            self.end_compositor()?;
        }
        Ok(exit)
    }

    /// The login screen without what was typed. Whether it is on all displays.
    fn draw_last(&mut self) -> Result<bool, Error> {
        let all = |app: &App, how: fn(&View) -> bool| {
            let mut views = app.outputs.iter().filter_map(|o| o.view.as_ref());
            views.all(how)
        };
        let qh = self.queue.handle();
        self.app.start_scenes_over();
        self.app.render(Instant::now(), &qh)?;
        self.wait_until(Instant::now() + LAST_TIMEOUT, |app| {
            all(app, View::is_answered)
        })?;
        Ok(all(&self.app, View::is_complete))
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
        let (wayland, no_pam, said, asked) = {
            let connection = guard.connection_fd();
            let nothing = self.inbox.fd();
            let (pam, conversation): (BorrowedFd, _) = match &self.app.core.auth {
                Auth::Pam(pam) => (pam.process(), pam.conversation().unwrap_or(nothing)),
                Auth::Greetd(_) => (nothing, nothing),
            };
            // While it fades out, a request is for the next lock screen
            let listener = self
                .listener
                .as_ref()
                .filter(|_| !matches!(self.app.core.phase, Phase::Leaving(_)))
                .map_or(nothing, AsFd::as_fd);
            let mut polls = [connection, nothing, pam, conversation, listener]
                .map(|fd| PollFd::from_borrowed_fd(fd, PollFlags::IN));
            // What is there already may have come long ago, while something was drawn. What has to be waited for comes now
            let locking = self.app.core.phase == Phase::Locking;
            let there = locking
                && rustix::event::poll(&mut polls, Some(&Timespec::default())).is_ok_and(|n| n > 0);
            if !there {
                match rustix::event::poll(&mut polls, timeout.as_ref()) {
                    Ok(_) | Err(rustix::io::Errno::INTR) => {}
                    Err(error) => return Err(Error::Io(error.into())),
                }
                self.app.quiet = Instant::now();
            }
            let [wayland, _, no_pam, said, asked] = polls.map(|p| !p.revents().is_empty());
            (wayland, no_pam, said, asked)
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
            let warms_up =
                self.app.core.phase == Phase::Standby && matches!(message, Message::Image(_));
            match message {
                Message::Image(decoded) if self.app.is_shown() => self.app.arrives(decoded),
                message => self.app.core.message(message),
            }
            if warms_up && let Err(error) = self.app.warm_up(Instant::now()) {
                tracing::warn!("{error}");
            }
        }
        // Also true for `inbox`, which stands in for those that aren't there
        if let Auth::Pam(pam) = &mut self.app.core.auth {
            // Without it nobody gets in any more: ends this process, and the next one starts a new one
            if no_pam {
                return Err(Error::Io(io::Error::other("the process of PAM is gone")));
            }
            if said && let Some(event) = pam.event() {
                self.app.core.auth_event(event);
            }
        }
        if asked && !matches!(self.app.core.phase, Phase::Standby | Phase::Leaving(_)) {
            self.app.core.accept(self.listener.as_ref());
        }
        Ok(())
    }
}

/// The files that a lock screen in standby was made from. A thread looks at them: one may be on a disk that doesn't answer,
/// and that must not keep the screen from locking.
struct Watched {
    ask: mpsc::Sender<()>,
    changed: mpsc::Receiver<bool>,
}

impl Watched {
    fn new(files: Vec<PathBuf>) -> Self {
        let (ask, asked) = mpsc::channel();
        let (answer, changed) = mpsc::channel();
        std::thread::spawn(move || {
            let modified = |file: &PathBuf| std::fs::metadata(file).ok()?.modified().ok();
            let times = || files.iter().map(modified).collect::<Vec<_>>();
            let then = times();
            for () in asked {
                let _ = answer.send(times() != then);
            }
        });
        Self { ask, changed }
    }

    fn have_changed(&self) -> bool {
        let _ = self.ask.send(());
        self.changed
            .recv_timeout(FILES_TIMEOUT)
            .unwrap_or_else(|_| {
                tracing::warn!("a disk doesn't answer: locking with what was read before");
                false
            })
    }
}

impl App {
    /// Of the desktop. One that locks again after a crash can't: there is another lock screen's in front of it.
    fn takes_pictures(&self) -> bool {
        self.core.is_lock() && !self.relock && self.core.wants_desktop()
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
        match self.core.mode {
            Mode::Lock if globals.lock.is_none() => {
                return Err(Error::Unsupported("ext-session-lock"));
            }
            Mode::Greeter if globals.layer_shell.is_none() && globals.xdg_shell.is_none() => {
                return Err(Error::Unsupported("wlr-layer-shell or xdg-shell"));
            }
            _ => {}
        }
        if self.globals.power.is_none() && self.core.displays.go_off() {
            tracing::info!(
                "the compositor lets nobody turn the displays off (no wlr-output-power-management)"
            );
            self.core.displays.never();
        }
        if self.core.fade == Fade::Compositor && self.globals.alpha.is_none() {
            tracing::warn!("the compositor can't fade surfaces (no alpha-modifier)");
            self.core.fade = Fade::None;
        }
        Ok(())
    }

    fn start_painter(&mut self, connection: &Connection) -> Result<(), Error> {
        let wanted = self.core.config.general.renderer;
        if wanted == Renderer::Cpu {
            self.core.use_stills();
            return Ok(());
        }
        match Gl::new(connection) {
            Ok(gl) => self.painter = Painter::Gl(Box::new(gl)),
            Err(error) if wanted == Renderer::Auto => {
                tracing::warn!("drawing without the GPU: {error}");
                self.core.use_stills();
            }
            Err(error) => return Err(error.into()),
        }
        Ok(())
    }

    // Time

    /// All displays show it, without the desktop behind it. One that is off never does, and isn't waited for.
    fn is_complete(&self, now: Instant) -> bool {
        let mut views = self.outputs.iter().filter_map(|o| o.view.as_ref());
        let fade = Duration::from_millis(self.core.config.animation.fade_in.ms.into());
        let late = self
            .core
            .locked_at
            .is_some_and(|locked| now > locked + fade + SHOWN_TIMEOUT);
        late || self.core.shown.is_some() && views.all(View::is_complete)
    }

    /// When the loop has something to do even if nothing happens.
    fn deadline(&self, now: Instant) -> Option<Instant> {
        if self.core.phase == Phase::Standby {
            return None;
        }
        let mut views = self.outputs.iter().filter_map(|o| o.view.as_ref());
        let fading = !self.core.said_shown || views.any(|v| v.shows_desktop);
        let shown = fading.then(|| now + Duration::from_millis(20));
        let repeat = self.repeat.as_ref().map(|r| r.next);
        let views = self.outputs.iter().filter_map(|o| o.view.as_ref());
        let background = views.filter_map(View::next_background).min();
        let arriving = self.arriving.as_ref().map(|_| now);
        let times = [
            self.core.deadline(self.is_seen()),
            shown,
            repeat,
            background,
            arriving,
        ];
        times.into_iter().flatten().min()
    }

    fn ids(&self) -> Vec<u32> {
        self.outputs.iter().map(|o| o.id).collect()
    }

    fn is_shown(&self) -> bool {
        self.outputs.iter().any(|o| o.view.is_some())
    }

    /// Whether another picture would get to any display. One that is off doesn't ask for more after the last one.
    fn is_seen(&self) -> bool {
        let mut views = self.outputs.iter().filter_map(|o| o.view.as_ref());
        !self.core.displays.are_off() && views.any(|view| !view.waiting)
    }

    fn arrives(&mut self, decoded: Decoded) {
        let Some(bitmap) = self.core.images.arrives(decoded) else {
            self.core.redraw();
            return;
        };
        let arriving = self.arriving.get_or_insert_default();
        arriving.pictures.push(bitmap);
        arriving.displays = self.outputs.iter().map(|o| o.id).collect();
    }

    fn tick(&mut self, now: Instant) {
        if self.core.phase != Phase::Standby {
            self.repeat_keys(now);
        }
        let seen = self.is_seen();
        let views = self.outputs.iter().filter_map(|o| o.view.as_ref());
        self.core.tick(now, seen, views.map(|view| &view.scene));
        if self.core.phase == Phase::Locked && !self.core.said_shown && self.is_complete(now) {
            self.core.say_shown();
            if !self.core.needs_desktop_again() {
                self.forget_desktop();
            }
        }
    }

    /// Before any of the desktop is seen: who takes the displays now, and leaves the last picture there for somebody else,
    /// goes by what logind says.
    fn say_unlocked(&mut self) {
        if let Some(hint) = &mut self.hint {
            hint.say_unlocked();
        }
    }

    /// The compositor shows nothing of the desktop any more.
    fn locked(&mut self) {
        if self.core.phase != Phase::Locking {
            return;
        }
        self.core.start();
        self.core.watch_turns();
        (self.core.progress)(Progress::Locked);
        for output in &mut self.outputs {
            output.prelock = None;
        }
        self.hint = Some(Hint::start());
        if self.core.config.lock.fingerprint {
            fingerprint::start(self.core.mailbox.clone(), Message::Fingerprint);
        }
        tracing::info!("locked");
    }

    // Keys and clicks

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

    /// The pointer is there now, or not on the surface any more.
    fn point(&mut self, surface: &WlSurface, at: Option<(f64, f64)>) {
        let mut outputs = self.outputs.iter_mut();
        let Some(output) = outputs.find(|o| o.view.as_ref().is_some_and(|v| v.surface == *surface))
        else {
            return;
        };
        let scale = f64::from(output.scale());
        if let Some(view) = &mut output.view {
            #[allow(clippy::cast_possible_truncation)]
            let at = at.map(|(x, y)| ((x * scale) as f32, (y * scale) as f32));
            view.dirty |= view.scene.point(at);
        }
    }

    fn click(&mut self, surface: &WlSurface, x: f64, y: f64) {
        let action = self.action_at(surface, x, y);
        self.core.click(action);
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
                app.forget_desktop_of(Some(name));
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
            power: ZwlrOutputPowerManagerV1, 1;
            presentation: WpPresentation, 1;
        }
        // Only what is needed, so that a compositor can refuse a lock screen that never looks at the desktop to do so
        if self.takes_pictures() {
            bind! {
                copy: ExtImageCopyCaptureManagerV1, 1;
                copy_sources: ExtOutputImageCaptureSourceManagerV1, 1;
                screencopy: ZwlrScreencopyManagerV1, 3;
                dmabuf: ZwpLinuxDmabufV1, 4;
            }
        }
        if interface == WlOutput::interface().name && version >= 3 {
            let output = registry.bind(name, version.min(4), qh, name);
            self.outputs.push(Output {
                id: name,
                output,
                name: OutputName::default(),
                mode: (0, 0),
                millimeters: (0, 0),
                scale: 1,
                transform: wl_output::Transform::Normal,
                refresh: REFRESH,
                fractional: None,
                known_size: None,
                done: false,
                view: None,
                prelock: None,
                capture: None,
                desktop: None,
                desktop_buffer: None,
                scene: None,
                power: None,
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
        connection: &Connection,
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
                physical_width,
                physical_height,
                ..
            } => {
                output.transform = transform;
                let size = |x: i32| u32::try_from(x).unwrap_or(0);
                output.millimeters = (size(physical_width), size(physical_height));
            }
            wl_output::Event::Mode {
                flags: WEnum::Value(flags),
                width,
                height,
                refresh,
            } if flags.contains(wl_output::Mode::Current) => {
                let size = |x: i32| u32::try_from(x).unwrap_or(0);
                // Times in 1000 s
                let refresh = u64::try_from(refresh).ok().filter(|r| *r > 0);
                output.refresh = refresh.map_or(REFRESH, |refresh| {
                    Duration::from_nanos(1_000_000_000_000 / refresh)
                });
                output.mode = (size(width), size(height));
                output.known_size = None;
            }
            wl_output::Event::Done => {
                let first = !std::mem::replace(&mut output.done, true);
                if first {
                    let OutputName {
                        name, description, ..
                    } = &output.name;
                    output.name.monitor = monitor::name(name, description);
                }
                if let Some(view) = &mut output.view {
                    view.dirty = true;
                }
                // Plugged in while locked
                if first && app.lock.is_some() {
                    app.show_on_lock(*id, qh);
                    // The compositor has something to do meanwhile
                    let _ = connection.flush();
                    if let Err(error) = app.prepare_view(*id, Instant::now()) {
                        tracing::warn!("can't draw ahead for a new display: {error}");
                    }
                    app.display_came(*id);
                } else if first && app.core.phase == Phase::Standby && !app.relock {
                    app.add_prelock(*id, qh);
                } else if first && !app.core.is_lock() && app.core.phase == Phase::Locked {
                    app.show_greeter(*id, qh);
                    app.display_came(*id);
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
                app.core.exit = Some(Exit::Refused);
            }
            _ => {}
        }
    }
}

delegate_noop!(App: WlCompositor);
delegate_noop!(App: ExtSessionLockManagerV1);
