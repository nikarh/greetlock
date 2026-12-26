//! Memory shared with the compositor, for pictures that don't come from the GPU.
#![allow(unsafe_code)]

use std::io;
use std::os::fd::AsFd;
use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use rustix::fs::MemfdFlags;
use rustix::mm::{MapFlags, ProtFlags};
use wayland_client::protocol::{wl_buffer::WlBuffer, wl_shm, wl_shm::WlShm};
use wayland_client::{Connection, Dispatch, QueueHandle, delegate_noop};

use super::App;

/// One picture. The compositor may read it, or write into it, while `busy`.
pub struct Buffer {
    pub buffer: WlBuffer,
    pub width: u32,
    pub height: u32,
    memory: NonNull<u8>,
    len: usize,
    busy: Arc<AtomicBool>,
}

/// Set when the compositor is done with the buffer.
pub struct Release(Arc<AtomicBool>);

impl Buffer {
    /// Filled with zeros.
    pub fn new(
        shm: &WlShm,
        qh: &QueueHandle<App>,
        (width, height): (u32, u32),
        stride: u32,
        format: wl_shm::Format,
    ) -> io::Result<Self> {
        let size = u64::from(stride) * u64::from(height);
        let too_large = |_| io::Error::other(format!("a buffer of {width}x{height} is too large"));
        let len = usize::try_from(size).map_err(too_large)?;
        let pool_size = i32::try_from(size).map_err(too_large)?;
        if len == 0 || stride < width.saturating_mul(4) {
            return Err(io::Error::other("an empty buffer"));
        }
        let file = rustix::fs::memfd_create("greetlock", MemfdFlags::CLOEXEC)?;
        rustix::fs::ftruncate(&file, size)?;
        // SAFETY: a new mapping of a file that is `len` long and that nobody can shrink but the compositor, which is
        // trusted with everything that is shown anyway.
        let memory = unsafe {
            rustix::mm::mmap(
                std::ptr::null_mut(),
                len,
                ProtFlags::READ | ProtFlags::WRITE,
                MapFlags::SHARED,
                &file,
                0,
            )?
        };
        let memory = NonNull::new(memory.cast()).ok_or(io::ErrorKind::OutOfMemory)?;
        let busy = Arc::new(AtomicBool::new(false));
        let pool = shm.create_pool(file.as_fd(), pool_size, qh, ());
        let buffer = pool.create_buffer(
            0,
            width.cast_signed(),
            height.cast_signed(),
            stride.cast_signed(),
            format,
            qh,
            Release(busy.clone()),
        );
        pool.destroy();
        Ok(Self {
            buffer,
            width,
            height,
            memory,
            len,
            busy,
        })
    }

    pub fn is_busy(&self) -> bool {
        self.busy.load(Ordering::Relaxed)
    }

    pub fn set_busy(&self) {
        self.busy.store(true, Ordering::Relaxed);
    }

    /// Only look at it, and write into it, while the compositor doesn't.
    pub fn data(&mut self) -> &mut [u8] {
        // SAFETY: the mapping is this long and lives as long as self. The kernel initialized it.
        unsafe { std::slice::from_raw_parts_mut(self.memory.as_ptr(), self.len) }
    }
}

impl AsRef<[u8]> for Buffer {
    fn as_ref(&self) -> &[u8] {
        // SAFETY: as above, and nothing writes into it: `data` needs it exclusively, the compositor is done with it.
        unsafe { std::slice::from_raw_parts(self.memory.as_ptr(), self.len) }
    }
}

impl Drop for Buffer {
    fn drop(&mut self) {
        self.buffer.destroy();
        // SAFETY: nothing borrows from the mapping any more. The compositor has its own.
        let _ = unsafe { rustix::mm::munmap(self.memory.as_ptr().cast(), self.len) };
    }
}

impl Dispatch<WlBuffer, Release> for App {
    fn event(
        _: &mut Self,
        _: &WlBuffer,
        _: <WlBuffer as wayland_client::Proxy>::Event,
        release: &Release,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        // `release` is its only event
        release.0.store(false, Ordering::Relaxed);
    }
}

delegate_noop!(App: ignore WlShm);
delegate_noop!(App: wayland_client::protocol::wl_shm_pool::WlShmPool);
