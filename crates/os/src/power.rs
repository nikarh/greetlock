//! Whether the machine runs on its battery.

use std::io;
use std::path::Path;

use rustix::net::netlink::{KOBJECT_UEVENT, SocketAddrNetlink};
use rustix::net::{AddressFamily, RecvFlags, SocketFlags, SocketType};

const SUPPLIES: &str = "/sys/class/power_supply";

/// False if there is no battery, or if nobody knows.
#[must_use]
pub fn on_battery() -> bool {
    is_on_battery(Path::new(SUPPLIES))
}

fn is_on_battery(supplies: &Path) -> bool {
    let Ok(supplies) = std::fs::read_dir(supplies) else {
        return false;
    };
    let mut discharging = false;
    for supply in supplies.flatten() {
        let is = |name: &str, value: &str| {
            std::fs::read_to_string(supply.path().join(name)).is_ok_and(|text| text.trim() == value)
        };
        // The battery of a mouse or a headset
        if is("scope", "Device") {
            continue;
        }
        // A weak charger may not keep up with what the machine needs
        if is("type", "Mains") && is("online", "1") {
            return false;
        }
        discharging |= is("type", "Battery") && is("status", "Discharging");
    }
    discharging
}

/// Calls `changed` at the start, and whenever the kernel says something about a battery or a charger.
pub fn watch(changed: impl Fn()) -> io::Result<()> {
    /// Of the kernel itself, udev has another one
    const KERNEL: u32 = 1;
    let socket = rustix::net::socket_with(
        AddressFamily::NETLINK,
        SocketType::DGRAM,
        SocketFlags::CLOEXEC,
        Some(KOBJECT_UEVENT),
    )?;
    rustix::net::bind(&socket, &SocketAddrNetlink::new(0, KERNEL))?;
    // Only now, so that no change gets lost in between
    changed();
    let mut event = vec![0; 8192];
    loop {
        match rustix::net::recv(&socket, &mut event, RecvFlags::empty()) {
            Ok((length, _)) => {
                let event = event.get(..length).unwrap_or_default();
                if event
                    .split(|byte| *byte == 0)
                    .any(|line| line == b"SUBSYSTEM=power_supply")
                {
                    changed();
                }
            }
            // Some got lost
            Err(rustix::io::Errno::NOBUFS) => changed(),
            Err(rustix::io::Errno::INTR) => {}
            Err(error) => return Err(error.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_when_the_battery_is_used() {
        let folder = std::env::temp_dir().join(format!("greetlock-power-{}", std::process::id()));
        let supply = |name: &str, files: &[(&str, &str)]| {
            let folder = folder.join(name);
            std::fs::create_dir_all(&folder).unwrap();
            for (file, text) in files {
                std::fs::write(folder.join(file), format!("{text}\n")).unwrap();
            }
        };
        assert!(!is_on_battery(&folder), "a desktop");
        supply(
            "mouse",
            &[
                ("type", "Battery"),
                ("scope", "Device"),
                ("status", "Discharging"),
            ],
        );
        assert!(!is_on_battery(&folder), "a desktop with a mouse");
        supply("BAT0", &[("type", "Battery"), ("status", "Discharging")]);
        assert!(is_on_battery(&folder));
        supply("AC", &[("type", "Mains"), ("online", "0")]);
        assert!(is_on_battery(&folder));
        supply("AC", &[("online", "1")]);
        assert!(!is_on_battery(&folder), "plugged in");
        supply("AC", &[("online", "0")]);
        supply("BAT0", &[("status", "Not charging")]);
        assert!(!is_on_battery(&folder), "full, from a charger over USB");
        std::fs::remove_dir_all(folder).unwrap();
    }
}
