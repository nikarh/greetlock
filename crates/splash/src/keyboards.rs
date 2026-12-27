//! All keyboards, straight from the kernel and for nobody else.

use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsFd, BorrowedFd};
use std::rc::Rc;

use greetlock_display::{Devices, Open};
use greetlock_keys::{Key, Keys};
use greetlock_os::input::{self, EV_KEY, EV_LED, EV_SYN, Event, SYN_DROPPED, SYN_REPORT};
use zeroize::Zeroize;

const ENTER: u16 = 28;
const KEYPAD_ENTER: u16 = 96;
const DELETE: u16 = 111;
const KEYPAD_DELETE: u16 = 83;
const CONTROL: [u16; 2] = [29, 97];
const ALT: [u16; 2] = [56, 100];
const POWER: u16 = 116;

/// The lights: the kernel's number, xkb's name and the modifier behind it.
const LIGHTS: [(u16, &str, &str); 3] = [
    (0, "Num Lock", "Mod2"),
    (1, "Caps Lock", "Lock"),
    (2, "Scroll Lock", ""),
];

/// What somebody did with a keyboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pressed {
    Key(Key),
    Power,
    /// Ctrl+Alt+Del
    Reboot,
}

struct Keyboard {
    /// Below `/dev`
    name: String,
    file: File,
    down: Vec<u16>,
    /// Between a loss of events and the next complete report
    lost: bool,
}

pub struct Keyboards {
    devices: Rc<Devices>,
    keyboards: Vec<Keyboard>,
    keys: Keys,
    lights: [bool; LIGHTS.len()],
}

impl Keyboards {
    pub fn new(devices: Rc<Devices>, keys: Keys) -> Self {
        let mut keyboards = Self {
            devices,
            keyboards: Vec::new(),
            keys,
            lights: [false; LIGHTS.len()],
        };
        keyboards.find();
        keyboards
    }

    /// Opens all that aren't yet.
    pub fn find(&mut self) {
        for name in self.devices.list("input") {
            self.add(&name);
        }
    }

    pub fn add(&mut self, name: &str) {
        if !name.starts_with("input/event") || self.keyboards.iter().any(|k| k.name == name) {
            return;
        }
        match self.devices.open(name).and_then(if_keyboard) {
            Ok(Some(file)) => {
                let first = self.keyboards.is_empty();
                tracing::info!("reading the keyboard {name}");
                // What the firmware or the kernel turned on. Later ones follow what was typed on the others
                if first && let Ok(on) = input::lights_on(&file) {
                    let on: Vec<_> = LIGHTS
                        .iter()
                        .filter(|(light, _, modifier)| on.has(*light) && !modifier.is_empty())
                        .map(|(_, _, modifier)| *modifier)
                        .collect();
                    self.keys.lock(&on);
                    self.lights = self.lights_now();
                }
                let mut keyboard = Keyboard {
                    name: name.into(),
                    file,
                    down: Vec::new(),
                    lost: false,
                };
                if !first {
                    keyboard.show(self.lights);
                }
                self.keyboards.push(keyboard);
            }
            Ok(None) => {}
            Err(error) => tracing::warn!("can't read the keyboard {name}: {error}"),
        }
    }

    /// From now on others get the keys.
    pub fn close(&mut self) {
        while let Some(name) = self.keyboards.last().map(|k| k.name.clone()) {
            self.remove(&name);
        }
    }

    pub fn remove(&mut self, name: &str) {
        let Some(at) = self.keyboards.iter().position(|k| k.name == name) else {
            return;
        };
        for key in self.keyboards.swap_remove(at).down {
            self.keys.moved(key.into(), false);
        }
    }

    /// In the order that `read` takes.
    pub fn fds(&self) -> impl Iterator<Item = BorrowedFd<'_>> {
        self.keyboards.iter().map(|k| k.file.as_fd())
    }

    /// What was pressed on one of them since the last time.
    pub fn read(&mut self, index: usize) -> Vec<Pressed> {
        let mut pressed = Vec::new();
        let mut buffer = [0; Event::SIZE * 64];
        let mut gone = None;
        while let Some(keyboard) = self.keyboards.get_mut(index) {
            match keyboard.file.read(&mut buffer) {
                Ok(length) if length > 0 => {
                    let events = buffer.get(..length).unwrap_or_default();
                    let (events, _) = events.as_chunks::<{ Event::SIZE }>();
                    for event in events.iter().filter_map(|e| Event::read(e)) {
                        keyboard.take(event, &mut self.keys, &mut pressed);
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
                _ => {
                    gone = Some(keyboard.name.clone());
                    break;
                }
            }
        }
        buffer.zeroize();
        if let Some(gone) = gone {
            self.remove(&gone);
        }
        let lights = self.lights_now();
        if lights != self.lights {
            self.lights = lights;
            for keyboard in &mut self.keyboards {
                keyboard.show(lights);
            }
        }
        pressed
    }

    fn lights_now(&self) -> [bool; LIGHTS.len()] {
        LIGHTS.map(|(_, name, _)| self.keys.light(name))
    }

    pub fn keys(&self) -> &Keys {
        &self.keys
    }
}

impl Keyboard {
    fn take(&mut self, event: Event, keys: &mut Keys, pressed: &mut Vec<Pressed>) {
        match (event.kind, event.code) {
            (EV_SYN, SYN_DROPPED) => self.lost = true,
            (EV_SYN, SYN_REPORT) if self.lost => {
                self.lost = false;
                // Which keys went up in the meantime. Those that went down are lost
                let now = input::keys_down(&self.file).ok();
                self.down.retain(|key| {
                    let still = now.is_some_and(|now| now.has(*key));
                    if !still {
                        keys.moved((*key).into(), false);
                    }
                    still
                });
            }
            (EV_KEY, code) if !self.lost => match event.value {
                0 => {
                    self.down.retain(|key| *key != code);
                    keys.moved(code.into(), false);
                }
                1 => {
                    let holds = |any: [u16; 2]| any.iter().any(|key| self.down.contains(key));
                    if code == POWER {
                        pressed.push(Pressed::Power);
                    } else if [DELETE, KEYPAD_DELETE].contains(&code)
                        && holds(CONTROL)
                        && holds(ALT)
                    {
                        pressed.push(Pressed::Reboot);
                    } else {
                        pressed.extend(keys.press(code.into()).into_iter().map(Pressed::Key));
                    }
                    self.down.push(code);
                    keys.moved(code.into(), true);
                }
                // The kernel repeats keys that are held
                _ if self.down.contains(&code) => {
                    let again = keys.press(code.into()).into_iter().filter(|k| k.repeats());
                    pressed.extend(again.map(Pressed::Key));
                }
                _ => {}
            },
            _ => {}
        }
    }

    fn show(&mut self, lights: [bool; LIGHTS.len()]) {
        let mut events = Vec::with_capacity(Event::SIZE * (LIGHTS.len() + 1));
        for ((code, _, _), on) in LIGHTS.iter().zip(lights) {
            events.extend(
                Event {
                    kind: EV_LED,
                    code: *code,
                    value: on.into(),
                }
                .bytes(),
            );
        }
        events.extend(
            Event {
                kind: EV_SYN,
                code: SYN_REPORT,
                value: 0,
            }
            .bytes(),
        );
        // Not every keyboard has lights
        let _ = self.file.write_all(&events);
    }
}

/// None for what isn't a keyboard, such as a mouse.
/// Takes it for itself, if passwords can be typed on it.
fn if_keyboard(file: File) -> std::io::Result<Option<File>> {
    let keys = input::keys_it_has(&file)?;
    let types = keys.has(ENTER) || keys.has(KEYPAD_ENTER);
    if !types && !keys.has(POWER) {
        return Ok(None);
    }
    if types {
        input::grab(&file)?;
    }
    Ok(Some(file))
}
