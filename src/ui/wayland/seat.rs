//! Keyboards, pointers and touchscreens, of all seats.
#![allow(clippy::cast_possible_truncation)]

use std::os::fd::OwnedFd;
use std::time::{Duration, Instant};

use greetlock_keys::{Key, Keys};
use wayland_client::protocol::wl_keyboard::{self, WlKeyboard};
use wayland_client::protocol::wl_pointer::{self, WlPointer};
use wayland_client::protocol::wl_seat::{self, WlSeat};
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::protocol::wl_touch::{self, WlTouch};
use wayland_client::{Connection, Dispatch, QueueHandle, WEnum, delegate_noop};
use wayland_protocols::wp::cursor_shape::v1::client::{
    wp_cursor_shape_device_v1::{Shape, WpCursorShapeDeviceV1},
    wp_cursor_shape_manager_v1::WpCursorShapeManagerV1,
};

use super::App;
use crate::ui::Scroll;

const LEFT_BUTTON: u32 = 0x110;

pub struct Seat {
    pub id: u32,
    seat: WlSeat,
    keyboard: Option<Keyboard>,
    pointer: Option<Pointer>,
    touch: Option<WlTouch>,
}

struct Keyboard {
    keyboard: WlKeyboard,
    keys: Keys,
    delay: Duration,
    interval: Option<Duration>,
}

struct Pointer {
    pointer: WlPointer,
    shapes: Option<WpCursorShapeDeviceV1>,
    serial: u32,
    /// The surface it is over and where, in logical pixels
    at: Option<(WlSurface, f64, f64)>,
    shape: Option<Shape>,
    /// The events until the next `Frame` only turned the displays on
    woke: bool,
    /// With fingers, a wheel says how many notches
    scroll: Scroll,
    wheel: bool,
}

/// A key that is held down.
pub struct Repeat {
    keyboard: WlKeyboard,
    code: u32,
    key: Key,
    pub next: Instant,
    interval: Duration,
}

impl Seat {
    pub fn new(id: u32, seat: WlSeat) -> Self {
        Self {
            id,
            seat,
            keyboard: None,
            pointer: None,
            touch: None,
        }
    }
}

impl Drop for Seat {
    fn drop(&mut self) {
        if let Some(keyboard) = &self.keyboard {
            keyboard.keyboard.release();
        }
        if let Some(pointer) = &self.pointer {
            if let Some(shapes) = &pointer.shapes {
                shapes.destroy();
            }
            pointer.pointer.release();
        }
        if let Some(touch) = &self.touch {
            touch.release();
        }
    }
}

impl Keyboard {
    fn new(keyboard: WlKeyboard) -> Self {
        Self {
            keyboard,
            keys: Keys::new(),
            delay: Duration::from_millis(400),
            interval: Some(Duration::from_millis(40)),
        }
    }
}

impl App {
    fn seat(&mut self, id: u32) -> Option<&mut Seat> {
        self.seats.iter_mut().find(|s| s.id == id)
    }

    fn keyboard(&mut self, seat: u32) -> Option<&mut Keyboard> {
        self.seat(seat)?.keyboard.as_mut()
    }

    fn pointer(&mut self, seat: u32) -> Option<&mut Pointer> {
        self.seat(seat)?.pointer.as_mut()
    }

    /// Somebody did something. Returns whether that only turned the displays on. It does nothing else: nobody has seen
    /// what it would be for.
    fn is_used(&mut self) -> bool {
        let dark = self.is_dark();
        self.core.stay_on();
        dark
    }

    fn pointer_used(&mut self, seat: u32) -> bool {
        let woke = self.is_used();
        self.pointer(seat).is_some_and(|pointer| {
            pointer.woke |= woke;
            pointer.woke
        })
    }

    fn key_pressed(&mut self, seat: u32, code: u32) {
        if self.is_used() {
            return;
        }
        let Some(keyboard) = self.keyboard(seat) else {
            return;
        };
        let keys = keyboard.keys.press(code);
        let repeat = match (&keys[..], keyboard.interval) {
            ([key], Some(interval)) if key.repeats() => Some(Repeat {
                keyboard: keyboard.keyboard.clone(),
                code,
                key: *key,
                next: Instant::now() + keyboard.delay,
                interval,
            }),
            _ => None,
        };
        // A modifier doesn't end the repeating of another key
        if !keys.is_empty() {
            self.repeat = repeat;
        }
        for key in keys.iter() {
            self.core.key(*key);
        }
        self.hide_pointers();
    }

    pub fn repeat_keys(&mut self, now: Instant) {
        let Some(repeat) = self.repeat.as_mut().filter(|r| r.next <= now) else {
            return;
        };
        // After a pause of the process not all that were missed at once
        repeat.next = (repeat.next + repeat.interval).max(now);
        let key = repeat.key;
        self.core.key(key);
    }

    fn layout_changed(&mut self, seat: u32) {
        let mut seats = self.seats.iter().filter(|s| s.id == seat);
        if let Some(keyboard) = seats.find_map(|s| s.keyboard.as_ref()) {
            self.core.keys_changed(&keyboard.keys);
        }
    }

    /// The pointer appears when it moves.
    fn show_pointer(&mut self, seat: u32) {
        let hide = self.core.config.general.hide_cursor;
        let Some((surface, x, y)) = self.pointer(seat).and_then(|p| p.at.clone()) else {
            return;
        };
        self.point(&surface, Some((x, y)));
        let clickable = self.action_at(&surface, x, y).is_some();
        let Some(pointer) = self.pointer(seat) else {
            return;
        };
        let shape = if clickable {
            Shape::Pointer
        } else {
            Shape::Default
        };
        if hide && !clickable && pointer.shape.is_none() {
            return;
        }
        if pointer.shape != Some(shape)
            && let Some(shapes) = &pointer.shapes
        {
            shapes.set_shape(pointer.serial, shape);
            pointer.shape = Some(shape);
        }
    }

    fn hide_pointers(&mut self) {
        for pointer in self.seats.iter_mut().filter_map(|s| s.pointer.as_mut()) {
            if pointer.shape.take().is_some() {
                pointer.pointer.set_cursor(pointer.serial, None, 0, 0);
            }
        }
    }
}

impl Dispatch<WlSeat, u32> for App {
    fn event(
        app: &mut Self,
        _: &WlSeat,
        event: wl_seat::Event,
        id: &u32,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(capabilities),
        } = event
        else {
            return;
        };
        let shapes = app.globals.cursor_shape.clone();
        let Some(seat) = app.seat(*id) else { return };
        let has = |capability| capabilities.contains(capability);
        if has(wl_seat::Capability::Keyboard) {
            if seat.keyboard.is_none() {
                seat.keyboard = Some(Keyboard::new(seat.seat.get_keyboard(qh, *id)));
            }
        } else if let Some(keyboard) = seat.keyboard.take() {
            keyboard.keyboard.release();
        }
        if has(wl_seat::Capability::Pointer) {
            if seat.pointer.is_none() {
                let pointer = seat.seat.get_pointer(qh, *id);
                seat.pointer = Some(Pointer {
                    shapes: shapes.map(|s| s.get_pointer(&pointer, qh, ())),
                    pointer,
                    serial: 0,
                    at: None,
                    shape: None,
                    woke: false,
                    scroll: Scroll::default(),
                    wheel: false,
                });
            }
        } else if let Some(pointer) = seat.pointer.take() {
            if let Some(shapes) = pointer.shapes {
                shapes.destroy();
            }
            pointer.pointer.release();
        }
        if has(wl_seat::Capability::Touch) {
            if seat.touch.is_none() {
                seat.touch = Some(seat.seat.get_touch(qh, *id));
            }
        } else if let Some(touch) = seat.touch.take() {
            touch.release();
        }
    }
}

impl Dispatch<WlKeyboard, u32> for App {
    fn event(
        app: &mut Self,
        proxy: &WlKeyboard,
        event: wl_keyboard::Event,
        seat: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_keyboard::Event::Keymap {
                format: WEnum::Value(wl_keyboard::KeymapFormat::XkbV1),
                fd,
                size,
            } => {
                let Some(keyboard) = app.keyboard(*seat) else {
                    return;
                };
                if !read_keymap(&fd, size).is_some_and(|text| keyboard.keys.set_keymap(text)) {
                    tracing::error!("the keymap of the compositor can't be used");
                }
                app.layout_changed(*seat);
            }
            wl_keyboard::Event::Key {
                key,
                state: WEnum::Value(state),
                ..
            } => match state {
                wl_keyboard::KeyState::Pressed => app.key_pressed(*seat, key),
                wl_keyboard::KeyState::Released => {
                    app.repeat
                        .take_if(|r| r.code == key && r.keyboard == *proxy);
                }
                _ => {}
            },
            wl_keyboard::Event::Leave { .. } => {
                app.repeat = None;
            }
            wl_keyboard::Event::Modifiers {
                mods_depressed,
                mods_latched,
                mods_locked,
                group,
                ..
            } => {
                if let Some(keyboard) = app.keyboard(*seat) {
                    let keys = &mut keyboard.keys;
                    keys.set_modifiers(mods_depressed, mods_latched, mods_locked, group);
                    app.layout_changed(*seat);
                }
            }
            wl_keyboard::Event::RepeatInfo { rate, delay } => {
                if let Some(keyboard) = app.keyboard(*seat) {
                    let rate = u32::try_from(rate).ok().filter(|r| *r > 0);
                    keyboard.interval = rate.map(|rate| Duration::from_secs(1) / rate);
                    keyboard.delay = Duration::from_millis(u64::try_from(delay).unwrap_or(400));
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<WlPointer, u32> for App {
    fn event(
        app: &mut Self,
        proxy: &WlPointer,
        event: wl_pointer::Event,
        seat: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_pointer::Event::Enter {
                serial,
                surface,
                surface_x,
                surface_y,
            } => {
                let hide = app.core.config.general.hide_cursor;
                let Some(pointer) = app.pointer(*seat) else {
                    return;
                };
                pointer.serial = serial;
                pointer.at = Some((surface, surface_x, surface_y));
                pointer.shape = None;
                if hide {
                    proxy.set_cursor(serial, None, 0, 0);
                } else {
                    app.show_pointer(*seat);
                }
            }
            wl_pointer::Event::Leave { surface, .. } => {
                app.point(&surface, None);
                if let Some(pointer) = app.pointer(*seat) {
                    pointer.at = None;
                    pointer.shape = None;
                }
            }
            wl_pointer::Event::Motion {
                surface_x,
                surface_y,
                ..
            } => {
                let Some(at) = app.pointer(*seat).and_then(|p| p.at.as_mut()) else {
                    return;
                };
                // Some compositors say it again when a surface or display changes below it
                let moved = (at.1, at.2) != (surface_x, surface_y);
                (at.1, at.2) = (surface_x, surface_y);
                if !(moved && app.pointer_used(*seat)) {
                    app.show_pointer(*seat);
                }
            }
            wl_pointer::Event::Button {
                button,
                state: WEnum::Value(wl_pointer::ButtonState::Pressed),
                ..
            } => {
                if app.pointer_used(*seat) || button != LEFT_BUTTON {
                    return;
                }
                if let Some((surface, x, y)) = app.pointer(*seat).and_then(|p| p.at.clone()) {
                    app.click(&surface, x, y);
                }
            }
            wl_pointer::Event::AxisSource {
                axis_source: WEnum::Value(source),
            } => {
                if let Some(pointer) = app.pointer(*seat) {
                    pointer.wheel = source == wl_pointer::AxisSource::Wheel;
                }
            }
            wl_pointer::Event::Axis { value, .. } => {
                if app.pointer_used(*seat) {
                    return;
                }
                if let Some(pointer) = app.pointer(*seat).filter(|p| !p.wheel) {
                    let steps = pointer.scroll.add(value, Scroll::FINGERS);
                    app.core.scroll(steps);
                }
            }
            wl_pointer::Event::AxisDiscrete { discrete, .. } => {
                if !app.pointer_used(*seat) {
                    app.core.scroll(discrete as isize);
                }
            }
            wl_pointer::Event::Frame => {
                if let Some(pointer) = app.pointer(*seat) {
                    pointer.woke = false;
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<WlTouch, u32> for App {
    fn event(
        app: &mut Self,
        _: &WlTouch,
        event: wl_touch::Event,
        _: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_touch::Event::Down { surface, x, y, .. } => {
                if !app.is_used() {
                    app.click(&surface, x, y);
                }
            }
            wl_touch::Event::Motion { .. } => {
                app.is_used();
            }
            _ => {}
        }
    }
}

delegate_noop!(App: WpCursorShapeManagerV1);
delegate_noop!(App: WpCursorShapeDeviceV1);

fn read_keymap(file: &OwnedFd, size: u32) -> Option<String> {
    let mut text = vec![0; size as usize];
    let mut read = 0;
    // Not from where the file is at, which others that have it too can move
    while let Some(rest) = text.get_mut(read..).filter(|rest| !rest.is_empty()) {
        match rustix::io::pread(file, rest, read as u64) {
            Ok(0) => break,
            Ok(length) => read += length,
            Err(rustix::io::Errno::INTR) => {}
            Err(_) => return None,
        }
    }
    // It ends with a zero
    text.truncate(text.iter().take(read).position(|b| *b == 0).unwrap_or(read));
    String::from_utf8(text).ok()
}
