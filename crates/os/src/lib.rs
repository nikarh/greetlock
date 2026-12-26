//! What the C library and the kernel have and std doesn't, or only with `unsafe`.
#![allow(unsafe_code)]

pub mod accounts;
pub mod process;
mod shared_memory;
mod time;

pub use shared_memory::SharedMemory;
pub use time::LocalTime;
