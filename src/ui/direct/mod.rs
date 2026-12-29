//! The login screen without a compositor. It draws like the boot splash that was there before, in the same mode of the
//! same display, so all that changes on the screen is what is on the picture.

mod cursor;
mod input;

use std::fs::File;
use std::io;
use std::os::fd::{AsFd, OwnedFd};
use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, Instant};

use greetlock_display::{Action, Cards, Devices, Event, Open, Scales, Uevents};
use greetlock_os::LocalTime;
use greetlock_render::cpu::Painter;
use greetlock_render::{Op, Rect};
use greetlock_scene::config::{Color, Config, Mode};
use greetlock_scene::scene::{OutputName, Scene, Tools};
use rustix::event::{PollFd, PollFlags, Timespec};

use self::cursor::Cursor;
use self::input::Input;
use super::core::{Auth, Core, IMAGES_TIMEOUT, LAST_TIMEOUT, Message, People};
use super::{Error, Exit, Options};
use crate::login1::{self, Turn};
use crate::mailbox::{Inbox, Mailbox};

/// Displays that don't say when they show a picture get no more than this.
const FRAME: Duration = Duration::from_millis(8);
/// Without a display the login screen is there after this, for the boot splash and others that wait for it.
const SHOWN_TIMEOUT: Duration = Duration::from_millis(1500);

/// The devices of the seat, from logind.
struct Seat {
    devices: Devices,
    seat: login1::Seat,
}

impl Open for Seat {
    fn list(&self, directory: &str) -> Vec<String> {
        self.devices.list(directory)
    }

    fn open(&self, name: &str) -> io::Result<File> {
        self.seat.open(&Path::new("/dev").join(name))
    }

    fn decides(&self) -> bool {
        true
    }
}

struct View {
    scene: Scene,
    drawn: Option<Instant>,
    /// The last picture had the login screen as it is, not on its way there
    whole: bool,
}

/// What is on a new display.
fn view(config: &Rc<Config>) -> impl FnMut(&OutputName) -> View {
    |output| View {
        scene: Scene::new(config, Mode::Greeter, output),
        drawn: None,
        whole: false,
    }
}

/// The login screen without what was typed, and without the pointer, which the desktop has somewhere else. Whether it
/// is on all displays.
fn draw_last(core: &mut Core, cards: &mut Cards<View>, painter: &mut Painter) -> bool {
    let deadline = Instant::now() + LAST_TIMEOUT;
    // As it is, and not on its way there
    let mut new = view(&core.config);
    for screen in cards.screens() {
        screen.content = new(&screen.name);
        screen.stale = true;
    }
    loop {
        let now = Instant::now();
        for card in &mut cards.cards {
            for index in 0..card.screens.len() {
                let Some(screen) = card.screens.get_mut(index).filter(|s| s.is_ready()) else {
                    continue;
                };
                let mut tools = Tools {
                    fonts: &mut core.fonts,
                    images: &mut core.images,
                    desktop: None,
                    shaders: false,
                    now,
                };
                let size = screen.size;
                let ops = screen.content.scene.draw(&core.state, size, &mut tools);
                if let Err(error) = card.show(index, ops, painter) {
                    tracing::warn!("can't draw the last picture: {error}");
                }
            }
        }
        let on_all = cards.screens().all(|s| s.is_shown() && !s.stale);
        let left = deadline.saturating_duration_since(now);
        if on_all || left.is_zero() {
            return on_all;
        }
        let mut polls: Vec<_> = cards
            .fds()
            .map(|fd| PollFd::from_borrowed_fd(fd, PollFlags::IN))
            .collect();
        let left = Timespec::try_from(left).unwrap_or_default();
        let _ = rustix::event::poll(&mut polls, Some(&left));
        drop(polls);
        for card in &mut cards.cards {
            card.read();
        }
    }
}

pub struct Direct {
    core: Core,
    inbox: Inbox<Message>,
    seat: Rc<Seat>,
    news: OwnedFd,
    uevents: Uevents,
    cards: Cards<View>,
    painter: Painter,
    input: Input,
    cursor: Cursor,
    /// This session is the one on the screen
    active: bool,
    /// While the displays are off: their names
    off: Option<Vec<String>>,
}

impl Direct {
    pub fn start(
        options: Options,
        people: People,
        auth: impl FnOnce(Mailbox<Message>) -> Auth,
    ) -> Result<Self, Error> {
        let seat = login1::Seat::take().map_err(|error| Error::Seat(error.to_string()))?;
        let seat = Rc::new(Seat {
            devices: Devices::new()?,
            seat,
        });
        let (mailbox, inbox) = Mailbox::new()?;
        let auth = auth(mailbox.clone());
        let input = Input::new(seat.clone(), &options.config)?;
        let core = Core::new(
            Mode::Greeter,
            options.config,
            false,
            people,
            auth,
            options.progress,
            mailbox,
        );
        core.start_commands();
        let scales = Scales {
            config: core.config.general.clone(),
            known: Vec::new(),
        };
        let mut direct = Self {
            news: seat.seat.file()?,
            uevents: Uevents::new()?,
            cards: Cards::new(seat.clone(), scales)?,
            painter: Painter::default(),
            input,
            cursor: Cursor::new(),
            active: true,
            off: None,
            core,
            inbox,
            seat,
        };
        direct.core.select_user(direct.core.people.selected);
        direct.core.look_for_sessions();
        direct.core.use_stills();
        direct.core.watch_power_for_cursor();
        direct.core.warm_up_images();
        Ok(direct)
    }

    pub fn run(mut self) -> Result<Exit, Error> {
        let result = self.show();
        self.core.secret.clear();
        if result.is_ok() {
            if self.active && matches!(result, Ok(Exit::Session)) {
                self.core.forget_for_last();
                let shown = draw_last(&mut self.core, &mut self.cards, &mut self.painter);
                self.core.hand_over(shown);
            }
            // Until the desktop draws
            self.cards.leave_pictures();
        }
        result
    }

    fn show(&mut self) -> Result<Exit, Error> {
        let deadline = Instant::now() + IMAGES_TIMEOUT;
        while self.core.images.are_loading() && Instant::now() < deadline {
            self.wait(Some(deadline))?;
        }
        self.core.state.time = LocalTime::now();
        self.find_displays();
        self.core.start();
        loop {
            let now = Instant::now();
            let screens = self.cards.cards.iter().flat_map(|card| &card.screens);
            self.core.tick(
                now,
                self.is_seen(),
                screens.map(|screen| &screen.content.scene),
            );
            self.turn_displays();
            if let Some(key) = self.input.repeat(now) {
                self.core.key(key);
            }
            if let Some(exit) = self.core.exit {
                // What is on them stays until the desktop draws, and must not be nothing
                if self.active && self.core.displays.are_waking() {
                    self.draw(now);
                }
                return Ok(exit);
            }
            if self.is_seen() {
                self.draw(now);
            }
            if !self.core.said_shown && self.is_shown(now) {
                self.core.say_shown();
            }
            self.wait(self.deadline(Instant::now()))?;
        }
    }

    fn is_seen(&self) -> bool {
        self.active && !self.core.displays.are_off()
    }

    /// Off, as soon as `core` wants that. The next picture turns them on again.
    fn turn_displays(&mut self) {
        let off = self.core.displays.are_off();
        if !off {
            self.off = None;
        } else if self.off.is_none() {
            let names = self.cards.screens().map(|screen| screen.name.name.clone());
            self.off = Some(names.collect());
            self.cards.turn_off();
        }
        self.input.displays_are(off);
    }

    fn is_shown(&self, now: Instant) -> bool {
        let mut screens = self.cards.cards.iter().flat_map(|card| &card.screens);
        let late = |since: Instant| now > since + SHOWN_TIMEOUT;
        self.core.locked_at.is_some_and(late)
            || self.core.shown.is_some()
                && screens.all(|screen| screen.is_shown() && screen.content.whole)
    }

    fn deadline(&self, now: Instant) -> Option<Instant> {
        let screens = self.cards.cards.iter().flat_map(|card| &card.screens);
        let ready = screens.filter(|screen| self.is_seen() && screen.is_ready());
        let frames = ready.map(|screen| screen.content.drawn.map_or(now, |drawn| drawn + FRAME));
        let shown = (!self.core.said_shown).then(|| now + SHOWN_TIMEOUT);
        let screens = self.cards.cards.iter().flat_map(|card| &card.screens);
        let blinks = screens
            .filter(|screen| self.is_seen() && !screen.stale)
            .filter_map(|screen| screen.content.scene.next_blink());
        [
            self.core.deadline(self.is_seen()),
            self.input.deadline(),
            shown,
        ]
        .into_iter()
        .flatten()
        .chain(frames)
        .chain(blinks)
        .min()
    }

    /// Waits for something to happen, no longer than until the deadline, and handles it.
    fn wait(&mut self, deadline: Option<Instant>) -> Result<(), Error> {
        // Calls may have read some already
        self.turns()?;
        let timeout = deadline.map(|deadline| {
            let left = deadline.saturating_duration_since(Instant::now());
            // Never too early, that would only go around once more
            Timespec::try_from(left + Duration::from_micros(500)).unwrap_or_default()
        });
        let ready: Vec<bool> = {
            let others = [
                self.inbox.fd(),
                self.news.as_fd(),
                self.uevents.as_fd(),
                self.input.as_fd(),
                self.cards.answers(),
            ];
            let mut polls: Vec<_> = others
                .into_iter()
                .chain(self.cards.fds())
                .map(|fd| PollFd::from_borrowed_fd(fd, PollFlags::IN))
                .collect();
            match rustix::event::poll(&mut polls, timeout.as_ref()) {
                Ok(_) | Err(rustix::io::Errno::INTR) => {}
                Err(error) => return Err(Error::Io(error.into())),
            }
            polls.iter().map(|p| !p.revents().is_empty()).collect()
        };
        let is_ready = |index: usize| ready.get(index).copied().unwrap_or(false);

        for (index, card) in self.cards.cards.iter_mut().enumerate() {
            if is_ready(index + 5) {
                card.read();
            }
        }
        while let Some(message) = self.inbox.next() {
            self.core.message(message);
        }
        if is_ready(1) {
            self.turns()?;
        }
        if is_ready(2) {
            while let Some(event) = self.uevents.next() {
                self.device(event);
            }
        }
        if is_ready(3) {
            self.input()?;
        }
        if is_ready(4) {
            self.displays_answered();
        }
        Ok(())
    }

    /// Another session comes to the screen, or this one back.
    fn turns(&mut self) -> Result<(), Error> {
        let turn = self.seat.seat.next();
        match turn.map_err(|error| Error::Seat(error.to_string()))? {
            Some(Turn::Away) if self.active => {
                self.active = false;
                self.core.turn(true);
                self.input.suspend();
            }
            Some(Turn::Back) if !self.active => {
                self.active = true;
                self.core.turn(false);
                self.input.resume();
                self.cards.activate();
                self.find_displays();
            }
            _ => {}
        }
        Ok(())
    }

    fn find_displays(&mut self) {
        self.cards.find(&mut view(&self.core.config));
        self.displays_changed();
    }

    /// Those of a card where something was plugged in or out.
    fn displays_answered(&mut self) {
        if self
            .cards
            .answered(self.active, &mut view(&self.core.config))
        {
            self.displays_changed();
        }
    }

    fn displays_changed(&mut self) {
        let sizes = self.cards.screens().map(|screen| screen.size).collect();
        self.cursor.set_screens(sizes);
        // Some that are off say that they are gone, and come back. Only one that wasn't there has somebody next to it
        let known = |name: &String| self.off.as_ref().is_none_or(|off| off.contains(name));
        if !self.cards.screens().all(|screen| known(&screen.name.name)) {
            self.core.stay_on();
        }
    }

    fn device(&mut self, event: Event) {
        // Everything is looked at again when it is back
        if !self.active {
            return;
        }
        match event {
            Event::Lost => self.find_displays(),
            Event::Device {
                action,
                subsystem,
                name,
            } if subsystem == "drm" => {
                if action == Action::Remove {
                    self.cards.remove(&name);
                    self.find_displays();
                } else {
                    self.cards.ask(&name);
                }
            }
            Event::Device { .. } => {}
        }
    }

    fn input(&mut self) -> Result<(), Error> {
        self.input.read()?;
        self.input_events();
        if self.input.is_used() {
            self.core.stay_on();
        }
        Ok(())
    }

    fn input_events(&mut self) {
        while let Some(event) = self.input.next_event() {
            match event {
                input::Event::Keys(keys) => {
                    self.cursor.hide();
                    for key in keys.iter() {
                        self.core.key(*key);
                    }
                }
                input::Event::Layout => self.core.keys_changed(self.input.keys()),
                input::Event::Terminal(number) => {
                    if let Err(error) = self.seat.seat.show_terminal(number) {
                        tracing::warn!("can't show terminal {number}: {error}");
                    }
                }
                input::Event::Moved(by) => {
                    self.cursor.moved(by);
                    self.pointed();
                }
                input::Event::MovedTo(to) => {
                    self.cursor.moved_to(to);
                    self.pointed();
                }
                input::Event::Scrolled(by) => {
                    for steps in by.into_iter().filter(|steps| *steps != 0) {
                        self.core.scroll(steps);
                    }
                }
                input::Event::Clicked => self.click(self.cursor.at()),
                input::Event::Touched(at) => self.click(self.cursor.place(at)),
            }
        }
    }

    fn action_at(
        &self,
        (screen, x, y): (usize, f32, f32),
    ) -> Option<greetlock_scene::config::Action> {
        let mut screens = self.cards.cards.iter().flat_map(|card| &card.screens);
        screens.nth(screen)?.content.scene.action_at(x, y)
    }

    fn click(&mut self, at: (usize, f32, f32)) {
        let action = self.action_at(at);
        self.core.click(action);
    }

    /// The pointer appears when it moves, or only where it can click on something.
    fn pointed(&mut self) {
        let (number, x, y) = self.cursor.at();
        for (index, screen) in self.cards.screens().enumerate() {
            let at = (index == number).then_some((x, y));
            screen.content.scene.point(at);
        }
        if !self.core.config.general.hide_cursor || self.action_at(self.cursor.at()).is_some() {
            self.cursor.show();
        }
        self.redraw_screens();
    }

    fn redraw_screens(&mut self) {
        for screen in self.cards.screens() {
            screen.stale = true;
        }
    }

    fn draw(&mut self, now: Instant) {
        if std::mem::take(&mut self.core.stale) {
            self.redraw_screens();
        }
        for screen in self.cards.screens() {
            let blinks = screen.content.scene.next_blink();
            screen.stale |= blinks.is_some_and(|at| now >= at);
        }
        let (opacity, fading) = (self.core.opacity(now), self.core.is_fading(now));
        let mut number = 0;
        for card in &mut self.cards.cards {
            for index in 0..card.screens.len() {
                let cursor = self.cursor.on(number);
                number += 1;
                let Some(screen) = card.screens.get_mut(index) else {
                    continue;
                };
                let early = |drawn: Instant| drawn + FRAME > now;
                if !screen.is_ready() || screen.content.drawn.is_some_and(early) {
                    continue;
                }
                let mut tools = Tools {
                    fonts: &mut self.core.fonts,
                    images: &mut self.core.images,
                    desktop: None,
                    shaders: false,
                    now,
                };
                let size = screen.size;
                let mut ops = screen
                    .content
                    .scene
                    .draw(&self.core.state, size, &mut tools);
                if opacity < 1.0 {
                    #[allow(clippy::cast_precision_loss)]
                    let all = Rect::new(0.0, 0.0, size.width as f32, size.height as f32);
                    ops.push(Op::fill(all, Color::new(0, 0, 0, 255).fade(1.0 - opacity)));
                }
                ops.extend(cursor);
                let again = screen.content.scene.is_animating() || fading;
                screen.content.drawn = Some(now);
                screen.content.whole = opacity >= 1.0;
                let name = screen.name.name.clone();
                if let Err(error) = card.show(index, ops, &mut self.painter) {
                    tracing::warn!("can't draw on {name}: {error}");
                    continue;
                }
                self.core.shown.get_or_insert(now);
                self.core.displays_show();
                if again && let Some(screen) = card.screens.get_mut(index) {
                    screen.stale = true;
                }
            }
        }
    }
}
