//! What the C library and the kernel have and std doesn't, or only with `unsafe`.
#![allow(unsafe_code)]

pub mod accounts;
pub mod console;
pub mod files;
pub mod input;
pub mod mailbox;
pub mod power;
pub mod process;
pub mod screen;
mod shared_memory;
mod time;

pub use shared_memory::SharedMemory;
pub use time::LocalTime;
