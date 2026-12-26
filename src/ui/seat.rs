//! Keyboards, pointers and touchscreens, of all seats.
#![allow(clippy::cast_possible_truncation)]

use std::os::fd::OwnedFd;
use std::time::{Duration, Instant};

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
use xkbcommon::xkb;
use xkbcommon::xkb::keysyms;
use zeroize::Zeroize;

use super::App;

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
    context: xkb::Context,
    state: Option<xkb::State>,
    compose: Option<xkb::compose::State>,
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
}

/// What a key means here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Character(char),
    Enter,
    Escape,
    Delete,
    Clear,
    Up,
    Down,
    Left,
    Right,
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
        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let locale = ["LC_ALL", "LC_CTYPE", "LANG"]
            .iter()
            .find_map(|name| std::env::var_os(name).filter(|v| !v.is_empty()))
            .unwrap_or_else(|| "C.UTF-8".into());
        let compose =
            xkb::compose::Table::new_from_locale(&context, &locale, xkb::compose::COMPILE_NO_FLAGS)
                .ok()
                .map(|table| xkb::compose::State::new(&table, xkb::compose::STATE_NO_FLAGS));
        Self {
            keyboard,
            context,
            state: None,
            compose,
            delay: Duration::from_millis(400),
            interval: Some(Duration::from_millis(40)),
        }
    }

    fn is_active(&self, modifier: &str) -> bool {
        self.state
            .as_ref()
            .is_some_and(|s| s.mod_name_is_active(modifier, xkb::STATE_MODS_EFFECTIVE))
    }

    /// The keys that a press stands for. A finished compose sequence may be several characters.
    fn press(&mut self, code: u32) -> Vec<Key> {
        let Some(state) = &self.state else {
            return Vec::new();
        };
        // The kernel's codes start 8 later in X, and so in xkb
        let symbol = state.key_get_one_sym((code + 8).into());
        let control = self.is_active(xkb::MOD_NAME_CTRL);
        let key = match symbol.raw() {
            keysyms::KEY_Return | keysyms::KEY_KP_Enter | keysyms::KEY_ISO_Enter => Key::Enter,
            keysyms::KEY_Escape => Key::Escape,
            keysyms::KEY_BackSpace | keysyms::KEY_Delete | keysyms::KEY_u | keysyms::KEY_a
                if control =>
            {
                Key::Clear
            }
            keysyms::KEY_BackSpace | keysyms::KEY_Delete => Key::Delete,
            keysyms::KEY_j | keysyms::KEY_m if control => Key::Enter,
            keysyms::KEY_h if control => Key::Delete,
            keysyms::KEY_Up | keysyms::KEY_KP_Up => Key::Up,
            keysyms::KEY_Down | keysyms::KEY_KP_Down => Key::Down,
            keysyms::KEY_Left | keysyms::KEY_KP_Left => Key::Left,
            keysyms::KEY_Right | keysyms::KEY_KP_Right => Key::Right,
            // Shortcuts are not text
            _ if control
                || self.is_active(xkb::MOD_NAME_ALT)
                || self.is_active(xkb::MOD_NAME_LOGO) =>
            {
                return Vec::new();
            }
            _ => return self.compose(symbol),
        };
        if let Some(compose) = &mut self.compose {
            compose.reset();
        }
        vec![key]
    }

    fn compose(&mut self, symbol: xkb::Keysym) -> Vec<Key> {
        if let Some(compose) = &mut self.compose
            && compose.feed(symbol) == xkb::compose::FeedResult::Accepted
        {
            match compose.status() {
                xkb::compose::Status::Composing | xkb::compose::Status::Cancelled => {
                    return Vec::new();
                }
                xkb::compose::Status::Composed => {
                    let mut text = compose.utf8().unwrap_or_default();
                    let keys = text.chars().filter(|c| !c.is_control()).map(Key::Character);
                    let keys = keys.collect();
                    text.zeroize();
                    return keys;
                }
                xkb::compose::Status::Nothing => {}
            }
        }
        let character = char::from_u32(xkb::keysym_to_utf32(symbol));
        let character = character.filter(|c| !c.is_control());
        character.map(Key::Character).into_iter().collect()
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

    fn key_pressed(&mut self, seat: u32, code: u32) {
        let Some(keyboard) = self.keyboard(seat) else {
            return;
        };
        let keys = keyboard.press(code);
        let repeats = |key: Key| !matches!(key, Key::Enter | Key::Escape | Key::Clear);
        let repeat = match (keys.as_slice(), keyboard.interval) {
            ([key], Some(interval)) if repeats(*key) => Some(Repeat {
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
        for key in keys {
            self.key(key);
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
        self.key(key);
    }

    fn layout_changed(&mut self, seat: u32) {
        let Some(state) = self.keyboard(seat).and_then(|k| k.state.as_ref()) else {
            return;
        };
        let index = state.serialize_layout(xkb::STATE_LAYOUT_EFFECTIVE);
        let caps_lock = state.mod_name_is_active(xkb::MOD_NAME_CAPS, xkb::STATE_MODS_EFFECTIVE);
        let layout = state.get_keymap().layout_get_name(index).to_owned();
        let variables = &mut self.state.variables;
        variables.other_layout = if index > 0 {
            layout.clone()
        } else {
            String::new()
        };
        variables.layout = layout;
        self.state.field.caps_lock = caps_lock;
        self.redraw();
    }

    /// The pointer appears when it moves.
    fn show_pointer(&mut self, seat: u32) {
        let hide = self.config.general.hide_cursor;
        let Some((surface, x, y)) = self.pointer(seat).and_then(|p| p.at.clone()) else {
            return;
        };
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
                let keymap = read_keymap(&fd, size).and_then(|text| {
                    xkb::Keymap::new_from_string(
                        &keyboard.context,
                        text,
                        xkb::KEYMAP_FORMAT_TEXT_V1,
                        xkb::KEYMAP_COMPILE_NO_FLAGS,
                    )
                });
                if let Some(keymap) = keymap {
                    keyboard.state = Some(xkb::State::new(&keymap));
                } else {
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
                if let Some(state) = app.keyboard(*seat).and_then(|k| k.state.as_mut()) {
                    state.update_mask(mods_depressed, mods_latched, mods_locked, 0, 0, group);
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
                let hide = app.config.general.hide_cursor;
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
            wl_pointer::Event::Leave { .. } => {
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
                if let Some(at) = app.pointer(*seat).and_then(|p| p.at.as_mut()) {
                    (at.1, at.2) = (surface_x, surface_y);
                    app.show_pointer(*seat);
                }
            }
            wl_pointer::Event::Button {
                button: LEFT_BUTTON,
                state: WEnum::Value(wl_pointer::ButtonState::Pressed),
                ..
            } => {
                if let Some((surface, x, y)) = app.pointer(*seat).and_then(|p| p.at.clone()) {
                    app.click(&surface, x, y);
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
        if let wl_touch::Event::Down { surface, x, y, .. } = event {
            app.click(&surface, x, y);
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
