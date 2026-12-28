//! Memory of the GPU that the compositor draws a picture of the desktop into. In memory of the processor it would have to
//! wait until the GPU has sent it there, only for us to send it back.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::fs::File;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;
use std::ptr::NonNull;
use std::rc::Rc;

use greetlock_render::{Bitmap, Error};
use khronos_egl as egl;

use super::{Display, Gl, Texture, fail};

const DEVICE: c_int = 0x322C;
const RENDER_NODE: c_int = 0x3377;
const DMA_BUF: egl::Enum = 0x3270;
const FORMAT: egl::Attrib = 0x3271;
/// For each plane: its file, where it starts, how long a row is, and both halves of the modifier
const PLANES: [[egl::Attrib; 5]; 4] = [
    [0x3272, 0x3273, 0x3274, 0x3443, 0x3444],
    [0x3275, 0x3276, 0x3277, 0x3445, 0x3446],
    [0x3278, 0x3279, 0x327A, 0x3447, 0x3448],
    [0x3440, 0x3441, 0x3442, 0x3449, 0x344A],
];
/// `GBM_BO_USE_RENDERING`
const RENDERING: u32 = 1 << 2;

/// What the compositor can draw into: a format as the kernel calls it, and how the pixels may lie in memory.
pub type Format = (u32, Vec<u64>);

/// For `zwp_linux_buffer_params_v1`.
pub struct Plane {
    pub file: OwnedFd,
    pub offset: u32,
    pub stride: u32,
}

/// A picture that somebody else draws. Nothing is in it yet.
pub struct Shared {
    pub bitmap: Rc<Bitmap>,
    pub format: u32,
    pub modifier: u64,
    pub planes: Vec<Plane>,
}

type Pointer = *mut c_void;

/// libgbm, which allocates it. Every driver of Mesa has it.
struct Library {
    create_device: unsafe extern "C" fn(c_int) -> Pointer,
    destroy_device: unsafe extern "C" fn(Pointer),
    create: unsafe extern "C" fn(Pointer, u32, u32, u32, *const u64, u32, u32) -> Pointer,
    destroy: unsafe extern "C" fn(Pointer),
    modifier: unsafe extern "C" fn(Pointer) -> u64,
    planes: unsafe extern "C" fn(Pointer) -> c_int,
    file: unsafe extern "C" fn(Pointer, c_int) -> c_int,
    offset: unsafe extern "C" fn(Pointer, c_int) -> u32,
    stride: unsafe extern "C" fn(Pointer, c_int) -> u32,
    /// The functions are only there while it is loaded
    _library: libloading::Library,
}

impl Library {
    fn load() -> Result<Self, libloading::Error> {
        // SAFETY: the initializers of libgbm do nothing that others would notice, and the types are those of gbm.h.
        unsafe {
            let library = libloading::Library::new("libgbm.so.1")?;
            Ok(Self {
                create_device: *library.get(b"gbm_create_device\0")?,
                destroy_device: *library.get(b"gbm_device_destroy\0")?,
                create: *library.get(b"gbm_bo_create_with_modifiers2\0")?,
                destroy: *library.get(b"gbm_bo_destroy\0")?,
                modifier: *library.get(b"gbm_bo_get_modifier\0")?,
                planes: *library.get(b"gbm_bo_get_plane_count\0")?,
                file: *library.get(b"gbm_bo_get_fd_for_plane\0")?,
                offset: *library.get(b"gbm_bo_get_offset\0")?,
                stride: *library.get(b"gbm_bo_get_stride_for_plane\0")?,
                _library: library,
            })
        }
    }
}

/// Where the memory comes from: the GPU that draws here.
pub(crate) struct Memory {
    device: NonNull<c_void>,
    library: Library,
    /// The device uses it, but doesn't close it
    node: File,
}

impl Drop for Memory {
    fn drop(&mut self) {
        // SAFETY: nothing allocated from it is left, `Object` borrows it.
        unsafe { (self.library.destroy_device)(self.device.as_ptr()) };
    }
}

struct Object<'a> {
    object: NonNull<c_void>,
    memory: &'a Memory,
}

impl Drop for Object<'_> {
    fn drop(&mut self) {
        // SAFETY: it is ours, and not used again.
        unsafe { (self.memory.library.destroy)(self.object.as_ptr()) };
    }
}

impl Memory {
    fn new(display: &Display) -> Result<Self, Error> {
        let vendor = display
            .egl
            .query_string(Some(display.display), egl::VENDOR)
            .map_err(|e| fail("EGL", e))?;
        // Only then it is certain that our drawing waits for what the compositor still draws into it
        if !vendor.to_string_lossy().contains("Mesa") {
            return Err(Error("not a driver of Mesa".into()));
        }
        let node = display.render_node()?;
        let node = File::options().read(true).write(true).open(&node);
        let node = node.map_err(|e| fail("the GPU", e))?;
        let library = Library::load().map_err(|e| fail("libgbm", e))?;
        // SAFETY: an open file, which `Memory` keeps for as long as the device.
        let device = unsafe { (library.create_device)(node.as_raw_fd()) };
        Ok(Self {
            device: NonNull::new(device).ok_or_else(|| Error("no device of libgbm".into()))?,
            library,
            node,
        })
    }

    /// Whether this number is one of the same GPU, which can have several.
    fn is_on(&self, device: u64) -> bool {
        let gpu = |number| {
            let (major, minor) = (rustix::fs::major(number), rustix::fs::minor(number));
            std::fs::canonicalize(format!("/sys/dev/char/{major}:{minor}/device")).ok()
        };
        let ours = self.node.metadata().ok().and_then(|node| gpu(node.rdev()));
        ours.is_some() && ours == gpu(device)
    }

    fn allocate(
        &self,
        (width, height): (u32, u32),
        (format, modifiers): &Format,
    ) -> Option<(Vec<Plane>, u64)> {
        let library = &self.library;
        let count = u32::try_from(modifiers.len()).ok()?;
        // SAFETY: the device is there, and there are as many modifiers as it is told.
        let object = unsafe {
            let (device, modifiers) = (self.device.as_ptr(), modifiers.as_ptr());
            (library.create)(device, width, height, *format, modifiers, count, RENDERING)
        };
        let object = Object {
            object: NonNull::new(object)?,
            memory: self,
        };
        let from = object.object.as_ptr();
        // SAFETY: the object is there until the end of this function. Each file is a new one that belongs to the caller.
        unsafe {
            let planes = (0..(library.planes)(from)).map(|plane| {
                let file = (library.file)(from, plane);
                (file >= 0).then(|| Plane {
                    file: OwnedFd::from_raw_fd(file),
                    offset: (library.offset)(from, plane),
                    stride: (library.stride)(from, plane),
                })
            });
            let planes = planes.collect::<Option<Vec<_>>>()?;
            (1..=PLANES.len())
                .contains(&planes.len())
                .then(|| (planes, (library.modifier)(from)))
        }
    }
}

impl Display {
    /// An extension's. `F` has to be the type of its pointer.
    unsafe fn extension<F: Copy>(&self, name: &str) -> Result<F, Error> {
        const { assert!(size_of::<F>() == size_of::<extern "system" fn()>()) };
        let function = self.egl.get_proc_address(name);
        let function = function.ok_or_else(|| Error(format!("no {name}")))?;
        // SAFETY: both are pointers to a function, and the caller knows the type of this one.
        Ok(unsafe { std::mem::transmute_copy(&function) })
    }

    /// The file of the GPU that draws.
    fn render_node(&self) -> Result<PathBuf, Error> {
        type Query = unsafe extern "system" fn(Pointer, c_int, *mut egl::Attrib) -> egl::Boolean;
        type Text = unsafe extern "system" fn(Pointer, c_int) -> *const c_char;
        // SAFETY: the types are those of EGL_EXT_device_query, the display is initialized, and what EGL returns is a text
        // that stays, or null.
        unsafe {
            let query: Query = self.extension("eglQueryDisplayAttribEXT")?;
            let text: Text = self.extension("eglQueryDeviceStringEXT")?;
            let mut device: egl::Attrib = 0;
            if query(self.display.as_ptr(), DEVICE, &raw mut device) != egl::TRUE {
                return Err(Error("EGL doesn't say which GPU it is".into()));
            }
            let node = text(device as Pointer, RENDER_NODE);
            if node.is_null() {
                return Err(Error("not a GPU".into()));
            }
            Ok(PathBuf::from(
                CStr::from_ptr(node).to_string_lossy().into_owned(),
            ))
        }
    }
}

impl Gl {
    /// Finds out where the memory for `share` comes from, which takes longer than getting it.
    pub fn prepare_to_share(&mut self) {
        if self.memory.is_none() {
            // `share` says what is wrong
            self.memory = Memory::new(&self.display).ok();
        }
    }

    /// Whether `share` has where to take it from.
    pub fn can_share(&self) -> bool {
        self.memory.is_some()
    }

    /// Memory for a picture of this size, on the GPU with this number, in one of these formats. It shows what others draw
    /// into it from then on. An error only says that it has to be done without.
    pub fn share(
        &mut self,
        size: (u32, u32),
        device: u64,
        formats: &[Format],
    ) -> Result<Shared, Error> {
        if size.0.max(size.1) > self.max_texture || size.0.min(size.1) == 0 {
            return Err(Error("not a size for the GPU".into()));
        }
        if self.memory.is_none() {
            self.memory = Some(Memory::new(&self.display)?);
        }
        let memory = self.memory.as_ref();
        let memory = memory
            .filter(|memory| memory.is_on(device))
            .ok_or_else(|| Error("the compositor uses another GPU".into()))?;
        let allocated = formats
            .iter()
            .find_map(|format| Some((format.0, memory.allocate(size, format)?)));
        let (format, (planes, modifier)) =
            allocated.ok_or_else(|| Error("no memory in a format of the compositor".into()))?;
        self.display.current(None)?;
        // SAFETY: the context is current.
        let texture = unsafe { self.import(size, format, modifier, &planes)? };
        let bitmap = Rc::new(Bitmap::on_gpu(size));
        let of = Rc::downgrade(&bitmap);
        self.textures.insert(bitmap.id(), Texture { of, texture });
        Ok(Shared {
            bitmap,
            format,
            modifier,
            planes,
        })
    }

    /// SAFETY: the context has to be current.
    unsafe fn import(
        &self,
        size: (u32, u32),
        format: u32,
        modifier: u64,
        planes: &[Plane],
    ) -> Result<glow::Texture, Error> {
        type Target = unsafe extern "system" fn(egl::Enum, Pointer);
        let Display { egl, display, .. } = &*self.display;
        let mut attributes: Vec<egl::Attrib> = vec![
            egl::WIDTH as egl::Attrib,
            size.0 as egl::Attrib,
            egl::HEIGHT as egl::Attrib,
            size.1 as egl::Attrib,
            FORMAT,
            format as egl::Attrib,
        ];
        for (plane, [file, offset, stride, low, high]) in planes.iter().zip(PLANES) {
            attributes.extend([
                file,
                plane.file.as_raw_fd() as egl::Attrib,
                offset,
                plane.offset as egl::Attrib,
                stride,
                plane.stride as egl::Attrib,
            ]);
            if modifier != super::NO_MODIFIER {
                let (lower, upper) = (modifier & 0xffff_ffff, modifier >> 32);
                attributes.extend([low, lower as egl::Attrib, high, upper as egl::Attrib]);
            }
        }
        attributes.push(egl::ATTRIB_NONE);
        // SAFETY: the context is current, says the caller. The files are open, and EGL takes its own hold of them. The
        // texture keeps the memory when the image is gone.
        unsafe {
            let target: Target = self.display.extension("glEGLImageTargetTexture2DOES")?;
            let context = egl::Context::from_ptr(egl::NO_CONTEXT);
            let none = egl::ClientBuffer::from_ptr(std::ptr::null_mut());
            let image = egl
                .create_image(*display, context, DMA_BUF, none, &attributes)
                .map_err(|e| fail("EGL image", e))?;
            let texture = self.new_texture((1, 1), None);
            if texture.is_ok() {
                target(glow::TEXTURE_2D, image.as_ptr());
            }
            let _ = egl.destroy_image(*display, image);
            texture
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use glow::HasContext;
    use greetlock_bench::{Copies, Flips, Locks, Output, Stub};

    const SIZE: (u32, u32) = (640, 480);

    /// As red, green, blue and something.
    fn read(gl: &Gl, texture: glow::Texture) -> Vec<[u8; 3]> {
        let mut pixels = vec![0; SIZE.0 as usize * SIZE.1 as usize * 4];
        // SAFETY: the context is current, and there is room for all pixels.
        unsafe {
            gl.draw_on(texture, SIZE, || {
                gl.gl.read_pixels(
                    0,
                    0,
                    SIZE.0.cast_signed(),
                    SIZE.1.cast_signed(),
                    glow::RGBA,
                    glow::UNSIGNED_BYTE,
                    glow::PixelPackData::Slice(Some(&mut pixels)),
                );
            })
            .unwrap();
        }
        let pixels = pixels.as_chunks::<4>().0.iter();
        pixels.map(|[r, g, b, _]| [*r, *g, *b]).collect()
    }

    /// Not only forgotten: whoever has the memory still, or gets it next, finds nothing there.
    #[test]
    #[ignore = "mise run bench"]
    fn bench_a_wiped_picture_is_overwritten() {
        greetlock_bench::check_environment();
        let output = Output {
            name: "one",
            size: SIZE,
            millimeters: (100, 100),
            scale: 1.0,
        };
        let (_stub, connection) =
            Stub::start(&[output], "", Locks::Never, Copies::Good, Flips::Good);
        let Ok(mut gl) = Gl::new(&connection) else {
            return;
        };
        gl.prepare_to_share();
        let Some(memory) = &gl.memory else {
            // There is no GPU
            return;
        };
        let device = memory.node.metadata().unwrap().rdev();
        // XRGB8888, line by line
        let shared = gl.share(SIZE, device, &[(0x3432_5258, vec![0])]).unwrap();
        let picture = gl.textures[&shared.bitmap.id()].texture;
        let blur = greetlock_render::style::Blur {
            passes: 2,
            size: 4.0,
            ..greetlock_render::style::Blur::default()
        };
        // SAFETY: the context is current, and the planes are those of the memory.
        let (other, blurred) = unsafe {
            gl.draw_on(picture, SIZE, || {
                gl.gl.clear_color(1.0, 0.5, 0.25, 1.0);
                gl.gl.clear(glow::COLOR_BUFFER_BIT);
            })
            .unwrap();
            let blurred = gl.blurred(&shared.bitmap, &blur, SIZE).unwrap();
            let (format, modifier) = (shared.format, shared.modifier);
            let other = gl.import(SIZE, format, modifier, &shared.planes).unwrap();
            (other, blurred)
        };
        assert!(read(&gl, other).iter().all(|[red, ..]| *red == 255));
        assert!(read(&gl, blurred).iter().any(|[red, ..]| *red > 0));
        gl.wipe(&shared.bitmap);
        assert!(read(&gl, other).iter().all(|pixel| *pixel == [0; 3]));
        assert!(gl.textures.is_empty() && gl.blurred.is_empty());
    }
}
