//! Keyboards as the kernel has them, `/dev/input/event*`.

use std::io;
use std::os::fd::AsFd;

use rustix::ioctl::{self, IntegerSetter, Opcode, opcode};

const GROUP: u8 = b'E';
pub const EV_SYN: u16 = 0;
pub const EV_KEY: u16 = 1;
pub const EV_LED: u16 = 0x11;
pub const SYN_REPORT: u16 = 0;
/// The kernel had to throw events away, as nobody read them in time.
pub const SYN_DROPPED: u16 = 3;

/// A bit for each key or light.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bits([u8; 96]);

impl Bits {
    #[must_use]
    pub fn has(&self, bit: u16) -> bool {
        self.0
            .get(usize::from(bit / 8))
            .is_some_and(|byte| byte & (1 << (bit % 8)) != 0)
    }
}

const fn read_bits(number: u8) -> Opcode {
    opcode::read::<Bits>(GROUP, number)
}

const KEYS_IT_HAS: Opcode = read_bits(0x20 + 1);
const KEYS_DOWN: Opcode = read_bits(0x18);
const LIGHTS_ON: Opcode = read_bits(0x19);
const GRAB: Opcode = opcode::write::<i32>(GROUP, 0x90);

fn bits<const OPCODE: Opcode>(device: impl AsFd) -> io::Result<Bits> {
    // The kernel only writes as many bytes as it has bits for
    let mut bits = Bits([0; 96]);
    // SAFETY: these four opcodes write at most as many bytes as their size says, which is the one of `Bits`, where any
    // bytes are valid.
    unsafe {
        ioctl::ioctl(device, ioctl::Updater::<OPCODE, Bits>::new(&mut bits))?;
    }
    Ok(bits)
}

pub fn keys_it_has(device: impl AsFd) -> io::Result<Bits> {
    bits::<KEYS_IT_HAS>(device)
}

pub fn keys_down(device: impl AsFd) -> io::Result<Bits> {
    bits::<KEYS_DOWN>(device)
}

pub fn lights_on(device: impl AsFd) -> io::Result<Bits> {
    bits::<LIGHTS_ON>(device)
}

/// From now on nobody else gets its keys, not even the console, until it is let go or closed. `EBUSY` if somebody else
/// has it.
pub fn grab(device: impl AsFd, on: bool) -> io::Result<()> {
    // SAFETY: takes a number, not a pointer.
    unsafe { ioctl::ioctl(device, IntegerSetter::<GRAB>::new_usize(on.into()))? };
    Ok(())
}

/// One `struct input_event`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Event {
    pub kind: u16,
    pub code: u16,
    pub value: i32,
}

impl Event {
    pub const SIZE: usize = size_of::<libc::input_event>();
    /// The time comes first.
    const START: usize = Self::SIZE - 8;

    #[must_use]
    pub fn read(bytes: &[u8]) -> Option<Self> {
        let [k0, k1, c0, c1, v0, v1, v2, v3] = *bytes.get(Self::START..)?.first_chunk()?;
        Some(Self {
            kind: u16::from_ne_bytes([k0, k1]),
            code: u16::from_ne_bytes([c0, c1]),
            value: i32::from_ne_bytes([v0, v1, v2, v3]),
        })
    }

    /// To write it to the device, which turns lights on and off.
    #[must_use]
    pub fn bytes(self) -> [u8; Self::SIZE] {
        let mut bytes = [0; Self::SIZE];
        let parts = [
            &self.kind.to_ne_bytes()[..],
            &self.code.to_ne_bytes(),
            &self.value.to_ne_bytes(),
        ];
        let to = bytes.iter_mut().skip(Self::START);
        for (to, from) in to.zip(parts.into_iter().flatten()) {
            *to = *from;
        }
        bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_go_both_ways() {
        let event = Event {
            kind: EV_KEY,
            code: 0x1234,
            value: -2,
        };
        assert_eq!(Event::read(&event.bytes()), Some(event));
        assert_eq!(Event::read(&[0; Event::SIZE - 1]), None);
    }

    #[test]
    fn bits_are_counted_from_the_first_byte() {
        let mut bits = Bits([0; 96]);
        bits.0[3] = 0b100;
        assert!(bits.has(26) && !bits.has(25) && !bits.has(u16::MAX));
    }

    #[test]
    fn other_files_are_errors() {
        let file = std::fs::File::open("/dev/null").unwrap();
        assert!(keys_it_has(&file).is_err());
        assert!(grab(&file, true).is_err());
    }
}
