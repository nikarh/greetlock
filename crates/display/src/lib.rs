//! Displays straight on the kernel's drivers, for the boot splash and for a login screen without a compositor.
//!
//! Both light a display the same way, so that one can take over from the other without a visible change.

#![forbid(unsafe_code)]

mod devices;
pub mod monitor;
mod screens;
mod shown;
mod uevent;

pub use devices::{Devices, Open};
pub use screens::{Card, Cards, Picture, Plugged, Scales, Screen, paint, plugged};
pub use shown::Shown;
pub use uevent::{Action, Event, Uevents};
