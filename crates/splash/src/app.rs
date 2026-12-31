//! The splash: one loop around the displays, the keyboards, who asks for a password, and who tells it something.

mod asking;
pub mod log;
mod news;
mod requests;

use std::io;
use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, Instant};

use greetlock_display::{Action, Cards, Devices, Event, Open, Scales, Uevents};
use greetlock_keys::{Key, Keys};
use greetlock_os::LocalTime;
use greetlock_os::mailbox::{Inbox, Mailbox};
use greetlock_os::process;
use greetlock_render::cpu::Painter;
use greetlock_render::text::Fonts;
use greetlock_scene::config::{Config, ConsolePrompt, Mode, SCREENSHOT, Stage};
use greetlock_scene::images::{Decoded, Images};
use greetlock_scene::manifest::{self, Manifest};
use greetlock_scene::scene::{Field, Motion, OutputName, Scene, State, Status, Tools};
use greetlock_scene::template::Variables;
use greetlock_secret::Secret;
use rustix::event::{PollFd, PollFlags, Timespec};

use crate::console_prompt;
use crate::control::Control;
use crate::gpu::Gpu;
use crate::journal::Journal;
use crate::keyboards::{Keyboards, Pressed};
use crate::prompts::{self, Prompt, Prompts};
use crate::protocol;
use crate::systemd::Systemd;
use crate::times::{self, Times};
use asking::Answered;
use news::News;

/// Displays that don't say when they show a picture get no more than this.
const FRAME: Duration = Duration::from_millis(8);
/// How long the backgrounds take to get going when the machine shuts down, which is soon over.
const SHUTDOWN_EASE: Duration = Duration::from_millis(500);

/// The last virtual terminal, which nobody uses and where logind starts no login.
const TERMINAL: u32 = 63;
/// How long a desktop may take to let go of the screen.
const PATIENCE: Duration = Duration::from_secs(2);

/// Without its pictures the splash is there after this, and they come later.
const PICTURES: Duration = Duration::from_secs(1);

/// The most that the config can have it wait for the graphics card's driver: somebody may have to type a passphrase.
const DRIVER: Duration = Duration::from_secs(30);

/// How soon it looks again for displays that a card doesn't have yet.
const AGAIN: Duration = Duration::from_millis(50);

/// What systemd takes this signal for.
const POWER_OFF: i32 = 4;

struct View {
    scene: Scene,
    drawn: Option<Instant>,
}

/// What is on a new display.
fn view(config: &Rc<Config>) -> impl FnMut(&OutputName) -> View {
    |output| View {
        scene: Scene::new(config, Mode::Splash, output),
        drawn: None,
    }
}

pub struct App {
    config: Rc<Config>,
    cards: Cards<View>,
    keyboards: Keyboards,
    uevents: Uevents,
    control: Control,
    systemd: Systemd,
    times: Times,
    news: News,
    /// The next list of jobs is the first one of the real system
    real_system: bool,
    /// The root has changed
    in_real_system: bool,
    prompts: Prompts,
    /// Those of the clients of the socket, the oldest first
    questions: Vec<Prompt>,
    /// How many there ever were
    asked: usize,
    /// The one that is on the screen
    prompt: Option<Prompt>,
    answered: Vec<Answered>,
    secret: Secret,
    /// Somebody wants to see what they type
    reveal: bool,
    /// The journal is on the screen
    log: Option<Journal>,
    lines: log::Lines,
    state: State,
    /// When a failure has been shown long enough
    failed_until: Option<Instant>,
    fonts: Fonts,
    images: Images,
    /// Those that were read
    pictures: Inbox<Decoded>,
    /// Nothing is drawn until all of them are there, but no longer than this
    patience: Instant,
    painter: Painter,
    phase: Phase,
    watchdog: Option<Watchdog>,
    /// Set while systemd doesn't ask on the console
    held: Option<Held>,
    /// Until when the firmware's picture is left alone, as the graphics card's driver may still come
    driver_until: Option<Instant>,
    /// When to look for displays without being told of any
    look_again: Option<Instant>,
    gpu: GpuState,
}

/// Only while shutting down.
enum GpuState {
    Off,
    /// The first picture comes without it, which takes no time
    Wanted,
    On(Box<Gpu>),
}

impl GpuState {
    fn draws(&self, output: &str) -> bool {
        matches!(self, Self::On(gpu) if gpu.draws(output))
    }

    /// From one picture of an output to the next.
    fn every(&self, output: &str) -> Duration {
        match self {
            Self::On(gpu) if gpu.draws(output) => gpu.every,
            _ => FRAME,
        }
    }
}

#[derive(Default)]
struct Held {
    /// Since when there is a question that no display shows
    unseen: Option<Instant>,
}

/// systemd ends the splash if it doesn't hear from it, see `sd_watchdog_enabled(3)`.
struct Watchdog {
    every: Duration,
    next: Instant,
}

impl Watchdog {
    /// Twice as often as systemd asks for.
    fn new() -> Option<Self> {
        let asked = std::env::var("WATCHDOG_USEC").ok()?.parse().ok()?;
        Some(Self {
            every: Duration::from_micros(asked) / 2,
            next: Instant::now(),
        })
    }

    fn tell(&mut self, now: Instant) {
        if now >= self.next {
            crate::notify("WATCHDOG=1");
            self.next = now + self.every;
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Shown,
    /// Somebody else may draw. The last picture stays as long as the cards are open
    Inactive,
    Over,
}

/// The one that `greetlock splash-image` has compiled. Never fails: a splash that doesn't come can't ask for a passphrase.
fn config(file: &Path) -> Config {
    let read = std::fs::read(file)
        .map_err(|error| error.to_string())
        .and_then(|bytes| Config::from_compiled(&bytes).map_err(|error| error.to_string()));
    read.unwrap_or_else(|error| {
        tracing::error!("{}: {error}", file.display());
        tracing::warn!("using the built-in config");
        let built_in = include_bytes!(concat!(env!("OUT_DIR"), "/built_in"));
        Config::from_compiled(built_in).unwrap_or_default()
    })
}

impl App {
    /// `shutdown` is where `greetlock splash-image` has put what it needs when it takes the screen from a desktop. In the
    /// initramfs that is `/`.
    pub fn new(shutdown: Option<&Path>) -> io::Result<Self> {
        let root = shutdown.unwrap_or(Path::new("/"));
        let files = root.join(manifest::DIRECTORY.trim_start_matches('/'));
        let config = Rc::new(config(&files.join("config")));
        let manifest = Manifest::load(&files);
        let scales = Scales {
            config: config.general.clone(),
            known: manifest.display.clone(),
        };
        let stills = manifest.still.clone();
        manifest.use_fonts(root);
        let file = |name: &str| std::fs::read(files.join(name));
        let mut keys = Keys::with_compose(file("compose").ok().as_deref());
        let keymap = file("keymap").ok().and_then(|k| String::from_utf8(k).ok());
        if !keymap.is_some_and(|keymap| keys.set_keymap(keymap)) {
            // The console's prompt can still be typed into, as long as the keyboards aren't taken away from it
            return Err(io::Error::other("there is no keymap that can be used"));
        }
        // First listen and then look, so that nothing falls in between
        let uevents = Uevents::new()?;
        let control = Control::new(protocol::SOCKET)?;
        let prompts = Prompts::watch(Path::new(prompts::DIRECTORY))?;
        let devices = Rc::new(Devices::new()?);
        let mut times = Times::default();
        times.learn(Path::new(times::FILE));
        let (mailbox, pictures) = Mailbox::new()?;
        let in_real_system = !Path::new("/etc/initrd-release").exists();
        let mut app = Self {
            cards: Cards::new(devices.clone(), scales)?,
            keyboards: Keyboards::new(devices.clone(), keys, !in_real_system),
            uevents,
            control,
            systemd: Systemd::new()?,
            times,
            news: News::default(),
            real_system: false,
            in_real_system,
            prompts,
            questions: Vec::new(),
            asked: 0,
            prompt: None,
            answered: Vec::new(),
            secret: Secret::new(),
            reveal: false,
            log: None,
            lines: log::Lines::default(),
            state: State {
                variables: Variables::default(),
                commands: vec![String::new(); config.label.len()],
                field: Field {
                    hidden: true,
                    ..Field::default()
                },
                stage: Stage::Idle,
                people: Vec::new(),
                selected: 0,
                progress: None,
                time: LocalTime::now(),
                motion: Motion::default(),
            },
            failed_until: None,
            fonts: Fonts::new(manifest::find),
            images: Images::within(&config.general, root.into(), move |decoded| {
                mailbox.send(decoded);
            }),
            pictures,
            patience: Instant::now() + PICTURES,
            painter: Painter::default(),
            phase: Phase::Shown,
            watchdog: Watchdog::new(),
            held: None,
            driver_until: None,
            look_again: None,
            gpu: if shutdown.is_some() {
                GpuState::Wanted
            } else {
                GpuState::Off
            },
            config,
        };
        app.read_pictures();
        if shutdown.is_some() {
            take_screen(&devices)?;
        } else if app.config.splash.wait_for_driver > 0 {
            let patience = Duration::from_secs(app.config.splash.wait_for_driver.into());
            app.driver_until = Some(Instant::now() + patience.min(DRIVER));
            app.cards.skip_firmware = true;
        }
        app.find_displays();
        app.look_for_late_displays(Instant::now());
        app.keys_changed();
        app.next_prompt();
        app.keep_keys();
        if shutdown.is_some() {
            // What was on the screen until now may go once this is there
            while app.is_waiting(Instant::now()) {
                app.wait()?;
            }
            app.show_news(Instant::now());
            app.draw();
        }
        app.images.use_stills(stills);
        Ok(app)
    }

    /// Turns systemd's prompt on the console off, if the config wants that.
    pub fn hold_console_prompt(&mut self) {
        if self.config.splash.console_prompt == ConsolePrompt::Always {
            return;
        }
        match console_prompt::hold() {
            Ok(()) => self.held = Some(Held::default()),
            Err(error) => tracing::warn!("the console asks as well: {error}"),
        }
    }

    /// Ends the splash if somebody has to answer and can't see that, so that the console asks.
    fn look_for_a_display(&mut self, now: Instant) -> io::Result<()> {
        let nowhere = self.phase == Phase::Shown
            && self.driver_until.is_none()
            && self.prompt.is_some()
            && self.cards.screens().next().is_none();
        let Some(held) = &mut self.held else {
            return Ok(());
        };
        if !nowhere {
            held.unseen = None;
            return Ok(());
        }
        let since = *held.unseen.get_or_insert(now);
        if now.duration_since(since) >= console_prompt::UNSEEN {
            return Err(io::Error::other("no display shows the question"));
        }
        Ok(())
    }

    /// Until somebody says that it is over.
    pub fn run(&mut self) -> io::Result<()> {
        while self.phase != Phase::Over {
            let now = Instant::now();
            if let Some(watchdog) = &mut self.watchdog {
                watchdog.tell(now);
            }
            self.look_for_a_display(now)?;
            if self.phase == Phase::Shown {
                self.draw();
                if matches!(self.gpu, GpuState::Wanted) {
                    self.start_gpu();
                }
            }
            self.wait()?;
        }
        Ok(())
    }

    fn start_gpu(&mut self) {
        let started = Instant::now();
        let gpu = Gpu::new(&self.config, &self.cards);
        if gpu.is_some() {
            tracing::info!("the backgrounds move after {:?}", started.elapsed());
        }
        self.gpu = gpu.map_or(GpuState::Off, |gpu| GpuState::On(Box::new(gpu)));
        self.redraw();
    }

    fn wait(&mut self) -> io::Result<()> {
        let now = Instant::now();
        let next = self.next_wake(now).into_iter().chain(self.next_duty(now));
        let timeout = next.min().map(|left| {
            Timespec::try_from(left + Duration::from_micros(500)).unwrap_or(Timespec {
                tv_sec: 1,
                tv_nsec: 0,
            })
        });
        let events = PollFlags::IN;
        let mut fds = vec![
            PollFd::new(&self.uevents, events),
            PollFd::new(&self.prompts, events),
            PollFd::new(&self.control, events),
            PollFd::from_borrowed_fd(self.pictures.fd(), events),
            PollFd::from_borrowed_fd(self.cards.answers(), events),
        ];
        fds.extend(self.systemd.poll_fds());
        let first_journal = fds.len();
        let journals = self.journals().filter_map(Journal::fd);
        fds.extend(journals.map(|fd| PollFd::from_borrowed_fd(fd, events)));
        let first_card = fds.len();
        fds.extend(
            self.cards
                .fds()
                .map(|fd| PollFd::from_borrowed_fd(fd, events)),
        );
        let first_keyboard = fds.len();
        fds.extend(
            self.keyboards
                .fds()
                .map(|fd| PollFd::from_borrowed_fd(fd, events)),
        );
        let first_process = fds.len();
        fds.extend(
            self.answered
                .iter()
                .map(|a| PollFd::new(&a.process, events)),
        );
        match rustix::event::poll(&mut fds, timeout.as_ref()) {
            Ok(_) | Err(rustix::io::Errno::INTR) => {}
            Err(error) => return Err(error.into()),
        }
        let ready: Vec<bool> = fds.iter().map(|fd| !fd.revents().is_empty()).collect();
        drop(fds);
        let is_ready = |index: usize| ready.get(index).copied().unwrap_or(false);

        for (index, card) in self.cards.cards.iter_mut().enumerate() {
            if is_ready(first_card + index) {
                card.read();
            }
        }
        // From the last one, as one that is gone leaves its place to the last one
        for index in (first_keyboard..first_process)
            .rev()
            .filter(|i| is_ready(*i))
        {
            while let Some(pressed) = self.keyboards.read(index - first_keyboard) {
                self.pressed(&pressed);
            }
            self.keys_changed();
        }
        for index in (first_process..ready.len()).rev().filter(|i| is_ready(*i)) {
            self.checked(index - first_process);
        }
        if (first_journal..first_card).any(is_ready) {
            self.read_journals();
        }
        if is_ready(3) {
            while let Some(decoded) = self.pictures.next() {
                self.images.loaded(decoded);
                self.redraw();
            }
        }
        if is_ready(4) {
            let active = self.phase == Phase::Shown;
            self.cards.answered(active, &mut view(&self.config));
        }
        if is_ready(1) {
            self.next_prompt();
        }
        // Before the requests, which depend on it
        if is_ready(5)
            || is_ready(6)
            || self
                .systemd
                .next_wake()
                .is_some_and(|at| at <= Instant::now())
        {
            self.read_systemd();
        }
        if is_ready(2) {
            for asked in self.control.read() {
                self.asked(asked);
            }
            self.next_prompt();
        }
        if is_ready(0) {
            while let Some(event) = self.uevents.next() {
                self.device(event);
            }
        }
        self.time_passed(Instant::now());
        Ok(())
    }

    /// Nobody else gets the keys while there is a question or its answer is checked. In the initramfs always: a password
    /// can be typed before the question is there, and nobody else needs a keyboard.
    fn keep_keys(&mut self) {
        let asks = self.prompt.is_some() || !self.answered.is_empty();
        self.keyboards.keep(asks || !self.in_real_system);
    }

    fn next_wake(&mut self, now: Instant) -> Option<Duration> {
        let news = self.next_news().map(|at| at.saturating_duration_since(now));
        if self.phase != Phase::Shown {
            return news;
        }
        let waiting = self.is_waiting(now);
        let failure = self
            .failed_until
            .map(|at| at.saturating_duration_since(now));
        let prompt = self.prompt.as_ref().and_then(Prompt::left);
        let time = &self.state.time;
        let screens = self.cards.cards.iter().flat_map(|card| &card.screens);
        let screens = screens.filter_map(|screen| {
            let clock = screen.content.scene.next_change(time);
            let frame = screen.is_ready().then(|| {
                let drawn = screen.content.drawn;
                if waiting {
                    return self.patience.saturating_duration_since(now);
                }
                drawn.map_or(Duration::ZERO, |at| {
                    (at + self.gpu.every(&screen.name.name)).saturating_duration_since(now)
                })
            });
            // The log has none
            let blink = screen.content.scene.next_blink();
            let blink = blink
                .filter(|_| self.log.is_none() && !screen.stale)
                .map(|at| at.saturating_duration_since(now));
            [clock, frame, blink].into_iter().flatten().min()
        });
        screens.chain(failure).chain(prompt).chain(news).min()
    }

    /// For what has to happen whether there is something to show or not.
    fn next_duty(&self, now: Instant) -> Option<Duration> {
        let watchdog = self.watchdog.as_ref().map(|w| w.next);
        let unseen = self.held.as_ref().and_then(|held| held.unseen);
        let unseen = unseen.map(|at| at + console_prompt::UNSEEN);
        let due = watchdog.into_iter().chain(unseen).chain(self.driver_until);
        let due = due.chain(self.look_again);
        let due = due.min()?;
        Some(due.saturating_duration_since(now))
    }

    fn time_passed(&mut self, now: Instant) {
        let time = LocalTime::now();
        let same = |a: &LocalTime, b: &LocalTime| {
            let text = |time: &LocalTime| {
                let mut text = String::new();
                time.format("%s", &mut text);
                text
            };
            text(a) == text(b)
        };
        if !same(&time, &self.state.time) {
            let screens = self.cards.screens();
            for screen in screens.filter(|s| s.content.scene.next_change(&time).is_some()) {
                screen.stale = true;
            }
        }
        self.state.time = time;
        if self.log.is_none() {
            for screen in self.cards.screens() {
                let blinks = screen.content.scene.next_blink();
                screen.stale |= blinks.is_some_and(|at| now >= at);
            }
        }
        if self.driver_until.is_some_and(|until| until <= now) {
            self.driver_until = None;
            self.cards.skip_firmware = false;
            // Otherwise that happens before it draws again
            if self.phase == Phase::Shown {
                self.find_displays();
            }
        }
        self.look_for_late_displays(now);
        self.show_news(now);
        if self.failed_until.is_some_and(|until| until <= now) {
            self.forget_failure();
        }
        if self.prompt.as_ref().and_then(Prompt::left) == Some(Duration::ZERO) {
            self.next_prompt();
        }
        self.keep_keys();
    }

    fn redraw(&mut self) {
        for screen in self.cards.screens() {
            screen.stale = true;
        }
    }

    /// Starts to read all that may be needed, also later: a question must not wait for its icon.
    fn read_pictures(&mut self) {
        let config = self.config.clone();
        let mode = Mode::Splash;
        let backgrounds = config.background.iter().filter(|b| b.mode.includes(&mode));
        for path in backgrounds.filter_map(|b| b.path.as_deref()) {
            if path != SCREENSHOT {
                self.images.get(path);
            }
        }
        for image in config.image.iter().filter(|i| i.mode.includes(&mode)) {
            let path = image.path.replace("{user}", &self.state.variables.user);
            self.images.get(&path);
        }
    }

    fn is_waiting(&self, now: Instant) -> bool {
        now < self.patience && self.images.are_loading()
    }

    fn draw(&mut self) {
        let now = Instant::now();
        if self.is_waiting(now) {
            return;
        }
        if let GpuState::On(gpu) = &mut self.gpu {
            let passed = gpu.passed(now);
            self.state.motion.advance_within(passed, SHUTDOWN_EASE);
        }
        for card in &mut self.cards.cards {
            for index in 0..card.screens.len() {
                let Some(screen) = card.screens.get_mut(index) else {
                    continue;
                };
                let drawn = screen.content.drawn;
                let every = self.gpu.every(&screen.name.name);
                if !screen.is_ready() || drawn.is_some_and(|at| at + every > now) {
                    continue;
                }
                let mut tools = Tools {
                    fonts: &mut self.fonts,
                    images: &mut self.images,
                    desktop: None,
                    shaders: self.gpu.draws(&screen.name.name),
                    now,
                };
                let ops = match &self.log {
                    Some(log) => {
                        let lines = &mut self.lines;
                        log::draw(log, &self.state, screen.size, tools.fonts, lines)
                    }
                    None => screen
                        .content
                        .scene
                        .draw(&self.state, screen.size, &mut tools),
                };
                let animating = screen.content.scene.is_animating();
                screen.content.drawn = Some(now);
                let name = screen.name.name.clone();
                let moving = self.gpu.draws(&name);
                let shown = match &mut self.gpu {
                    GpuState::On(gpu) if moving => match gpu.draw(&name, &ops) {
                        Ok(picture) => card.present(index, &picture),
                        Err(error) => Err(io::Error::other(error)),
                    },
                    _ => card.show(index, ops, &mut self.painter),
                };
                if let Err(error) = shown {
                    tracing::warn!("can't draw on {name}: {error}");
                    // The CPU goes on there
                    if let GpuState::On(gpu) = &mut self.gpu {
                        gpu.give_up(&name);
                    }
                } else if (animating || moving)
                    && let Some(screen) = card.screens.get_mut(index)
                {
                    screen.stale = true;
                }
                tracing::debug!("{name}: a picture took {:?}", now.elapsed());
            }
        }
    }

    fn find_displays(&mut self) {
        self.cards.find(&mut view(&self.config));
    }

    /// The kernel says that a card is there a moment before its displays are, and not always when they are.
    fn look_for_late_displays(&mut self, now: Instant) {
        let waits = self.driver_until.is_some() && self.cards.screens().next().is_none();
        if self.phase != Phase::Shown || !(waits || self.cards.are_early()) {
            self.look_again = None;
        } else if *self.look_again.get_or_insert(now + AGAIN) <= now {
            self.find_displays();
            self.look_again = Some(Instant::now() + AGAIN);
        }
    }

    fn device(&mut self, event: Event) {
        // Everything is looked at again before it draws again
        if self.phase != Phase::Shown {
            return;
        }
        match event {
            Event::Lost => {
                self.find_displays();
                self.keyboards.find();
            }
            Event::Device {
                action,
                subsystem,
                name,
            } => match (subsystem.as_str(), action) {
                ("drm", Action::Remove) => self.cards.remove(&name),
                ("drm", _) => self.cards.ask(&name),
                ("input", Action::Add) => self.keyboards.add(&name),
                ("input", Action::Remove) => self.keyboards.remove(&name),
                _ => {}
            },
        }
    }

    fn keys_changed(&mut self) {
        let keys = self.keyboards.keys();
        let caps_lock = keys.caps_lock();
        let (index, layout) = keys.layout().unwrap_or_default();
        let variables = &mut self.state.variables;
        if self.state.field.caps_lock == caps_lock && variables.layout == layout {
            return;
        }
        variables.other_layout = if index > 0 {
            layout.clone()
        } else {
            String::new()
        };
        variables.layout = layout;
        self.state.field.caps_lock = caps_lock;
        self.redraw();
    }

    fn pressed(&mut self, pressed: &Pressed) {
        match pressed {
            Pressed::Keys(keys) => {
                for key in keys.iter() {
                    self.key(*key);
                }
            }
            // Nobody else gets the keys
            Pressed::Power => {
                tracing::info!("telling systemd to turn off");
                tell_systemd(process::signal_systemd(POWER_OFF));
            }
            Pressed::Reboot => {
                tracing::info!("telling systemd about Ctrl+Alt+Del");
                tell_systemd(process::signal_ctrl_alt_del());
            }
        }
    }

    fn key(&mut self, key: Key) {
        // While an answer is checked nothing can be typed that would end up in the next question
        if self.state.field.status == Status::Checking {
            return;
        }
        match key {
            Key::Enter if self.news.hopeless && self.prompt.is_none() => {
                self.systemd.start_console();
                return self.over();
            }
            Key::Escape if self.secret.is_empty() => {
                self.log = match self.log.take() {
                    Some(_) => None,
                    None => Journal::follow(),
                };
                self.lines = log::Lines::default();
                return self.redraw();
            }
            Key::Tab => {
                self.reveal = !self.reveal;
                self.typed();
                return self.redraw();
            }
            Key::Enter => return self.answer(),
            Key::Character(c) => {
                if !self.secret.push(c) {
                    return;
                }
            }
            Key::Delete => self.secret.pop(),
            Key::Clear | Key::Escape => self.secret.clear(),
            Key::Up | Key::Down | Key::Left | Key::Right => return,
        }
        self.forget_failure();
        self.typed();
        self.state.field.strokes += 1;
        self.redraw();
    }
}

/// The desktop is still there, and its last picture stays until the first one of the splash.
fn take_screen(devices: &Devices) -> io::Result<()> {
    let terminal = devices.open(&format!("tty{TERMINAL}"))?;
    let taken = greetlock_os::console::take_screen(terminal, TERMINAL, PATIENCE);
    if let Err(error) = &taken {
        tracing::warn!("what is on the screen doesn't let go of it: {error}");
    }
    taken
}

fn tell_systemd(told: io::Result<()>) {
    if let Err(error) = told {
        tracing::error!("systemd doesn't listen: {error}");
    }
}
