//! What both have in common: who logs in, what they typed, and what is on the screen because of that. How it gets there
//! is up to `wayland` and `direct`.

use std::cell::Cell;
use std::os::unix::net::{UnixListener, UnixStream};
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use greetlock_bus as bus;
use greetlock_keys::{Key, Keys};
use greetlock_os::{LocalTime, power};
use greetlock_render::text::Fonts;
use greetlock_scene::config::{Action, Animate, Config, Fade, Mode, SCREENSHOT, Stage};
use greetlock_scene::images::{Decoded, Images};
use greetlock_scene::scene::{self, Field, Motion, Person, Scene, State, Status};
use greetlock_scene::template::Variables;
use greetlock_secret::Secret;

use super::displays::Displays;
use super::{Exit, Progress};
use crate::auth::greetd::{Greetd, Login};
use crate::auth::pam::{Answered, Pam};
use crate::auth::{Event, fingerprint};
use crate::handover::{self, Handover};
use crate::login1::{self, Presence, Sleep};
use crate::mailbox::Mailbox;
use crate::splash::Splash;
use crate::stills;
use crate::users::{self, Session, User};

/// How long the first frame may wait for images before it comes without them.
pub const IMAGES_TIMEOUT: Duration = Duration::from_secs(1);
/// For the last picture of the login screen. A display is only slower than this if something is wrong with it.
pub const LAST_TIMEOUT: Duration = Duration::from_millis(500);

pub enum Message {
    Image(Decoded),
    Auth(Event),
    Fingerprint(fingerprint::Event),
    /// What a label's command printed. None: it can't be run
    Command(usize, Option<String>),
    Presence(String, Presence),
    /// The other session or login screen is shown, or why not
    Switched(Result<(), String>),
    Sleep(Sleep),
    /// Whether the machine runs on its battery
    Battery(bool),
    /// Another session is on the displays now, or this one again
    Away(bool),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// Everything is ready, nothing is shown
    Standby,
    /// The compositor was asked, but the desktop may still be visible
    Locking,
    /// For the login screen: it is there
    Locked,
    /// Fades out since then
    Leaving(Instant),
}

/// Who checks what is typed.
pub enum Auth {
    Pam(Pam),
    Greetd(Greetd),
}

/// What the theme has besides the field.
#[derive(Debug, Clone, Copy)]
struct Stages {
    /// The field isn't there before somebody wants to type
    idle: bool,
    /// A list of all users
    choosing: bool,
}

impl Stages {
    fn new(config: &Config, mode: Mode) -> Self {
        let mut fields = config.input.iter().filter(|i| i.mode.includes(&mode));
        let mut lists = config.users.iter().filter(|u| u.mode.includes(&mode));
        Self {
            idle: fields.all(|i| !i.when.includes(&Stage::Idle)),
            choosing: lists.any(|u| u.when.includes(&Stage::Choosing)),
        }
    }
}

/// Whom to log in as.
pub struct People {
    pub users: Vec<User>,
    pub selected: usize,
    /// Whose lock screen it is
    pub own: Option<String>,
    pub sessions: Vec<Session>,
    pub session: usize,
    pub state: users::State,
    /// The session to go back to from the login screen
    pub from: Option<String>,
    /// PAM or greetd is waiting for an answer
    pub asked: bool,
    /// The selected one was chosen from the list, and not only looked at
    pub chosen: bool,
}

impl People {
    pub fn user(&self) -> Option<&User> {
        self.users.get(self.selected)
    }

    pub fn is_other(&self) -> bool {
        self.own.is_some() && self.user().map(|u| &u.name) != self.own.as_ref()
    }

    /// The place of whose lock screen it is.
    fn own_place(&self) -> Option<usize> {
        let own = self.own.as_ref()?;
        self.users.iter().position(|u| u.name == *own)
    }

    /// For the pictures and the list.
    fn on_screen(&self, pictures: &[String]) -> Vec<Person> {
        let person = |user: &User| {
            let own = self.own.as_ref() == Some(&user.name);
            // The home is the one of whose lock screen it is
            let pictures = pictures.iter().filter(|p| own || !p.starts_with("~/"));
            Person {
                pictures: pictures.map(|p| p.replace("{user}", &user.name)).collect(),
                user: user.name.clone(),
                name: user.full_name.clone(),
                present: own,
            }
        };
        self.users.iter().map(person).collect()
    }
}

/// What the login screen finds on the displays.
enum Before {
    Splash(Splash),
    /// The last picture of the login screen before this one, whose session ended without drawing anything
    LoginScreen,
    Other,
}

impl Before {
    fn find() -> Self {
        match Splash::find() {
            Some(splash) => Self::Splash(splash),
            None if handover::is_kept() => Self::LoginScreen,
            None => Self::Other,
        }
    }
}

/// From the lock screen to somebody else. The last picture of the lock screen stays on the displays until the login screen
/// draws, so there must be nothing of the desktop in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Switching {
    No,
    /// As soon as the desktop is gone from all displays
    Soon,
    /// It was asked for. Until the other one is on the screen nothing unlocks this one, which would show the desktop
    Now {
        unlock: bool,
    },
    /// The same, but if nobody comes by then, nobody does
    Until {
        unlock: bool,
        end: Instant,
    },
}

/// Another terminal is on the screen long before that.
const SWITCH_TIMEOUT: Duration = Duration::from_secs(3);

pub struct Core {
    pub mode: Mode,
    pub config: Rc<Config>,
    /// The one of the config that is possible here
    pub fade: Fade,
    pub phase: Phase,
    pub exit: Option<Exit>,
    pub fonts: Fonts,
    pub images: Images,
    pub state: State,
    pub secret: Secret,
    pub displays: Displays,
    /// Hears what the kernel says about the battery
    power: Option<JoinHandle<()>>,
    /// Or about to be. Nothing is typed
    asleep: bool,
    /// The machine waits with that until this is gone
    delay: Option<bus::arg::OwnedFd>,
    /// logind is asked whether the machine can hibernate once this is gone
    held: Option<mpsc::Sender<()>>,
    pub auth: Auth,
    pub people: People,
    /// What PAM or greetd said besides the result
    said: String,
    /// When the first frame was shown
    pub shown: Option<Instant>,
    /// Or since when there is a login screen
    pub locked_at: Option<Instant>,
    pub said_shown: bool,
    stages: Stages,
    before: Before,
    /// Once somebody has typed a password on the login screen
    handover: Option<Handover>,
    fail_until: Option<Instant>,
    switching: Switching,
    /// What the fingerprint reader says
    reader: String,
    next_clock: Option<Instant>,
    /// For each label, when its command runs again. None: never, or not before it is over
    next_commands: Vec<Option<Instant>>,
    /// When the backgrounds were moved last
    moved: Option<Instant>,
    clients: Vec<UnixStream>,
    pub progress: Box<dyn Fn(Progress)>,
    pub mailbox: Mailbox<Message>,
    /// Something on the screen isn't as it should be any more
    pub stale: bool,
}

impl Core {
    pub fn new(
        mode: Mode,
        config: Config,
        waits: bool,
        people: People,
        auth: Auth,
        progress: Box<dyn Fn(Progress)>,
        mailbox: Mailbox<Message>,
    ) -> Self {
        let sender = mailbox.clone();
        let images = Images::new(&config.general, move |decoded| {
            sender.send(Message::Image(decoded));
        });
        let stages = Stages::new(&config, mode);
        // Who came from somebody's session has said who they are
        let choosing = mode == Mode::Greeter && people.from.is_none() && people.users.len() > 1;
        let stage = match stages {
            Stages { choosing: true, .. } if choosing => Stage::Choosing,
            Stages { idle: true, .. } if mode == Mode::Lock => Stage::Idle,
            _ => Stage::Asking,
        };
        // logind hasn't said anything yet
        let mut secret = Secret::new();
        secret.set_unreachable(true);
        Self {
            mode,
            fade: Fade::None,
            phase: if waits {
                Phase::Standby
            } else {
                Phase::Locking
            },
            exit: None,
            fonts: Fonts::new(greetlock_fontconfig::find),
            images,
            state: State {
                variables: Variables::default(),
                commands: vec![String::new(); config.label.len()],
                field: Field::default(),
                stage,
                people: people.on_screen(&config.general.avatars),
                selected: people.selected,
                progress: None,
                time: LocalTime::now(),
                motion: Motion::default(),
            },
            secret,
            displays: Displays::new(config.general.display_off),
            power: None,
            asleep: false,
            delay: None,
            held: None,
            auth,
            people,
            said: String::new(),
            shown: None,
            locked_at: None,
            said_shown: false,
            stages,
            before: match mode {
                Mode::Greeter => Before::find(),
                Mode::Lock | Mode::Splash => Before::Other,
            },
            handover: None,
            fail_until: None,
            switching: Switching::No,
            reader: String::new(),
            next_clock: None,
            next_commands: vec![None; config.label.len()],
            moved: None,
            clients: Vec::new(),
            progress,
            mailbox,
            stale: true,
            config: Rc::new(config),
        }
    }

    /// For the benchmark, which has a clock of its own.
    #[cfg(test)]
    pub fn next_clock_after(&mut self, time: Duration) {
        self.next_clock = Some(Instant::now() + time);
    }

    pub fn redraw(&mut self) {
        self.stale = true;
    }

    /// When there is something to do even if nothing happens. What only changes the picture waits until it can be `seen`:
    /// not while all displays are off, or another session is on them.
    pub fn deadline(&self, seen: bool) -> Option<Instant> {
        let leaving = match self.phase {
            Phase::Leaving(start) => Some(start + self.fade_out_time()),
            _ => None,
        };
        let off = self.displays.deadline().filter(|_| self.may_turn_off());
        let switched = match self.switching {
            Switching::Until { end, .. } => Some(end),
            _ => None,
        };
        let commands = self.next_commands.iter().copied().flatten().min();
        let picture = [self.next_clock, commands].map(|next| next.filter(|_| seen));
        [leaving, self.fail_until, off, switched]
            .into_iter()
            .chain(picture)
            .flatten()
            .min()
    }

    /// `scenes` are those on the screen, and `seen` is as for `deadline`.
    pub fn tick<'a>(&mut self, now: Instant, seen: bool, scenes: impl Iterator<Item = &'a Scene>) {
        if let Phase::Leaving(start) = self.phase
            && now >= start + self.fade_out_time()
        {
            self.exit = Some(Exit::Done);
        }
        if self.phase == Phase::Standby {
            return;
        }
        if self.fail_until.is_some_and(|until| now >= until) {
            self.fail_until = None;
            if self.state.field.status == Status::Failed {
                self.ready();
            }
        }
        if let Switching::Until { unlock, end } = self.switching
            && now >= end
        {
            self.stays(unlock);
        }
        if self.may_turn_off() && self.displays.turn_off(now) {
            tracing::debug!("nobody is there, turning the displays off");
            return;
        }
        if self.next_clock.is_none_or(|next| now >= next) {
            self.state.time = LocalTime::now();
            let next = scenes
                .filter_map(|scene| scene.next_change(&self.state.time))
                .min();
            if next.is_some() {
                self.redraw();
            }
            // At least every minute: after a suspend this clock is behind the real one
            let next = next.unwrap_or(Duration::MAX).min(Duration::from_secs(60));
            self.next_clock = Some(now + next);
        }
        if seen {
            self.repeat_commands(now);
        }
    }

    /// The compositor shows nothing of the desktop any more, or the login screen is there.
    pub fn start(&mut self) {
        let now = Instant::now();
        self.phase = Phase::Locked;
        self.locked_at = Some(now);
        self.watch_sleep();
        self.await_password();
        if self.displays.go_off() {
            self.displays.start(now);
            self.watch_power();
        }
    }

    /// Not while there is something to wait for, nor before all of it is on the screen.
    fn may_turn_off(&self) -> bool {
        self.phase == Phase::Locked && self.said_shown && !self.asleep && !self.is_checking()
    }

    /// Somebody did something, or there is something new to read: turns the displays on, or keeps them on.
    pub fn stay_on(&mut self) {
        if self.displays.stay_on(Instant::now()) {
            tracing::debug!("turning the displays on");
            self.redraw();
        }
    }

    /// A display shows a picture. What it says is there from now on.
    pub fn displays_show(&mut self) {
        if self.displays.show() && self.state.field.status == Status::Failed {
            self.fail_until = Some(Instant::now() + self.fail_time());
        }
    }

    /// Another session comes to the displays, or this one back, and somebody with it.
    pub fn turn(&mut self, away: bool) {
        if away {
            // Who touched the reader on the way finds the screen locked
            self.switching = Switching::No;
        }
        if self.displays.turn(away) {
            self.stay_on();
        }
    }

    /// For the last picture of the login screen, which stays there until the session draws.
    pub fn forget_for_last(&mut self) {
        self.secret.clear();
        self.state.field.typed = 0;
        self.state.field.strokes = 0;
        self.state.field.shown = None;
    }

    /// Keeps that picture on the screen. If it isn't there, the one before it may show how much was typed, and then the
    /// console comes as if there was no service.
    pub fn hand_over(&mut self, last_is_shown: bool) {
        match self.handover.take() {
            Some(handover) if last_is_shown => handover.keep(),
            Some(_) => tracing::warn!("the console shows: the last picture isn't on all displays"),
            None => {}
        }
    }

    /// It is on the screen completely.
    pub fn say_shown(&mut self) {
        self.said_shown = true;
        if let Before::Splash(splash) = &self.before {
            splash.end();
        }
        (self.progress)(Progress::Shown);
        self.answer_clients();
        if self.switching == Switching::Soon {
            self.switching = Switching::No;
            self.submit();
        }
    }

    pub fn accept(&mut self, listener: Option<&UnixListener>) {
        while let Some(Ok((mut client, _))) = listener.map(UnixListener::accept) {
            // Says that it is on it, and later that it is done
            if std::io::Write::write_all(&mut client, b"A").is_ok() {
                self.clients.push(client);
            }
        }
        if self.said_shown {
            self.answer_clients();
        }
    }

    /// Caps lock or the layout may be another one.
    pub fn keys_changed(&mut self, keys: &Keys) {
        let Some((index, layout)) = keys.layout() else {
            return;
        };
        let variables = &mut self.state.variables;
        variables.other_layout = if index > 0 {
            layout.clone()
        } else {
            String::new()
        };
        variables.layout = layout;
        self.state.field.caps_lock = keys.caps_lock();
        self.redraw();
    }

    /// Somebody clicked, on something that does this.
    pub fn click(&mut self, action: Option<Action>) {
        let checking = self.state.field.status == Status::Checking;
        if self.phase != Phase::Locked || checking || self.is_switching() {
            return;
        }
        let Some(action) = action else {
            return self.click_beside();
        };
        let power = match action {
            Action::ChooseUser => return self.choose(),
            Action::Ask => return self.ask(),
            Action::Submit => return self.submit(),
            Action::User(index) => return self.pick(index),
            Action::Look(index) => return self.look_at(index),
            Action::NextUser => return self.move_user(true),
            Action::PreviousUser => return self.move_user(false),
            Action::NextSession => return self.move_session(true),
            Action::PreviousSession => return self.move_session(false),
            Action::Suspend => login1::Power::Suspend,
            Action::Reboot => login1::Power::Reboot,
            Action::PowerOff => login1::Power::Off,
        };
        std::thread::spawn(move || {
            if let Err(error) = login1::power(power) {
                tracing::error!("{power:?}: {error}");
            }
        });
    }

    /// Next to everything: closes the list, or opens the field.
    fn click_beside(&mut self) {
        match self.state.stage {
            Stage::Choosing if self.is_lock() => self.rest(),
            Stage::Idle => self.ask(),
            _ => {}
        }
    }

    fn go_to(&mut self, stage: Stage) {
        if self.state.stage != stage {
            self.state.stage = stage;
            self.redraw();
        }
    }

    /// Shows everybody, if there is a list and anybody else.
    fn choose(&mut self) {
        if self.stages.choosing && self.people.users.len() > 1 && !self.people.asked {
            self.forget_typed();
            self.look_for_sessions();
            self.go_to(Stage::Choosing);
        }
    }

    /// Shows the field.
    fn ask(&mut self) {
        self.go_to(Stage::Asking);
    }

    /// Nobody does anything any more, or somebody else may come.
    fn rest(&mut self) {
        self.people.chosen = false;
        if self.is_lock() {
            if let Some(own) = self.people.own_place() {
                self.select_user(own);
            }
            if self.stages.idle {
                self.go_to(Stage::Idle);
            }
        } else {
            self.choose();
        }
    }

    /// The wheel or two fingers, while everybody is shown: so many further, but not around.
    pub fn scroll(&mut self, by: isize) {
        if self.phase == Phase::Locked && self.state.stage == Stage::Choosing {
            let last = self.people.users.len().saturating_sub(1);
            self.look_at(self.people.selected.saturating_add_signed(by).min(last));
        }
    }

    fn look_at(&mut self, index: usize) {
        if index < self.people.users.len() && index != self.people.selected && !self.people.asked {
            self.select_user(index);
        }
    }

    /// One of the list: their password is asked for here, or by their own session or login screen.
    fn pick(&mut self, index: usize) {
        if index >= self.people.users.len() {
            return;
        }
        // Not again who is there already: whether their session is locked may be known by now
        if index != self.people.selected {
            self.select_user(index);
        }
        self.people.chosen = true;
        if self.state.field.status == Status::Switch {
            self.submit();
        } else {
            self.ask();
        }
    }

    /// Who has one, for the marks in the list.
    pub fn look_for_sessions(&self) {
        if !self.stages.choosing {
            return;
        }
        let names: Vec<_> = self.people.users.iter().map(|u| u.name.clone()).collect();
        let mailbox = self.mailbox.clone();
        std::thread::spawn(move || {
            for name in names {
                let presence = login1::presence(&name);
                mailbox.send(Message::Presence(name, presence));
            }
        });
    }

    pub fn is_lock(&self) -> bool {
        self.mode == Mode::Lock
    }

    /// Where nothing draws shaders.
    pub fn use_stills(&mut self) {
        self.images.use_stills(stills::of(&self.config));
    }

    /// Starts reading all images, before the first frame asks for them.
    pub fn warm_up_images(&mut self) {
        let config = self.config.clone();
        let backgrounds = config.background.iter().filter_map(|b| b.path.as_deref());
        for path in backgrounds.filter(|p| *p != SCREENSHOT) {
            self.images.get(path);
        }
        for image in &config.image {
            let path = image.path.replace("{user}", &self.state.variables.user);
            self.images.get(&path);
        }
        if !config.avatar.is_empty() || !config.users.is_empty() {
            for person in &self.state.people {
                self.images.portrait(&person.pictures, 1);
            }
        }
    }

    /// Whether the picture of it is still needed once the lock screen has faded in.
    pub fn needs_desktop_again(&self) -> bool {
        self.wants_desktop() && (self.shows_desktop() || !self.fade_out_time().is_zero())
    }

    pub fn wants_desktop(&self) -> bool {
        self.fade == Fade::Capture || self.shows_desktop()
    }

    /// Behind the lock screen, blurred maybe.
    fn shows_desktop(&self) -> bool {
        let shown = |b: &greetlock_scene::config::Background| b.mode.includes(&Mode::Lock);
        let screenshot =
            |b: &greetlock_scene::config::Background| b.path.as_deref() == Some(SCREENSHOT);
        let mut backgrounds = self.config.background.iter();
        backgrounds.any(|b| shown(b) && screenshot(b))
    }

    /// Also in standby, for the first picture. There they run only this once: nobody sees what they say later.
    pub fn start_commands(&self) {
        for index in 0..self.config.label.len() {
            self.run_command(index);
        }
    }

    /// Those that are due. What they said before stays until they are over.
    pub fn repeat_commands(&mut self, now: Instant) {
        for index in 0..self.next_commands.len() {
            let next = self.next_commands.get_mut(index);
            if next.is_some_and(|next| next.take_if(|at| *at <= now).is_some()) {
                self.run_command(index);
            }
        }
    }

    fn run_command(&self, index: usize) {
        let Some(label) = self.config.label.get(index) else {
            return;
        };
        let shown = label.mode.includes(&self.mode);
        let Some((program, arguments)) = label.command.split_first().filter(|_| shown) else {
            return;
        };
        let (program, arguments) = (program.clone(), arguments.to_vec());
        let mailbox = self.mailbox.clone();
        std::thread::spawn(move || {
            let output = Command::new(&program)
                .args(&arguments)
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .output();
            let text = match output {
                Ok(output) => {
                    let printed = output.stdout.get(..4096).unwrap_or(&output.stdout);
                    Some(String::from_utf8_lossy(printed).trim_end().to_owned())
                }
                Err(error) => {
                    tracing::warn!("{program}: {error}");
                    None
                }
            };
            mailbox.send(Message::Command(index, text));
        });
    }

    fn command_said(&mut self, index: usize, text: String) {
        let interval = self.config.label.get(index).map_or(0, |l| l.interval);
        if let Some(next) = self.next_commands.get_mut(index) {
            *next = (interval > 0)
                .then(|| Instant::now().checked_add(Duration::from_secs(interval)))
                .flatten();
        }
        if let Some(command) = self.state.commands.get_mut(index) {
            *command = text;
        }
    }

    /// Whether there is another frame of it after the one of `now`, whose opacity goes by the same time.
    pub fn is_fading(&self, now: Instant) -> bool {
        match self.phase {
            Phase::Leaving(_) => true,
            _ => self.shown.is_none() || self.opacity(now) < 1.0,
        }
    }

    /// How far the lock screen or login screen has appeared.
    pub fn fade_in(&self, elapsed: Duration) -> f32 {
        let animation = match self.mode {
            Mode::Lock if self.fade == Fade::None => return 1.0,
            // The same picture is there already, or was until a moment ago on the lock screen
            Mode::Greeter if self.people.from.is_some() => return 1.0,
            Mode::Greeter if !matches!(self.before, Before::Other) => return 1.0,
            Mode::Lock => self.config.animation.fade_in,
            Mode::Greeter | Mode::Splash => self.config.animation.greeter_fade_in,
        };
        match scene::progress(animation, elapsed) {
            progress if progress < 1.0 => scene::ease(animation.curve, progress).min(0.9999),
            _ => 1.0,
        }
    }

    pub fn opacity(&self, now: Instant) -> f32 {
        let since = |then: Instant| now.saturating_duration_since(then);
        match self.phase {
            Phase::Leaving(start) => {
                let animation = self.config.animation.fade_out;
                1.0 - scene::ease(animation.curve, scene::progress(animation, since(start)))
            }
            _ => self.fade_in(self.shown.map_or_default(since)),
        }
    }

    pub fn fade_out_time(&self) -> Duration {
        match self.fade {
            Fade::None => Duration::ZERO,
            _ => Duration::from_millis(self.config.animation.fade_out.ms.into()),
        }
    }

    pub fn answer_clients(&mut self) {
        for mut client in self.clients.drain(..) {
            let _ = std::io::Write::write_all(&mut client, b"L");
        }
    }

    pub fn unlock(&mut self) {
        if let Switching::Now { unlock } | Switching::Until { unlock, .. } = &mut self.switching {
            *unlock = true;
            return;
        }
        // Never before the compositor confirmed the lock, it can't be taken back before
        if self.is_lock() && self.phase == Phase::Locked {
            tracing::info!("unlocked");
            self.secret.clear();
            if let Auth::Pam(pam) = &mut self.auth {
                pam.leave();
            }
            self.answer_clients();
            // There may be no frame before they are on. Nothing waits for one
            self.stay_on();
            self.phase = Phase::Leaving(Instant::now());
            self.redraw();
        }
    }

    pub fn message(&mut self, message: Message) {
        match message {
            Message::Image(decoded) => {
                self.images.loaded(decoded);
            }
            Message::Auth(event) => self.auth_event(event),
            Message::Fingerprint(event) => match event {
                fingerprint::Event::Status(text) => {
                    self.reader = text;
                    self.name_reader();
                }
                fingerprint::Event::Touched(text) => {
                    self.reader = text;
                    self.name_reader();
                    self.stay_on();
                }
                fingerprint::Event::Failure(text) => {
                    if self.state.field.status != Status::Checking {
                        self.failed(text);
                    }
                }
                fingerprint::Event::Match => {
                    self.unlock();
                    self.displays.finger = matches!(self.phase, Phase::Leaving(_));
                }
            },
            Message::Command(index, Some(text)) => self.command_said(index, text),
            Message::Command(_, None) => {}
            Message::Presence(user, presence) => self.presence(&user, presence),
            Message::Switched(result) => self.switched(result),
            Message::Sleep(sleep) => self.sleep(sleep),
            Message::Battery(on_battery) => {
                // The time until now was still without it, or on it
                self.move_backgrounds(Instant::now());
                self.state.motion.on_battery = on_battery;
                let first = self.displays.on_battery.replace(on_battery).is_none();
                if first && self.is_lock() {
                    self.state.motion.set_off();
                }
                self.redraw();
            }
            Message::Away(away) => self.turn(away),
        }
        self.redraw();
    }

    pub fn move_backgrounds(&mut self, now: Instant) {
        if let Some(before) = self.moved.replace(now) {
            let passed = now.saturating_duration_since(before);
            self.state.motion.advance(passed);
        }
    }

    /// They start with the first picture, however long this waited in standby. Those of the login screen get going slowly,
    /// as the boot splash before it had a still picture of them.
    pub fn start_backgrounds(&mut self) {
        self.moved = None;
        let on_battery = self.state.motion.on_battery;
        self.state.motion = Motion::default();
        self.state.motion.on_battery = on_battery;
        if self.is_lock() {
            self.state.motion.set_off();
        }
    }

    /// For backgrounds that only move without the battery. The kernel says when that changes, also in standby.
    pub fn watch_power_for_backgrounds(&mut self) {
        let mut backgrounds = self.config.background.iter();
        if !backgrounds
            .any(|b| b.shader.is_some() && b.animate == Animate::Ac && b.mode.includes(&self.mode))
        {
            return;
        }
        // Asking a battery can take 10 ms. Nothing waits for that: the first picture is the same, and they start to move
        // once it is known
        self.state.motion.on_battery = true;
        self.watch_power();
    }

    /// For a cursor that doesn't go on blinking on the battery.
    pub fn watch_power_for_cursor(&mut self) {
        let mut fields = self.config.input.iter();
        if fields.any(|field| field.cursor && field.mode.includes(&self.mode)) {
            self.watch_power();
        }
    }

    fn watch_power(&mut self) {
        if self.power.is_some() {
            return;
        }
        let mailbox = self.mailbox.clone();
        let hears = std::thread::spawn(move || {
            let last = Cell::new(None);
            let changed = || {
                let now = power::on_battery();
                if last.replace(Some(now)) != Some(now) {
                    mailbox.send(Message::Battery(now));
                }
            };
            if let Err(error) = power::watch(changed) {
                tracing::warn!("can't tell when the machine is plugged in: {error}");
            }
        });
        self.power = Some(hears);
    }

    /// For who can't tell by itself whether another session is on the displays.
    pub fn watch_turns(&self) {
        if !self.displays.go_off() {
            return;
        }
        let mailbox = self.mailbox.clone();
        std::thread::spawn(move || {
            let watched = login1::watch_turns(|away| mailbox.send(Message::Away(away)));
            if let Err(error) = watched {
                tracing::warn!("can't tell when another session is on the screen: {error}");
            }
        });
    }

    fn watch_sleep(&self) {
        let mailbox = self.mailbox.clone();
        std::thread::spawn(move || {
            login1::watch_sleep(|sleep| mailbox.send(Message::Sleep(sleep)));
        });
    }

    /// Nothing that was typed gets into the picture of the memory that hibernating writes to the disk. Memory that can't
    /// get there would do that too, but keep the machine from hibernating.
    ///
    /// PAM, or greetd, has it for as long as it checks. The machine sleeps once that is over, see `auth_event`, or when
    /// logind doesn't wait any longer.
    pub fn sleep(&mut self, sleep: Sleep) {
        match sleep {
            Sleep::Held(held) => {
                self.keep_unreachable(false);
                // What greetd gets may still be on its way
                self.held = self.is_checking().then_some(held);
            }
            Sleep::CanHibernate(can) => self.keep_unreachable(!can),
            Sleep::Soon(delay) => {
                self.asleep = true;
                self.forget_typed();
                // Who wakes up has other devices and connections. Begins again then
                if let Auth::Pam(pam) = &mut self.auth
                    && pam.leave()
                {
                    self.forget_said();
                }
                self.keep_unreachable(true);
                self.delay = delay.filter(|_| self.is_checking());
            }
            Sleep::Over => {
                (self.asleep, self.delay) = (false, None);
                self.stay_on();
                self.await_password();
            }
            // Nobody would say when it has to be forgotten
            Sleep::Unknown => {
                (self.asleep, self.delay, self.held) = (false, None, None);
                self.forget_typed();
                self.keep_unreachable(true);
            }
        }
    }

    /// As long as nobody waits for this before the machine sleeps, only memory that can't get into the picture will do.
    fn keep_unreachable(&mut self, unreachable: bool) {
        self.secret.set_unreachable(unreachable);
        self.state.field.typed = self.secret.count();
        self.typed();
    }

    fn forget_typed(&mut self) {
        self.secret.clear();
        self.state.field.typed = 0;
        self.typed();
    }

    /// PAM may start now, or once somebody types: it depends on the config. Not for somebody else, whose password isn't
    /// asked for here.
    fn await_password(&mut self) {
        let ready = self.phase == Phase::Locked && !self.asleep && !self.people.is_other();
        if ready && let Auth::Pam(pam) = &mut self.auth {
            pam.ready();
            self.typed();
        }
    }

    /// The field has changed, which can start PAM or end what it does.
    fn typed(&mut self) {
        let ready = self.phase == Phase::Locked && !self.asleep && !self.people.is_other();
        if ready
            && let Auth::Pam(pam) = &mut self.auth
            && pam.typed(!self.secret.is_empty())
        {
            self.forget_said();
        }
    }

    /// What PAM said in a conversation that is over.
    fn forget_said(&mut self) {
        self.said.clear();
        self.state.variables.info.clear();
        self.redraw();
    }

    fn is_checking(&self) -> bool {
        self.phase == Phase::Locked && self.state.field.status == Status::Checking
    }

    pub fn key(&mut self, key: Key) {
        // Nothing is typed while it is checked, nor when it is over
        if self.asleep
            || self.phase != Phase::Locked && self.phase != Phase::Locking
            || self.state.field.status == Status::Checking
            || self.is_switching()
        {
            return;
        }
        match (self.state.stage, key) {
            (Stage::Choosing, Key::Enter) => return self.pick(self.people.selected),
            (Stage::Choosing, Key::Escape) if self.is_lock() => return self.rest(),
            // Nobody has seen yet who it would be for
            (Stage::Idle, Key::Enter) => return self.ask(),
            // They are side by side
            (Stage::Choosing, Key::Left) => return self.move_user(false),
            (Stage::Choosing, Key::Right) => return self.move_user(true),
            (Stage::Idle | Stage::Asking, Key::Up | Key::Down) => self.choose(),
            (Stage::Idle | Stage::Choosing, Key::Character(_))
                if self.state.field.status != Status::Switch =>
            {
                self.ask();
            }
            _ => {}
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
        self.typed();
        self.redraw();
    }

    pub fn move_user(&mut self, forward: bool) {
        let count = self.people.users.len();
        // A question of PAM or greetd is for the one it was asked for
        if count < 2 || self.people.asked {
            return;
        }
        let step = if forward { 1 } else { count - 1 };
        self.select_user((self.people.selected + step) % count);
    }

    /// A finger unlocks this session, whoever is selected. Next to the name of somebody else it would say otherwise.
    pub fn name_reader(&mut self) {
        self.state.variables.fingerprint = if self.people.is_other() {
            String::new()
        } else {
            self.reader.clone()
        };
    }

    pub fn select_user(&mut self, index: usize) {
        if self.switching == Switching::Soon {
            self.switching = Switching::No;
        }
        self.people.selected = index;
        self.state.selected = index;
        self.people.chosen = false;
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
        if let Auth::Pam(pam) = &mut self.auth
            && self.people.is_other()
            && pam.leave()
        {
            self.forget_said();
        }
        self.await_password();
        self.name_reader();
        self.ready();
    }

    pub fn move_session(&mut self, forward: bool) {
        let count = self.people.sessions.len();
        if count < 2 || self.is_lock() {
            return;
        }
        let step = if forward { 1 } else { count - 1 };
        self.people.session = (self.people.session + step) % count;
        self.name_session();
        self.redraw();
    }

    pub fn name_session(&mut self) {
        let session = self.people.sessions.get(self.people.session);
        self.state.variables.session = session.map_or_default(|s| s.name.clone());
    }

    /// On the login screen: a session that is locked asks for the password itself.
    pub fn presence(&mut self, user: &str, presence: Presence) {
        for person in self.state.people.iter_mut().filter(|p| p.user == user) {
            person.present = presence != Presence::No || self.people.own.as_deref() == Some(user);
        }
        let selected = self.people.user().is_some_and(|u| u.name == user);
        let ready = !self.is_lock() && !self.people.asked;
        let ready = ready && self.state.field.status == Status::Ready;
        if selected && ready && presence == Presence::Locked {
            self.secret.clear();
            self.state.field.typed = 0;
            self.state.field.status = Status::Switch;
            if self.people.chosen {
                self.submit();
            }
        }
    }

    /// Escape, when there is nothing to delete.
    pub fn back(&mut self) {
        if let Some(from) = self.people.from.clone() {
            self.switch(move || login1::show_locked_session(&from));
        } else {
            self.rest();
        }
    }

    pub fn switch(&mut self, switch: impl FnOnce() -> bus::Result<()> + Send + 'static) {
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

    pub fn switched(&mut self, result: Result<(), String>) {
        match result {
            // This one was only there for the visit
            Ok(()) if self.people.from.is_some() => self.exit = Some(Exit::Done),
            // Whoever comes back finds it as it was
            Ok(()) if self.is_lock() => {
                if let Switching::Now { unlock } = self.switching {
                    let end = Instant::now() + SWITCH_TIMEOUT;
                    self.switching = Switching::Until { unlock, end };
                }
                self.rest();
            }
            Ok(()) => {
                self.select_user(self.people.selected);
                self.rest();
            }
            Err(error) => {
                self.failed(error);
                if let Switching::Now { unlock } = self.switching {
                    self.stays(unlock);
                }
            }
        }
    }

    /// What is typed or clicked now is meant for whoever comes to the screen, and nothing of it may be in the last picture.
    fn is_switching(&self) -> bool {
        matches!(
            self.switching,
            Switching::Now { .. } | Switching::Until { .. }
        )
    }

    /// Nobody else came to the screen.
    fn stays(&mut self, unlock: bool) {
        self.switching = Switching::No;
        if unlock {
            self.unlock();
        }
    }

    pub fn ready(&mut self) {
        self.state.field.status = if self.people.is_other() {
            Status::Switch
        } else {
            Status::Ready
        };
        self.state.variables.error.clear();
        self.redraw();
    }

    pub fn submit(&mut self) {
        // The compositor hasn't confirmed the lock yet
        if self.phase != Phase::Locked {
            return;
        }
        let Some(user) = self.people.user().cloned() else {
            return;
        };
        if self.state.field.status == Status::Switch {
            let lock = self.is_lock();
            if lock && !self.said_shown {
                self.switching = Switching::Soon;
                return;
            }
            if lock {
                self.switching = Switching::Now { unlock: false };
            }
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
        let answered = match &mut self.auth {
            Auth::Pam(pam) => match pam.answer(&self.secret) {
                Ok(Answered::Approved) => return self.unlock(),
                Ok(Answered::Checking) => Ok(()),
                Err(error) => Err(error),
            },
            Auth::Greetd(greetd) => {
                // Ready by the time that the password is checked
                self.handover = self.handover.take().or_else(Handover::prepare);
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

    pub fn auth_event(&mut self, event: Event) {
        // PAM may also say something while it waits for somebody, and nobody is there
        if !self.is_lock() || self.is_checking() {
            self.stay_on();
        }
        match event {
            Event::Prompt(question) => {
                self.people.asked = true;
                self.ask();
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
                self.await_password();
            }
            Event::Success if self.is_lock() => self.unlock(),
            Event::Success => {
                self.remember();
                self.exit = Some(Exit::Session);
            }
            Event::Switched => {
                self.remember();
                self.switched(Ok(()));
            }
        }
        if !self.is_checking() {
            (self.delay, self.held) = (None, None);
        }
        self.redraw();
    }

    pub fn remember(&mut self) {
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

    pub fn failed(&mut self, error: String) {
        self.stay_on();
        self.state.variables.error = error;
        self.state.field.typed = self.secret.count();
        self.state.field.status = Status::Failed;
        self.state.field.failures += 1;
        // A display needs some time to turn on, and nobody could read it meanwhile
        self.fail_until = (!self.displays.are_waking()).then(|| Instant::now() + self.fail_time());
        self.redraw();
    }

    fn fail_time(&self) -> Duration {
        Duration::from_millis(self.config.general.fail_timeout)
    }
}
