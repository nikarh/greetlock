//! All keyboards, straight from the kernel, and for nobody else while a password can be typed.

use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsFd, BorrowedFd};
use std::rc::Rc;

use greetlock_display::{Devices, Open};
use greetlock_keys::Keys;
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
#[allow(clippy::large_enum_variant)]
pub enum Pressed {
    /// Not in a queue, where they would stay in memory
    Keys(greetlock_keys::Pressed),
    Power,
    /// Ctrl+Alt+Del, on a keyboard that the kernel's console doesn't hear
    Reboot,
}

struct Keyboard {
    /// Below `/dev`
    name: String,
    file: File,
    down: Vec<u16>,
    hears: Hears,
    /// Between a loss of events and the next complete report
    lost: bool,
}

/// Who gets the keys of a keyboard.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Hears {
    /// Always everybody: it has a power key and none for a password
    Power,
    Everybody,
    /// Not us either, as somebody else wouldn't let go of it. That was said
    SomebodyElse,
    OnlyUs,
}

pub struct Keyboards {
    devices: Rc<Devices>,
    keyboards: Vec<Keyboard>,
    keys: Keys,
    lights: [bool; LIGHTS.len()],
    /// Nobody else gets the keys
    alone: bool,
}

impl Keyboards {
    /// `alone`: nobody else gets the keys.
    pub fn new(devices: Rc<Devices>, keys: Keys, alone: bool) -> Self {
        let mut keyboards = Self {
            devices,
            keyboards: Vec::new(),
            keys,
            lights: [false; LIGHTS.len()],
            alone,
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
            Ok(Some((file, types))) => {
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
                    hears: if types {
                        Hears::Everybody
                    } else {
                        Hears::Power
                    },
                    lost: false,
                };
                keyboard.keep(self.alone);
                if !first {
                    keyboard.show(self.lights);
                }
                self.keyboards.push(keyboard);
            }
            Ok(None) => {}
            Err(error) => tracing::warn!("can't read the keyboard {name}: {error}"),
        }
    }

    /// Whether anybody else gets the keys. Others may want a keyboard for themselves too, such as what gives keys another
    /// meaning, and they only ask once.
    pub fn keep(&mut self, alone: bool) {
        self.alone = alone;
        for keyboard in &mut self.keyboards {
            keyboard.keep(alone);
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

    /// The next that was pressed on one of them, until there is nothing more for now.
    pub fn read(&mut self, index: usize) -> Option<Pressed> {
        let mut buffer = [0; Event::SIZE];
        let mut gone = None;
        while let Some(keyboard) = self.keyboards.get_mut(index) {
            match keyboard.file.read(&mut buffer) {
                // Always whole ones
                Ok(length) if length > 0 => {
                    let event = Event::read(&buffer);
                    buffer.zeroize();
                    let pressed = event.and_then(|event| keyboard.take(event, &mut self.keys));
                    if pressed.is_some() {
                        return pressed;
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
        None
    }

    fn lights_now(&self) -> [bool; LIGHTS.len()] {
        LIGHTS.map(|(_, name, _)| self.keys.light(name))
    }

    pub fn keys(&self) -> &Keys {
        &self.keys
    }
}

impl Keyboard {
    fn keep(&mut self, alone: bool) {
        // The rest of a key that is held, such as the Enter of an answer, isn't for others either
        self.hears = match (self.hears, alone) {
            (Hears::Everybody | Hears::SomebodyElse, true) => match input::grab(&self.file, true) {
                Ok(()) => Hears::OnlyUs,
                // Its keys come from whoever has it, if at all
                Err(error) => {
                    if self.hears == Hears::Everybody {
                        tracing::warn!("can't have the keyboard {} alone: {error}", self.name);
                    }
                    Hears::SomebodyElse
                }
            },
            (Hears::OnlyUs, false) if self.down.is_empty() => {
                // Fails only if it is gone
                let _ = input::grab(&self.file, false);
                Hears::Everybody
            }
            (Hears::SomebodyElse, false) => Hears::Everybody,
            (hears, _) => hears,
        };
    }

    fn take(&mut self, event: Event, keys: &mut Keys) -> Option<Pressed> {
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
                    let pressed = if code == POWER {
                        Pressed::Power
                    } else if self.hears == Hears::OnlyUs
                        && [DELETE, KEYPAD_DELETE].contains(&code)
                        && holds(CONTROL)
                        && holds(ALT)
                    {
                        Pressed::Reboot
                    } else {
                        Pressed::Keys(keys.press(code.into()))
                    };
                    self.down.push(code);
                    keys.moved(code.into(), true);
                    return Some(pressed);
                }
                // The kernel repeats keys that are held
                _ if self.down.contains(&code) => {
                    let again = keys.press(code.into());
                    if again.iter().all(|key| key.repeats()) {
                        return Some(Pressed::Keys(again));
                    }
                }
                _ => {}
            },
            _ => {}
        }
        None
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

/// None for what isn't a keyboard, such as a mouse. Otherwise also whether passwords can be typed on it.
fn if_keyboard(file: File) -> std::io::Result<Option<(File, bool)>> {
    let keys = input::keys_it_has(&file)?;
    let types = keys.has(ENTER) || keys.has(KEYPAD_ENTER);
    Ok((types || keys.has(POWER)).then_some((file, types)))
}
