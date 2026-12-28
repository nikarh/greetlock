//! Drawing without a compositor, straight into buffers that the display scans out: EGL on a card through libgbm, which
//! is only loaded when this is used. Nothing is copied.

use std::ffi::c_void;
use std::os::fd::{AsRawFd, BorrowedFd, OwnedFd};
use std::rc::Rc;

use greetlock_render::{Error, Op};
use khronos_egl as egl;

use super::{Display, Gl, fail};

pub(crate) const PLATFORM_GBM: egl::Enum = 0x31D7;
/// `DRM_FORMAT_XRGB8888`
pub(crate) const XRGB8888: u32 = 0x3432_5258;
const USE_SCANOUT: u32 = 1;
const USE_RENDERING: u32 = 4;

type CreateDevice = unsafe extern "C" fn(i32) -> *mut c_void;
type DestroyDevice = unsafe extern "C" fn(*mut c_void);
type CreateSurface = unsafe extern "C" fn(*mut c_void, u32, u32, u32, u32) -> *mut c_void;
type OnSurface = unsafe extern "C" fn(*mut c_void) -> *mut c_void;
type Release = unsafe extern "C" fn(*mut c_void, *mut c_void);
type ModifierOf = unsafe extern "C" fn(*mut c_void) -> u64;
type PlanesOf = unsafe extern "C" fn(*mut c_void) -> i32;
/// The union `gbm_bo_handle` is returned as the largest of its members
type HandleOfPlane = unsafe extern "C" fn(*mut c_void, i32) -> u64;
type OfPlane = unsafe extern "C" fn(*mut c_void, i32) -> u32;

/// A card as libgbm sees it.
pub(crate) struct Gbm {
    device: *mut c_void,
    destroy_device: DestroyDevice,
    create_surface: CreateSurface,
    destroy_surface: DestroyDevice,
    lock_front: OnSurface,
    release: Release,
    modifier: ModifierOf,
    planes: PlanesOf,
    handle: HandleOfPlane,
    stride: OfPlane,
    offset: OfPlane,
    /// The device uses it
    _card: OwnedFd,
    /// The functions above are in it
    _library: libloading::Library,
}

impl Gbm {
    fn open(card: BorrowedFd<'_>) -> Result<Self, Error> {
        let card = card.try_clone_to_owned().map_err(|e| fail("card", e))?;
        // SAFETY: libgbm's initializers are made to run, and the types are those of its functions in `gbm.h`. The
        // library and the card are kept for as long as the device.
        unsafe {
            let library = libloading::Library::new("libgbm.so.1").map_err(|e| fail("libgbm", e))?;
            macro_rules! find {
                ($name:literal) => {
                    *library.get($name).map_err(|e| fail("libgbm", e))?
                };
            }
            let create_device: CreateDevice = find!(b"gbm_create_device");
            let destroy_device = find!(b"gbm_device_destroy");
            let create_surface = find!(b"gbm_surface_create");
            let destroy_surface = find!(b"gbm_surface_destroy");
            let lock_front = find!(b"gbm_surface_lock_front_buffer");
            let release = find!(b"gbm_surface_release_buffer");
            let modifier = find!(b"gbm_bo_get_modifier");
            let planes = find!(b"gbm_bo_get_plane_count");
            let handle = find!(b"gbm_bo_get_handle_for_plane");
            let stride = find!(b"gbm_bo_get_stride_for_plane");
            let offset = find!(b"gbm_bo_get_offset");
            let device = create_device(card.as_raw_fd());
            if device.is_null() {
                return Err(Error("libgbm doesn't know the card".into()));
            }
            Ok(Self {
                device,
                destroy_device,
                create_surface,
                destroy_surface,
                lock_front,
                release,
                modifier,
                planes,
                handle,
                stride,
                offset,
                _card: card,
                _library: library,
            })
        }
    }
}

impl Gbm {
    pub(crate) fn device(&self) -> *mut c_void {
        self.device
    }
}

impl Drop for Gbm {
    fn drop(&mut self) {
        // SAFETY: the surfaces and the EGL display, which use it, hold it and are gone by now.
        unsafe { (self.destroy_device)(self.device) };
    }
}

/// What is drawn for one display.
pub struct Scanout {
    display: Rc<Display>,
    gbm: Rc<Gbm>,
    surface: *mut c_void,
    egl: egl::Surface,
    size: (u32, u32),
}

/// A picture that is ready to be shown, in `XRGB8888`. It isn't drawn into again until it is released.
pub struct Frame {
    buffer: *mut c_void,
    /// Of the card that draws, for a framebuffer: for each plane its buffer, the bytes of a line, and where it starts
    pub handles: [u32; 4],
    pub pitches: [u32; 4],
    pub offsets: [u32; 4],
    /// How the pixels lie in memory, if the driver says
    pub modifier: Option<u64>,
}

impl Gl {
    /// Draws on a card without a compositor.
    pub fn on_card(card: BorrowedFd<'_>) -> Result<Self, Error> {
        Self::with(Display::on_card(Rc::new(Gbm::open(card)?))?)
    }

    pub fn scanout(&self, size: (u32, u32)) -> Result<Scanout, Error> {
        let display = &*self.display;
        let gbm = display.gbm.clone();
        let gbm = gbm.ok_or_else(|| Error("this draws for a compositor".into()))?;
        // SAFETY: the device is there for as long as `gbm` is.
        let surface = unsafe {
            (gbm.create_surface)(
                gbm.device,
                size.0,
                size.1,
                XRGB8888,
                USE_SCANOUT | USE_RENDERING,
            )
        };
        if surface.is_null() {
            return Err(Error("libgbm has no surface to scan out".into()));
        }
        // SAFETY: `Scanout` keeps the surface until after the EGL surface is destroyed.
        let egl = unsafe {
            display
                .egl
                .create_window_surface(display.display, display.config, surface, None)
        };
        let egl = match egl {
            Ok(egl) => egl,
            Err(error) => {
                // SAFETY: nothing uses it.
                unsafe { (gbm.destroy_surface)(surface) };
                return Err(fail("EGL surface", error));
            }
        };
        Ok(Scanout {
            display: self.display.clone(),
            gbm,
            surface,
            egl,
            size,
        })
    }

    /// Draws the next picture for a display, waiting for no display.
    pub fn render(&mut self, scanout: &Scanout, ops: &[Op]) -> Result<Frame, Error> {
        self.display.current(Some(scanout.egl))?;
        self.paint(scanout.size, ops)?;
        let display = &*self.display;
        // Showing it is up to whoever gets the frame
        display
            .egl
            .swap_interval(display.display, 0)
            .map_err(|e| fail("EGL swap interval", e))?;
        display
            .egl
            .swap_buffers(display.display, scanout.egl)
            .map_err(|e| fail("EGL swap", e))?;
        let gbm = &scanout.gbm;
        // SAFETY: the surface is there, and was just swapped. The buffer is asked before it is released.
        unsafe {
            let buffer = (gbm.lock_front)(scanout.surface);
            if buffer.is_null() {
                return Err(Error("libgbm has no picture".into()));
            }
            let modifier = (gbm.modifier)(buffer);
            let mut frame = Frame {
                buffer,
                handles: [0; 4],
                pitches: [0; 4],
                offsets: [0; 4],
                modifier: (modifier != super::NO_MODIFIER).then_some(modifier),
            };
            let planes = (gbm.planes)(buffer);
            let each = frame.handles.iter_mut().zip(&mut frame.pitches);
            for (plane, ((handle, pitch), offset)) in (0..planes).zip(each.zip(&mut frame.offsets))
            {
                *handle = (gbm.handle)(buffer, plane) as u32;
                *pitch = (gbm.stride)(buffer, plane);
                *offset = (gbm.offset)(buffer, plane);
            }
            Ok(frame)
        }
    }
}

impl Scanout {
    /// The display shows another one by now.
    #[allow(clippy::needless_pass_by_value)] // So that it can't be released twice
    pub fn release(&self, frame: Frame) {
        // SAFETY: the buffer is of this surface, and `frame` is gone with it.
        unsafe { (self.gbm.release)(self.surface, frame.buffer) };
    }
}

impl Drop for Scanout {
    fn drop(&mut self) {
        let _ = self.display.current(None);
        let _ = self
            .display
            .egl
            .destroy_surface(self.display.display, self.egl);
        // SAFETY: its EGL surface is gone.
        unsafe { (self.gbm.destroy_surface)(self.surface) };
    }
}
