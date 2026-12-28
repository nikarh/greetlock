//! Keyboards, mice, touchpads and touchscreens, through libinput.
#![allow(clippy::cast_possible_truncation)]

use std::io;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, Instant};

use greetlock_keys::{Key, Keys, Layout, Pressed};
use greetlock_scene::config::Config;
use input::event::device::DeviceEvent;
use input::event::keyboard::{KeyState, KeyboardEventTrait};
use input::event::pointer::{Axis, ButtonState, PointerEvent, PointerScrollEvent};
use input::event::touch::{TouchEvent, TouchEventPosition};
use input::event::{EventTrait, KeyboardEvent};
use input::{Device, DeviceCapability, Led, Libinput, LibinputInterface};

use super::Seat;
use crate::keymap;
use crate::login1;
use crate::ui::Scroll;

const LEFT_BUTTON: u32 = 0x110;
/// F1 to F10, which have codes in a row, and the two that came later.
const F1: u32 = 59;
const F10: u32 = 68;
const F11: u32 = 87;
const F12: u32 = 88;

const AXES: [Axis; 2] = [Axis::Vertical, Axis::Horizontal];

const DELAY: Duration = Duration::from_millis(400);
const INTERVAL: Duration = Duration::from_millis(40);

/// Keys don't go through a queue, where they would stay in memory.
#[allow(clippy::large_enum_variant)]
pub enum Event {
    Keys(Pressed),
    /// Caps lock or the layout may be another one
    Layout,
    /// Ctrl+Alt+F1 and so on. The kernel leaves that to who draws
    Terminal(u32),
    /// By so many logical pixels
    Moved((f32, f32)),
    /// To a place between 0 and 1
    MovedTo((f32, f32)),
    Clicked,
    /// So many steps down and to the right
    Scrolled([isize; 2]),
    /// At a place between 0 and 1
    Touched((f32, f32)),
}

struct Opener(Rc<Seat>);

impl LibinputInterface for Opener {
    fn open_restricted(&mut self, path: &Path, _: i32) -> Result<OwnedFd, i32> {
        self.0.seat.open(path).map(OwnedFd::from).map_err(|error| {
            tracing::warn!("can't read {}: {error}", path.display());
            rustix::io::Errno::ACCESS.raw_os_error()
        })
    }

    fn close_restricted(&mut self, file: OwnedFd) {
        if let Err(error) = self.0.seat.close(&file.into()) {
            tracing::debug!("logind doesn't take it back: {error}");
        }
    }
}

struct Repeat {
    code: u32,
    key: Key,
    next: Instant,
}

pub struct Input {
    context: Libinput,
    keyboards: Vec<Device>,
    keys: Keys,
    repeat: Option<Repeat>,
    scroll: Scroll,
    /// Is to be told next
    layout_changed: bool,
    /// Somebody did something, whether it means anything here or not
    used: bool,
    /// The displays are off: what turns them on does nothing else, since nobody has seen what it would do
    dark: bool,
}

impl Input {
    pub fn new(seat: Rc<Seat>, config: &Config) -> io::Result<Self> {
        let mut context = Libinput::new_with_udev(Opener(seat));
        context
            .udev_assign_seat(&login1::Seat::name())
            .map_err(|()| io::Error::other("libinput doesn't know the seat"))?;
        Ok(Self {
            context,
            keyboards: Vec::new(),
            keys: keys(config),
            repeat: None,
            scroll: Scroll::default(),
            layout_changed: false,
            used: false,
            dark: false,
        })
    }

    pub fn keys(&self) -> &Keys {
        &self.keys
    }

    pub fn suspend(&mut self) {
        self.context.suspend();
        self.repeat = None;
    }

    pub fn resume(&mut self) {
        if self.context.resume().is_err() {
            tracing::error!("libinput can't go on");
        }
    }

    pub fn displays_are(&mut self, off: bool) {
        if off && !self.dark {
            // Something lies on it
            self.repeat = None;
        }
        self.dark = off;
    }

    /// Whether anybody did anything since this was asked last.
    pub fn is_used(&mut self) -> bool {
        std::mem::take(&mut self.used)
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.repeat.as_ref().map(|repeat| repeat.next)
    }

    /// The key that is held down, when it is time for it again.
    pub fn repeat(&mut self, now: Instant) -> Option<Key> {
        let repeat = self.repeat.as_mut().filter(|r| r.next <= now)?;
        // After a pause of the process not all that were missed at once
        repeat.next = (repeat.next + INTERVAL).max(now);
        Some(repeat.key)
    }

    /// Gets what is there for `next_event`.
    pub fn read(&mut self) -> io::Result<()> {
        self.context.dispatch()
    }

    pub fn next_event(&mut self) -> Option<Event> {
        loop {
            if std::mem::take(&mut self.layout_changed) {
                return Some(Event::Layout);
            }
            let event = self.context.next()?;
            if is_somebody(&event) {
                self.used = true;
                if std::mem::take(&mut self.dark) {
                    if let input::Event::Keyboard(KeyboardEvent::Key(event)) = event {
                        self.moved(event.key(), true);
                    }
                    continue;
                }
            }
            match event {
                input::Event::Device(DeviceEvent::Added(event)) => {
                    self.added(event.device());
                    return Some(Event::Layout);
                }
                input::Event::Device(DeviceEvent::Removed(event)) => {
                    let gone = event.device();
                    self.keyboards.retain(|keyboard| *keyboard != gone);
                    self.repeat = None;
                }
                input::Event::Keyboard(KeyboardEvent::Key(event)) => {
                    let down = event.key_state() == KeyState::Pressed;
                    if let Some(event) = self.key(event.key(), down) {
                        return Some(event);
                    }
                }
                input::Event::Pointer(PointerEvent::Motion(event)) => {
                    return Some(Event::Moved((event.dx() as f32, event.dy() as f32)));
                }
                input::Event::Pointer(PointerEvent::MotionAbsolute(event)) => {
                    let x = event.absolute_x_transformed(1) as f32;
                    let y = event.absolute_y_transformed(1) as f32;
                    return Some(Event::MovedTo((x, y)));
                }
                input::Event::Pointer(PointerEvent::Button(event))
                    if event.button() == LEFT_BUTTON
                        && event.button_state() == ButtonState::Pressed =>
                {
                    return Some(Event::Clicked);
                }
                input::Event::Pointer(PointerEvent::ScrollWheel(event)) => {
                    let by = |axis| event.has_axis(axis).then(|| event.scroll_value_v120(axis));
                    return Some(self.scrolled(AXES.map(by), Scroll::NOTCH));
                }
                input::Event::Pointer(PointerEvent::ScrollFinger(event)) => {
                    let by = |axis| event.has_axis(axis).then(|| event.scroll_value(axis));
                    return Some(self.scrolled(AXES.map(by), Scroll::FINGERS));
                }
                input::Event::Touch(TouchEvent::Down(event)) => {
                    let (x, y) = (event.x_transformed(1), event.y_transformed(1));
                    return Some(Event::Touched((x as f32, y as f32)));
                }
                _ => {}
            }
        }
    }

    fn scrolled(&mut self, by: [Option<f64>; 2], step: f64) -> Event {
        Event::Scrolled(by.map(|by| by.map_or(0, |by| self.scroll.add(by, step))))
    }

    fn added(&mut self, mut device: Device) {
        if device.config_tap_finger_count() > 0 {
            // Without a desktop's settings nobody can turn it on
            let _ = device.config_tap_set_enabled(true);
        }
        if device.has_capability(DeviceCapability::Keyboard) {
            device.led_update(self.lights());
            self.keyboards.push(device);
        }
    }

    fn lights(&self) -> Led {
        let mut lights = Led::empty();
        for (name, light) in [
            ("Num Lock", Led::NUMLOCK),
            ("Caps Lock", Led::CAPSLOCK),
            ("Scroll Lock", Led::SCROLLLOCK),
        ] {
            lights.set(light, self.keys.light(name));
        }
        lights
    }

    fn key(&mut self, code: u32, down: bool) -> Option<Event> {
        let mut event = None;
        if down {
            if let Some(number) = self.terminal(code) {
                event = Some(Event::Terminal(number));
            } else {
                let keys = self.keys.press(code);
                // A modifier doesn't end the repeating of another key
                if !keys.is_empty() {
                    self.repeat = match &keys[..] {
                        [key] if key.repeats() => Some(Repeat {
                            code,
                            key: *key,
                            next: Instant::now() + DELAY,
                        }),
                        _ => None,
                    };
                    event = Some(Event::Keys(keys));
                }
            }
        } else {
            self.repeat.take_if(|repeat| repeat.code == code);
        }
        self.moved(code, down);
        event
    }

    /// For the modifiers and the lights.
    fn moved(&mut self, code: u32, down: bool) {
        let before = self.lights();
        let layout = self.keys.layout();
        self.keys.moved(code, down);
        let after = self.lights();
        if before != after {
            for keyboard in &mut self.keyboards {
                keyboard.led_update(after);
            }
        }
        self.layout_changed = before != after || layout != self.keys.layout();
    }

    fn terminal(&self, code: u32) -> Option<u32> {
        if !self.keys.is_active("Control") || !self.keys.is_active("Mod1") {
            return None;
        }
        match code {
            F1..=F10 => Some(code - F1 + 1),
            F11 => Some(11),
            F12 => Some(12),
            _ => None,
        }
    }
}

/// A key, a movement, a click or a touch, and not the end of one.
fn is_somebody(event: &input::Event) -> bool {
    match event {
        input::Event::Keyboard(KeyboardEvent::Key(key)) => key.key_state() == KeyState::Pressed,
        input::Event::Pointer(PointerEvent::Button(button)) => {
            button.button_state() == ButtonState::Pressed
        }
        input::Event::Touch(touch) => {
            matches!(touch, TouchEvent::Down(_) | TouchEvent::Motion(_))
        }
        input::Event::Pointer(_) | input::Event::Gesture(_) | input::Event::Tablet(_) => true,
        _ => false,
    }
}

impl AsFd for Input {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.context.as_fd()
    }
}

/// With the layout of the boot splash, or the one a compositor would take.
fn keys(config: &Config) -> Keys {
    let mut keys = Keys::new();
    let variable = |name: &str| std::env::var(name).unwrap_or_default();
    let of_environment = Layout {
        model: variable("XKB_DEFAULT_MODEL"),
        layout: variable("XKB_DEFAULT_LAYOUT"),
        variant: variable("XKB_DEFAULT_VARIANT"),
        options: variable("XKB_DEFAULT_OPTIONS"),
    };
    let layout = if config.splash.layout.is_none() && !of_environment.layout.is_empty() {
        of_environment
    } else {
        keymap::layout(config).unwrap_or_else(|error| {
            tracing::error!("the keyboard has the layout \"us\" now. {error}");
            Layout {
                layout: "us".into(),
                ..Layout::default()
            }
        })
    };
    // Without a keymap nobody could log in
    let layouts = [layout, Layout::default()];
    let mut keymaps = layouts.iter().filter_map(greetlock_keys::compile);
    if !keymaps.any(|keymap| keys.set_keymap(keymap)) {
        tracing::error!("there is no keymap for the keyboard, are the files of xkb there?");
    }
    keys
}
