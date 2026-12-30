//! Drawing with the GPU, OpenGL ES 3 on EGL.
//!
//! The blur is hyprlock's, see `shaders/` and LICENSE-hyprlock.
#![allow(
    unsafe_code,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss
)]

use std::cell::Cell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::rc::{Rc, Weak};

use glow::HasContext;
use greetlock_render::style::{Blur, Color, Gradient};
use greetlock_render::{
    Bitmap, Colors, Error, Memory, Op, Pixels, Rect, Shader, ZOOMED_AROUND, to_oklab,
};
use khronos_egl as egl;

use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Connection, Proxy};

mod gbm;
mod shared;
pub use gbm::{Frame, Scanout};
pub use shared::{Format, Plane, Shared};

const PLATFORM_WAYLAND: egl::Enum = 0x31D8;
/// `DRM_FORMAT_MOD_INVALID`: only the driver knows how the pixels lie in memory.
const NO_MODIFIER: u64 = 0x00ff_ffff_ffff_ffff;

type Egl = egl::DynamicInstance<egl::EGL1_5>;

pub struct Gl {
    display: Rc<Display>,
    gl: glow::Context,
    image: Program,
    rounded_box: Program,
    blur_prepare: Program,
    blur_down: Program,
    blur_up: Program,
    blur_finish: Program,
    colors: Program,
    textures: HashMap<u64, Texture>,
    /// How many rows of the last one are there already
    uploading: Option<(Texture, u32)>,
    blurred: HashMap<(u64, u32, u32), BlurredImage>,
    /// By where the colors are in memory, and the size
    mixed: HashMap<(*const Colors, u32, u32), MixedColors>,
    /// Of backgrounds. None: it doesn't work
    shaders: Vec<(Rc<Shader>, Option<Rc<Program>>)>,
    /// What backgrounds that aren't drawn in full resolution are drawn on, by their size
    canvases: HashMap<(u32, u32), glow::Texture>,
    /// What was behind boxes that blur it, and two to blur it on, by their size
    glasses: HashMap<(u32, u32), [glow::Texture; 3]>,
    /// For pictures that the compositor draws, once there was one
    memory: Option<shared::Memory>,
    max_texture: u32,
}

struct Display {
    egl: Egl,
    display: egl::Display,
    config: egl::Config,
    context: egl::Context,
    /// EGL uses its `wl_display`, so it has to live as long
    connection: Option<Connection>,
    /// Or without a compositor the card, which has to live as long as well
    gbm: Option<Rc<gbm::Gbm>>,
}

/// A window of the compositor to draw in.
pub struct Window {
    display: Rc<Display>,
    surface: egl::Surface,
    /// Dropped after the surface, which uses it
    window: wayland_egl::WlEglSurface,
    /// EGL draws on it for as long as the compositor's side of it is there
    of: WlSurface,
    size: Cell<(u32, u32)>,
}

impl Window {
    fn current(&self) -> Result<(), Error> {
        if !self.of.is_alive() {
            return Err(Error("the surface is gone".into()));
        }
        self.display.current(Some(self.surface))
    }
}

impl Display {
    /// For a compositor. Its context is current afterwards.
    fn new(connection: &Connection) -> Result<Self, Error> {
        let display: *mut c_void = connection.backend().display_ptr().cast();
        // SAFETY: a valid `wl_display`, of a connection that is kept in `Display` until EGL is done with it.
        let mut display = unsafe { Self::open(PLATFORM_WAYLAND, display, None)? };
        display.connection = Some(connection.clone());
        Ok(display)
    }

    /// Without one. Its context is current afterwards.
    fn on_card(gbm: Rc<gbm::Gbm>) -> Result<Self, Error> {
        // SAFETY: a valid `gbm_device`, which is kept in `Display` until EGL is done with it.
        let mut display =
            unsafe { Self::open(gbm::PLATFORM_GBM, gbm.device(), Some(gbm::XRGB8888))? };
        display.gbm = Some(gbm);
        Ok(display)
    }

    /// # Safety
    ///
    /// `native` has to be what `platform` expects, and live as long as the result.
    unsafe fn open(
        platform: egl::Enum,
        native: *mut c_void,
        visual: Option<u32>,
    ) -> Result<Self, Error> {
        // SAFETY: loading a library runs its initializers, libEGL is made for that. `native` as above.
        unsafe {
            let egl = Egl::load_required().map_err(|e| fail("libEGL", e))?;
            let display = egl
                .get_platform_display(platform, native, &[egl::ATTRIB_NONE])
                .map_err(|e| fail("EGL display", e))?;
            egl.initialize(display).map_err(|e| fail("EGL", e))?;
            egl.bind_api(egl::OPENGL_ES_API)
                .map_err(|e| fail("OpenGL ES", e))?;
            let attributes = [
                egl::SURFACE_TYPE,
                egl::WINDOW_BIT,
                egl::RENDERABLE_TYPE,
                egl::OPENGL_ES3_BIT,
                egl::RED_SIZE,
                8,
                egl::GREEN_SIZE,
                8,
                egl::BLUE_SIZE,
                8,
                egl::ALPHA_SIZE,
                // A display scans out nothing behind it
                if visual.is_some() { 0 } else { 8 },
                egl::NONE,
            ];
            let mut configs = Vec::with_capacity(256);
            egl.choose_config(display, &attributes, &mut configs)
                .map_err(|e| fail("EGL config", e))?;
            let fits = |config: &egl::Config| {
                visual.is_none_or(|visual| {
                    let id = egl.get_config_attrib(display, *config, egl::NATIVE_VISUAL_ID);
                    id.is_ok_and(|id| id.cast_unsigned() == visual)
                })
            };
            let config = configs.into_iter().find(fits);
            let config = config.ok_or_else(|| Error("no EGL config".into()))?;
            let context = egl
                .create_context(
                    display,
                    config,
                    None,
                    &[egl::CONTEXT_CLIENT_VERSION, 3, egl::NONE],
                )
                .map_err(|e| fail("OpenGL ES 3", e))?;
            egl.make_current(display, None, None, Some(context))
                .map_err(|e| fail("OpenGL without a surface", e))?;
            Ok(Self {
                egl,
                display,
                config,
                context,
                connection: None,
                gbm: None,
            })
        }
    }

    fn current(&self, surface: Option<egl::Surface>) -> Result<(), Error> {
        self.egl
            .make_current(self.display, surface, surface, Some(self.context))
            .map_err(|e| fail("EGL make current", e))
    }

    fn is_current(&self) -> bool {
        self.egl.get_current_context() == Some(self.context)
    }
}

impl Drop for Display {
    fn drop(&mut self) {
        let _ = self.egl.make_current(self.display, None, None, None);
        let _ = self.egl.destroy_context(self.display, self.context);
        let _ = self.egl.terminate(self.display);
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        // It lives on for as long as it is current
        let _ = self.display.current(None);
        let display = &self.display;
        let _ = display.egl.destroy_surface(display.display, self.surface);
    }
}

/// How much of a large image is uploaded at once, in bytes.
const PART: usize = 8 << 20;

struct Texture {
    of: Weak<Bitmap>,
    texture: glow::Texture,
}

struct BlurredImage {
    of: Weak<Bitmap>,
    blur: Blur,
    texture: glow::Texture,
}

struct MixedColors {
    of: Weak<Colors>,
    texture: glow::Texture,
}

/// How many lights a background can have, more are drawn without the GPU.
const GLOWS: usize = 32;

struct Program {
    program: glow::Program,
    uniforms: HashMap<&'static str, glow::UniformLocation>,
}

/// The ones that are called here. glow asks for all 700 that there are, and each takes a while to look up. Calling one
/// that isn't in the list panics.
const FUNCTIONS: &[&str] = &[
    "AttachShader",
    "BindFramebuffer",
    "BindTexture",
    "BlendFunc",
    "CheckFramebufferStatus",
    "Clear",
    "ClearColor",
    "CompileShader",
    "CopyTexSubImage2D",
    "CreateProgram",
    "CreateShader",
    "DeleteFramebuffers",
    "DeleteShader",
    "DeleteTextures",
    "Disable",
    "DrawArrays",
    "Enable",
    "Finish",
    "Flush",
    "FramebufferTexture2D",
    "GenFramebuffers",
    "GenTextures",
    "GenerateMipmap",
    "GetIntegerv",
    "GetProgramInfoLog",
    "GetProgramiv",
    "GetShaderInfoLog",
    "GetShaderiv",
    "GetString",
    "GetStringi",
    "GetUniformLocation",
    "LinkProgram",
    "ReadPixels",
    "Scissor",
    "ShaderSource",
    "TexImage2D",
    "TexSubImage2D",
    "TexParameteri",
    "Uniform1f",
    "Uniform1i",
    "Uniform2f",
    "Uniform4f",
    "Uniform4fv",
    "UseProgram",
    "Viewport",
];

const VERTEX: &str = include_str!("shaders/quad.vert");
const BACKGROUND_START: &str = include_str!("shaders/background_start.frag");
const BACKGROUND_END: &str = include_str!("shaders/background_end.frag");
const HEADER: &str = "#version 300 es\nprecision highp float;\n";

fn fail(what: &str, error: impl std::fmt::Display) -> Error {
    Error(format!("{what}: {error}"))
}

/// # Safety
///
/// The context must be current.
unsafe fn load(egl: &Egl) -> glow::Context {
    let find = |name: &str| {
        let wanted = name
            .strip_prefix("gl")
            .is_some_and(|n| FUNCTIONS.contains(&n));
        wanted.then(|| egl.get_proc_address(name)).flatten()
    };
    // SAFETY: the functions are those of the current context, for the thread that it is current on.
    unsafe {
        glow::Context::from_loader_function(|name| {
            find(name).map_or(std::ptr::null(), |f| f as *const c_void)
        })
    }
}

impl Gl {
    pub fn new(connection: &Connection) -> Result<Self, Error> {
        Self::with(Display::new(connection)?)
    }

    fn with(display: Display) -> Result<Self, Error> {
        // SAFETY: the display's context is current from here on, on this thread only.
        unsafe {
            let gl = load(&display.egl);
            tracing::info!("drawing with {}", gl.get_parameter_string(glow::RENDERER));

            let program = |source, uniforms| Program::new(&gl, source, uniforms);
            let result = Self {
                image: program(
                    include_str!("shaders/image.frag"),
                    &["image", "opacity", "half_size", "radius"],
                )?,
                rounded_box: program(
                    include_str!("shaders/box.frag"),
                    &[
                        "half_size",
                        "radius",
                        "color",
                        "border",
                        "gradient",
                        "stops",
                        "direction",
                        "softness",
                    ],
                )?,
                blur_prepare: program(
                    include_str!("shaders/blur_prepare.frag"),
                    &["image", "contrast", "brightness"],
                )?,
                blur_down: program(
                    include_str!("shaders/blur_down.frag"),
                    &[
                        "image",
                        "size",
                        "half_pixel",
                        "passes",
                        "vibrancy",
                        "vibrancy_darkness",
                    ],
                )?,
                blur_up: program(
                    include_str!("shaders/blur_up.frag"),
                    &["image", "size", "half_pixel"],
                )?,
                blur_finish: program(
                    include_str!("shaders/blur_finish.frag"),
                    &["image", "noise", "brightness"],
                )?,
                colors: program(
                    &format!(
                        "#define GLOWS {GLOWS}\n{}",
                        include_str!("shaders/colors.frag")
                    ),
                    &[
                        "gradient",
                        "stops",
                        "direction",
                        "places",
                        "lights",
                        "count",
                        "high",
                    ],
                )?,
                max_texture: gl
                    .get_parameter_i32(glow::MAX_TEXTURE_SIZE)
                    .try_into()
                    .unwrap_or(2048),
                display: Rc::new(display),
                gl,
                textures: HashMap::new(),
                uploading: None,
                blurred: HashMap::new(),
                mixed: HashMap::new(),
                shaders: Vec::new(),
                canvases: HashMap::new(),
                glasses: HashMap::new(),
                memory: None,
            };
            result.gl.enable(glow::BLEND);
            result.gl.blend_func(glow::ONE, glow::ONE_MINUS_SRC_ALPHA);
            Ok(result)
        }
    }

    /// To draw on a surface of the same connection.
    pub fn open(&self, surface: &WlSurface, size: (u32, u32)) -> Result<Window, Error> {
        let Display {
            egl,
            display,
            config,
            connection,
            ..
        } = &*self.display;
        let backend = surface.backend().upgrade().map(Connection::from_backend);
        if backend != *connection {
            return Err(Error("a surface of another connection".into()));
        }
        let (width, height) = (size.0.cast_signed(), size.1.cast_signed());
        let window = wayland_egl::WlEglSurface::new(surface.id(), width, height)
            .map_err(|e| fail("EGL window", e))?;
        // SAFETY: `Window` keeps the window until after the EGL surface is destroyed.
        let egl_surface =
            unsafe { egl.create_window_surface(*display, *config, window.ptr().cast_mut(), None) }
                .map_err(|e| fail("EGL surface", e))?;
        let window = Window {
            display: self.display.clone(),
            surface: egl_surface,
            window,
            of: surface.clone(),
            size: Cell::new(size),
        };
        window.current()?;
        // The compositor says when to draw. Otherwise swapping would wait for an output that is off
        egl.swap_interval(*display, 0)
            .map_err(|e| fail("EGL swap interval", e))?;
        Ok(window)
    }

    /// Shows what was drawn.
    pub fn present(&self, window: &Window) -> Result<(), Error> {
        window.current()?;
        let Display { egl, display, .. } = &*self.display;
        egl.swap_buffers(*display, window.surface)
            .map_err(|e| fail("EGL swap", e))
    }

    /// Returns which one hides all before it: those weren't drawn.
    pub fn draw(&mut self, window: &Window, size: (u32, u32), ops: &[Op]) -> Result<usize, Error> {
        window.current()?;
        if window.size.replace(size) != size {
            window
                .window
                .resize(size.0.cast_signed(), size.1.cast_signed(), 0, 0);
        }
        self.paint(size, ops)
    }

    /// On what is current.
    fn paint(&mut self, size: (u32, u32), ops: &[Op]) -> Result<usize, Error> {
        self.forget_unused();
        // SAFETY: OpenGL calls with objects of the context made current above.
        unsafe {
            self.viewport(size);
            self.gl.clear_color(0.0, 0.0, 0.0, 0.0);
            self.gl.clear(glow::COLOR_BUFFER_BIT);
            let covered = self.covered(size, ops);
            for op in ops.iter().skip(covered) {
                self.draw_op(size, op)?;
            }
            Ok(covered)
        }
    }

    /// The first picture of a background, in memory.
    pub fn still(&mut self, shader: &Rc<Shader>, size: (u32, u32)) -> Result<Pixels, Error> {
        let most = self.max_texture;
        if size.0.max(size.1) > most {
            return Err(Error(format!("the GPU draws no more than {most} pixels")));
        }
        self.display.current(None)?;
        let line = size.0 as usize * 4;
        let mut data = vec![0; line * size.1 as usize];
        if self.shader(shader).is_none() {
            return Err(Error("the shader doesn't work".into()));
        }
        // SAFETY: the context is current, and there is room for all pixels.
        unsafe {
            let texture = self.new_texture(size, None)?;
            let framebuffer = self
                .gl
                .create_framebuffer()
                .map_err(|e| fail("framebuffer", e))?;
            self.gl
                .bind_framebuffer(glow::FRAMEBUFFER, Some(framebuffer));
            self.gl.framebuffer_texture_2d(
                glow::FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                Some(texture),
                0,
            );
            self.viewport(size);
            self.gl.clear_color(0.0, 0.0, 0.0, 0.0);
            self.gl.clear(glow::COLOR_BUFFER_BIT);
            // In full, so it draws on what is bound
            self.draw_shader(size, shader, 0.0, 1.0, 1.0)?;
            self.gl.read_pixels(
                0,
                0,
                size.0.cast_signed(),
                size.1.cast_signed(),
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelPackData::Slice(Some(&mut data)),
            );
            self.gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            self.gl.delete_framebuffer(framebuffer);
            self.gl.delete_texture(texture);
        }
        // OpenGL starts at the bottom
        let mut turned = Vec::with_capacity(data.len());
        for row in data.chunks_exact(line).rev() {
            turned.extend_from_slice(row);
        }
        if !shader.overlay {
            for pixel in turned.as_chunks_mut::<4>().0 {
                pixel[3] = 255;
            }
        }
        Ok(Pixels {
            width: size.0,
            height: size.1,
            data: turned,
        })
    }

    /// Lets the GPU start with what was drawn, which `present` does too.
    pub fn flush(&self) {
        if self.display.is_current() {
            // SAFETY: the context is current.
            unsafe { self.gl.flush() };
        }
    }

    /// Waits until everything is drawn, so that `present` has nothing left to wait for.
    pub fn finish(&self) {
        if self.display.is_current() {
            // SAFETY: the context is current.
            unsafe { self.gl.finish() };
        }
    }

    /// Does what is slow about these ahead of time: uploads the images and blurs them.
    pub fn prepare(&mut self, size: (u32, u32), ops: &[Op]) -> Result<(), Error> {
        self.display.current(None)?;
        // As in `draw`
        let covered = self.covered(size, ops);
        for op in ops.iter().skip(covered) {
            // SAFETY: the context was made current above.
            unsafe {
                match op {
                    Op::Image { bitmap, .. } => {
                        self.texture(bitmap)?;
                    }
                    Op::Blurred { bitmap, blur } => {
                        self.blurred(bitmap, blur, size)?;
                    }
                    Op::Colors(colors) => {
                        self.mixed(colors, size)?;
                    }
                    Op::Shader { shader, .. } => {
                        self.shader(shader);
                    }
                    Op::Box { .. } | Op::Shadow { .. } | Op::Glass { .. } => {}
                }
            }
        }
        self.flush();
        Ok(())
    }

    /// Uploads a part of an image, for one that is large and there only now. Whether that was the last one.
    pub fn upload(&mut self, bitmap: &Rc<Bitmap>) -> Result<bool, Error> {
        let (width, height) = (bitmap.width(), bitmap.height());
        let known = self.textures.contains_key(&bitmap.id());
        if known || width.max(height) > self.max_texture || bitmap.pixels().is_empty() {
            return Ok(true);
        }
        self.display.current(None)?;
        let this = |(texture, _): &(Texture, u32)| texture.of.as_ptr() == Rc::as_ptr(bitmap);
        let (texture, row) = if let Some(started) = self.uploading.take().filter(this) {
            started
        } else {
            // SAFETY: the context is current.
            let texture = unsafe { self.new_texture((width, height), None)? };
            let of = Rc::downgrade(bitmap);
            (Texture { of, texture }, 0)
        };
        let row_length = width as usize * 4;
        let rows = (PART / row_length.max(1)).max(1) as u32;
        let rows = rows.min(height - row);
        if rows > 0 {
            let start = row as usize * row_length;
            let pixels = bitmap.pixels();
            let part = pixels.get(start..start + rows as usize * row_length);
            let part = part.ok_or_else(|| Error("an image without its pixels".into()))?;
            // SAFETY: the context is current, and the part has as many bytes as its size says.
            unsafe {
                self.gl
                    .bind_texture(glow::TEXTURE_2D, Some(texture.texture));
                self.gl.tex_sub_image_2d(
                    glow::TEXTURE_2D,
                    0,
                    0,
                    row.cast_signed(),
                    width.cast_signed(),
                    rows.cast_signed(),
                    glow::RGBA,
                    glow::UNSIGNED_BYTE,
                    glow::PixelUnpackData::Slice(Some(part)),
                );
            }
            self.flush();
            self.uploading = Some((texture, row + rows));
            return Ok(false);
        }
        // SAFETY: the context is current.
        unsafe {
            self.gl
                .bind_texture(glow::TEXTURE_2D, Some(texture.texture));
            self.uploaded(bitmap);
        }
        self.flush();
        self.textures.insert(bitmap.id(), texture);
        Ok(true)
    }

    /// Once the bound texture has all pixels of the image.
    unsafe fn uploaded(&self, bitmap: &Bitmap) {
        // Otherwise a large wallpaper flickers and looks jagged on a small screen
        if bitmap.is_scaled() {
            let filter = glow::LINEAR_MIPMAP_LINEAR.cast_signed();
            // SAFETY: the context is current, says the caller.
            unsafe {
                self.gl.generate_mipmap(glow::TEXTURE_2D);
                self.gl
                    .tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, filter);
            }
        }
        bitmap.forget_pixels();
    }

    /// Overwrites an image and its blurs, and forgets them. Only for one that isn't drawn again.
    pub fn wipe(&mut self, bitmap: &Rc<Bitmap>) {
        if let Err(error) = self.display.current(None) {
            tracing::warn!("can't wipe a picture: {error}");
            return;
        }
        let size = (bitmap.width(), bitmap.height());
        let texture = self.textures.remove(&bitmap.id());
        let mut textures: Vec<_> = texture.map(|t| t.texture).into_iter().collect();
        let of_it = |(id, ..): &(u64, u32, u32), _: &mut _| *id == bitmap.id();
        textures.extend(self.blurred.extract_if(of_it).map(|(_, blur)| blur.texture));
        let mut textures: Vec<_> = textures.into_iter().map(|t| (t, size)).collect();
        // It can have been behind one of these
        for (size, glass) in self.glasses.drain() {
            textures.extend(glass.map(|texture| (texture, size)));
        }
        for (texture, size) in textures {
            // SAFETY: the context is current, and the texture is ours and not used again. All of it is cleared, whatever
            // its size is.
            unsafe {
                let wiped = self.draw_on(texture, size, || {
                    self.gl.clear_color(0.0, 0.0, 0.0, 0.0);
                    self.gl.clear(glow::COLOR_BUFFER_BIT);
                });
                if let Err(error) = wiped {
                    tracing::warn!("can't wipe a picture: {error}");
                }
                self.gl.delete_texture(texture);
            }
        }
        self.flush();
    }

    fn forget_unused(&mut self) {
        let gl = &self.gl;
        self.textures.retain(|_, texture| {
            let used = texture.of.strong_count() > 0;
            if !used {
                // SAFETY: our texture, not used again.
                unsafe { gl.delete_texture(texture.texture) };
            }
            used
        });
        self.blurred.retain(|_, image| {
            let used = image.of.strong_count() > 0;
            if !used {
                // SAFETY: as above.
                unsafe { gl.delete_texture(image.texture) };
            }
            used
        });
        self.mixed.retain(|_, colors| {
            let used = colors.of.strong_count() > 0;
            if !used {
                // SAFETY: as above.
                unsafe { gl.delete_texture(colors.texture) };
            }
            used
        });
    }

    /// SAFETY: all of the unsafe functions below need the context to be current.
    unsafe fn viewport(&self, (width, height): (u32, u32)) {
        // SAFETY: see above.
        unsafe {
            self.gl
                .viewport(0, 0, width.cast_signed(), height.cast_signed());
        };
    }

    unsafe fn draw_op(&mut self, size: (u32, u32), op: &Op) -> Result<(), Error> {
        // SAFETY: the context is current.
        unsafe {
            match op {
                Op::Image {
                    bitmap,
                    rect,
                    radius,
                    opacity,
                    clip,
                } => {
                    let texture = self.texture(bitmap)?;
                    if let Some(clip) = clip.map(Rect::round) {
                        self.gl.enable(glow::SCISSOR_TEST);
                        // From the bottom
                        let y = size.1 as i32 - (clip.y + clip.height) as i32;
                        self.gl.scissor(
                            clip.x as i32,
                            y,
                            clip.width.max(0.0) as i32,
                            clip.height.max(0.0) as i32,
                        );
                    }
                    self.draw_image(size, texture, *rect, *radius, *opacity);
                    if clip.is_some() {
                        self.gl.disable(glow::SCISSOR_TEST);
                    }
                }
                Op::Shader {
                    shader,
                    seconds,
                    resolution,
                    zoom,
                } => self.draw_shader(size, shader, *seconds, *resolution, *zoom)?,
                Op::Blurred { bitmap, blur } => {
                    let texture = self.blurred(bitmap, blur, size)?;
                    let screen = Rect::new(0.0, 0.0, size.0 as f32, size.1 as f32);
                    self.draw_image(size, texture, screen, 0.0, 1.0);
                }
                Op::Colors(colors) => {
                    let texture = self.mixed(colors, size)?;
                    let screen = Rect::new(0.0, 0.0, size.0 as f32, size.1 as f32);
                    self.draw_image(size, texture, screen, 0.0, 1.0);
                }
                Op::Glass {
                    rect,
                    radius,
                    blur,
                    opacity,
                } => self.draw_glass(size, *rect, *radius, blur, *opacity)?,
                Op::Box {
                    rect,
                    radius,
                    color,
                    border,
                    border_color,
                } => {
                    self.draw_box(size, *rect, *radius, *color, *border, border_color, 0.0);
                }
                Op::Shadow {
                    rect,
                    radius,
                    color,
                    size: softness,
                } => {
                    self.draw_box(
                        size,
                        *rect,
                        *radius,
                        *color,
                        0.0,
                        &Gradient::solid(*color),
                        softness.max(0.5),
                    );
                }
            }
        }
        Ok(())
    }

    /// The last one that hides all before it. The context has to be current.
    fn covered(&mut self, size: (u32, u32), ops: &[Op]) -> usize {
        let covers = |op: &Op| match op {
            // One that doesn't work shows what is behind it
            Op::Shader { shader, .. } => !shader.overlay && self.shader(shader).is_some(),
            _ => op.covers(size),
        };
        ops.iter().rposition(covers).unwrap_or(0)
    }

    /// Made once. The context has to be current.
    fn shader(&mut self, shader: &Rc<Shader>) -> Option<Rc<Program>> {
        let known = |(s, _): &(Rc<Shader>, _)| Rc::ptr_eq(s, shader) || s == shader;
        let index = self.shaders.iter().position(known).unwrap_or_else(|| {
            let source = {
                let (own, overlay) = (&shader.source, shader.overlay);
                format!("{BACKGROUND_START}{own}\n#define OVERLAY {overlay}\n{BACKGROUND_END}")
            };
            let started = std::time::Instant::now();
            // SAFETY: the context is current.
            let program = unsafe {
                Program::new(&self.gl, &source, &["seconds", "pixels", "window", "aside"])
            };
            let program = program.inspect_err(|e| tracing::error!("{}: {e}", shader.name));
            tracing::debug!("{} is compiled, in {:?}", shader.name, started.elapsed());
            self.shaders
                .push((shader.clone(), program.ok().map(Rc::new)));
            self.shaders.len() - 1
        });
        self.shaders.get(index)?.1.clone()
    }

    unsafe fn draw_shader(
        &mut self,
        size: (u32, u32),
        shader: &Rc<Shader>,
        seconds: f32,
        resolution: f32,
        zoom: f32,
    ) -> Result<(), Error> {
        let part = |x: u32| ((x as f32 * resolution).round() as u32).clamp(1, x.max(1));
        let small = (part(size.0), part(size.1));
        let whole = |size: (u32, u32)| Rect::new(0.0, 0.0, size.0 as f32, size.1 as f32);
        // SAFETY: the context is current. The default framebuffer is bound again at the end.
        unsafe {
            let canvas = match self.canvases.get(&small) {
                _ if small == size => None,
                Some(canvas) => Some(*canvas),
                None => {
                    let canvas = self.new_texture(small, None)?;
                    self.canvases.insert(small, canvas);
                    Some(canvas)
                }
            };
            let Some(program) = self.shader(shader) else {
                return Ok(());
            };
            let gl = &self.gl;
            let framebuffer = if let Some(canvas) = canvas {
                let framebuffer = gl
                    .create_framebuffer()
                    .map_err(|e| fail("framebuffer", e))?;
                gl.bind_framebuffer(glow::FRAMEBUFFER, Some(framebuffer));
                gl.framebuffer_texture_2d(
                    glow::FRAMEBUFFER,
                    glow::COLOR_ATTACHMENT0,
                    glow::TEXTURE_2D,
                    Some(canvas),
                    0,
                );
                self.viewport(small);
                // Nothing of the picture before
                gl.disable(glow::BLEND);
                Some(framebuffer)
            } else {
                None
            };
            program.start(gl);
            gl.uniform_1_f32(program.at("seconds"), seconds);
            // A part of a larger picture, so that edges stay as sharp as they are
            let (width, height) = (small.0 as f32, small.1 as f32);
            gl.uniform_2_f32(program.at("pixels"), width * zoom, height * zoom);
            gl.uniform_2_f32(program.at("window"), width, height);
            let (x, y) = (ZOOMED_AROUND.0, 1.0 - ZOOMED_AROUND.1);
            let more = zoom - 1.0;
            gl.uniform_2_f32(program.at("aside"), width * more * x, height * more * y);
            program.draw(gl, small, whole(small), 0.0, framebuffer.is_none());
            if let (Some(framebuffer), Some(canvas)) = (framebuffer, canvas) {
                gl.bind_framebuffer(glow::FRAMEBUFFER, None);
                gl.delete_framebuffer(framebuffer);
                gl.enable(glow::BLEND);
                self.viewport(size);
                self.draw_image(size, canvas, whole(size), 0.0, 1.0);
            }
        }
        Ok(())
    }

    /// Blurs what was drawn so far in a part of the window.
    unsafe fn draw_glass(
        &mut self,
        size: (u32, u32),
        rect: Rect,
        radius: f32,
        blur: &Blur,
        opacity: f32,
    ) -> Result<(), Error> {
        let window = Rect::new(0.0, 0.0, size.0 as f32, size.1 as f32);
        let seen = rect.round().intersection(window);
        let part = (seen.width as u32, seen.height as u32);
        if part.0 == 0 || part.1 == 0 {
            return Ok(());
        }
        // SAFETY: the context is current. The default framebuffer is bound again at the end, also after errors.
        unsafe {
            let [behind, front, back] = if let Some(textures) = self.glasses.get(&part) {
                *textures
            } else {
                let new = || self.new_texture(part, None);
                let textures = [new()?, new()?, new()?];
                self.glasses.insert(part, textures);
                textures
            };
            let gl = &self.gl;
            gl.bind_texture(glow::TEXTURE_2D, Some(behind));
            // From the bottom
            let y = size.1 as i32 - (seen.y + seen.height) as i32;
            let (width, height) = (part.0.cast_signed(), part.1.cast_signed());
            gl.copy_tex_sub_image_2d(glow::TEXTURE_2D, 0, 0, 0, seen.x as i32, y, width, height);
            let framebuffer = gl
                .create_framebuffer()
                .map_err(|e| fail("framebuffer", e))?;
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(framebuffer));
            gl.disable(glow::BLEND);
            // Its first row is the last one
            let upside_down = Rect::new(0.0, seen.height, seen.width, -seen.height);
            let result = self.blur(behind, upside_down, blur, part, [front, back]);
            gl.enable(glow::BLEND);
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            gl.delete_framebuffer(framebuffer);
            self.viewport(size);
            let [blurred, _] = result?;
            self.draw_image(size, blurred, seen, radius, opacity);
        }
        Ok(())
    }

    unsafe fn draw_image(
        &self,
        size: (u32, u32),
        texture: glow::Texture,
        rect: Rect,
        radius: f32,
        opacity: f32,
    ) {
        let gl = &self.gl;
        // SAFETY: the context is current.
        unsafe {
            gl.bind_texture(glow::TEXTURE_2D, Some(texture));
            self.image.start(gl);
            gl.uniform_1_i32(self.image.at("image"), 0);
            gl.uniform_1_f32(self.image.at("opacity"), opacity);
            gl.uniform_1_f32(self.image.at("radius"), radius);
            gl.uniform_2_f32(
                self.image.at("half_size"),
                rect.width / 2.0,
                rect.height / 2.0,
            );
            self.image.draw(gl, size, rect, 0.0, true);
        }
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn draw_box(
        &self,
        size: (u32, u32),
        rect: Rect,
        radius: f32,
        color: Color,
        border: f32,
        border_color: &Gradient,
        softness: f32,
    ) {
        let gl = &self.gl;
        let program = &self.rounded_box;
        let colors = border_color.colors();
        let mut stops = [[0.0; 4]; Gradient::MAX];
        for (stop, color) in stops.iter_mut().zip(colors) {
            *stop = to_oklab(*color);
        }
        let used = stops.get(..colors.len()).unwrap_or_default();
        let (sin, cos) = border_color.angle.to_radians().sin_cos();
        let length = sin.abs() + cos.abs();
        // SAFETY: the context is current.
        unsafe {
            program.start(gl);
            gl.uniform_2_f32(program.at("half_size"), rect.width / 2.0, rect.height / 2.0);
            gl.uniform_1_f32(program.at("radius"), radius);
            gl.uniform_4_f32(
                program.at("color"),
                color.r * color.a,
                color.g * color.a,
                color.b * color.a,
                color.a,
            );
            gl.uniform_1_f32(program.at("border"), border);
            gl.uniform_4_f32_slice(program.at("gradient"), used.as_flattened());
            gl.uniform_1_i32(program.at("stops"), colors.len() as i32);
            gl.uniform_2_f32(program.at("direction"), cos / length, sin / length);
            gl.uniform_1_f32(program.at("softness"), softness);
            program.draw(gl, size, rect, softness + 1.0, true);
        }
    }

    unsafe fn texture(&mut self, bitmap: &Rc<Bitmap>) -> Result<glow::Texture, Error> {
        if let Some(texture) = self.textures.get(&bitmap.id()) {
            return Ok(texture.texture);
        }
        let (width, height) = (bitmap.width(), bitmap.height());
        let fits = width.max(height) <= self.max_texture;
        if !fits {
            // It may be a picture that a user chose for themselves: not a reason to have no login screen
            tracing::error!("an image of {width}x{height} is too large for the GPU");
        }
        // SAFETY: the context is current. The small one is transparent.
        let texture = unsafe {
            let set = |name, value: u32| {
                self.gl
                    .tex_parameter_i32(glow::TEXTURE_2D, name, value.cast_signed());
            };
            let texture = if !fits {
                self.new_texture((1, 1), Some(&[0; 4]))?
            } else if let Memory::Shared(pixels, channels) = &*bitmap.memory() {
                let texture = self.new_texture((width, height), Some((**pixels).as_ref()))?;
                let [red, green, blue] = channels.map(|c| glow::RED + c as u32);
                set(glow::TEXTURE_SWIZZLE_R, red);
                set(glow::TEXTURE_SWIZZLE_G, green);
                set(glow::TEXTURE_SWIZZLE_B, blue);
                set(glow::TEXTURE_SWIZZLE_A, glow::ONE);
                texture
            } else {
                self.new_texture((width, height), Some(&bitmap.pixels()))?
            };
            self.uploaded(bitmap);
            texture
        };
        self.textures.insert(
            bitmap.id(),
            Texture {
                of: Rc::downgrade(bitmap),
                texture,
            },
        );
        Ok(texture)
    }

    unsafe fn new_texture(
        &self,
        size: (u32, u32),
        pixels: Option<&[u8]>,
    ) -> Result<glow::Texture, Error> {
        let gl = &self.gl;
        // OpenGL reads as many bytes as the size says
        let length = size.0 as usize * size.1 as usize * 4;
        if pixels.is_some_and(|p| p.len() < length) {
            return Err(Error("an image without its pixels".into()));
        }
        // SAFETY: the context is current.
        unsafe {
            let texture = gl.create_texture().map_err(|e| fail("texture", e))?;
            gl.bind_texture(glow::TEXTURE_2D, Some(texture));
            for (name, value) in [
                (glow::TEXTURE_MIN_FILTER, glow::LINEAR),
                (glow::TEXTURE_MAG_FILTER, glow::LINEAR),
                (glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE),
                (glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE),
            ] {
                gl.tex_parameter_i32(glow::TEXTURE_2D, name, value.cast_signed());
            }
            gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::RGBA8.cast_signed(),
                size.0.cast_signed(),
                size.1.cast_signed(),
                0,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(pixels),
            );
            Ok(texture)
        }
    }

    /// Mixes them once and keeps the result.
    unsafe fn mixed(
        &mut self,
        colors: &Rc<Colors>,
        size: (u32, u32),
    ) -> Result<glow::Texture, Error> {
        let key = (Rc::as_ptr(colors), size.0, size.1);
        if let Some(mixed) = self.mixed.get(&key) {
            return Ok(mixed.texture);
        }
        // SAFETY: the context is current.
        let texture = unsafe {
            if colors.glow.len() <= GLOWS {
                let texture = self.new_texture(size, None)?;
                self.draw_on(texture, size, || self.mix(colors, size))?;
                texture
            } else {
                let pixels = Pixels::gradient(size, &colors.gradient, &colors.glow);
                self.new_texture(size, Some(&pixels.data))?
            }
        };
        let of = Rc::downgrade(colors);
        self.mixed.insert(key, MixedColors { of, texture });
        Ok(texture)
    }

    /// Draws with `f` on a texture of ours instead of the window.
    unsafe fn draw_on(
        &self,
        texture: glow::Texture,
        size: (u32, u32),
        f: impl FnOnce(),
    ) -> Result<(), Error> {
        let gl = &self.gl;
        // SAFETY: the context is current. The default framebuffer is bound again at the end, also after errors.
        unsafe {
            let framebuffer = gl
                .create_framebuffer()
                .map_err(|e| fail("framebuffer", e))?;
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(framebuffer));
            gl.framebuffer_texture_2d(
                glow::FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                Some(texture),
                0,
            );
            let complete =
                gl.check_framebuffer_status(glow::FRAMEBUFFER) == glow::FRAMEBUFFER_COMPLETE;
            if complete {
                self.viewport(size);
                f();
            }
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            gl.delete_framebuffer(framebuffer);
            complete
                .then_some(())
                .ok_or_else(|| Error("can't draw into a texture".into()))
        }
    }

    /// All of what is drawn on, as `Pixels::gradient` does.
    unsafe fn mix(&self, colors: &Colors, size: (u32, u32)) {
        let (gl, program) = (&self.gl, &self.colors);
        let mut stops = [[0.0; 4]; Gradient::MAX];
        let count = colors.gradient.colors().len().max(1);
        for (stop, color) in stops.iter_mut().zip(colors.gradient.colors()) {
            *stop = to_oklab(*color);
        }
        let (sin, cos) = colors.gradient.angle.to_radians().sin_cos();
        let length = cos.abs() + sin.abs();
        let places = colors.glow.iter().map(|glow| {
            [
                glow.x / 100.0,
                glow.y / 100.0,
                (glow.size / 100.0).max(0.001),
                0.0,
            ]
        });
        let places: Vec<[f32; 4]> = places.collect();
        let lights: Vec<_> = colors
            .glow
            .iter()
            .map(|glow| to_oklab(glow.color))
            .collect();
        // SAFETY: the context is current. The arrays are no longer than those of the program.
        unsafe {
            program.start(gl);
            gl.uniform_4_f32_slice(program.at("gradient"), stops.as_flattened());
            gl.uniform_1_i32(program.at("stops"), count as i32);
            gl.uniform_2_f32(program.at("direction"), cos / length, sin / length);
            gl.uniform_4_f32_slice(program.at("places"), places.as_flattened());
            gl.uniform_4_f32_slice(program.at("lights"), lights.as_flattened());
            gl.uniform_1_i32(program.at("count"), colors.glow.len() as i32);
            gl.uniform_1_f32(program.at("high"), size.1 as f32 / size.0 as f32);
            let screen = Rect::new(0.0, 0.0, size.0 as f32, size.1 as f32);
            program.draw(gl, size, screen, 0.0, false);
        }
    }

    /// Blurs once and keeps the result.
    unsafe fn blurred(
        &mut self,
        bitmap: &Rc<Bitmap>,
        blur: &Blur,
        size: (u32, u32),
    ) -> Result<glow::Texture, Error> {
        let key = (bitmap.id(), size.0, size.1);
        if let Some(image) = self.blurred.get(&key)
            && image.blur == *blur
        {
            return Ok(image.texture);
        }
        // SAFETY: the context is current. The default framebuffer is bound again at the end, also after errors.
        let result = unsafe {
            let source = self.texture(bitmap)?;
            let framebuffer = self
                .gl
                .create_framebuffer()
                .map_err(|e| fail("framebuffer", e))?;
            self.gl
                .bind_framebuffer(glow::FRAMEBUFFER, Some(framebuffer));
            self.gl.disable(glow::BLEND);
            let whole = Rect::new(0.0, 0.0, size.0 as f32, size.1 as f32);
            let (width, height) = bitmap.size();
            let place = whole.cover(width, height);
            let result = self
                .new_texture(size, None)
                .and_then(|front| Ok([front, self.new_texture(size, None)?]))
                .and_then(|textures| self.blur(source, place, blur, size, textures));
            self.gl.enable(glow::BLEND);
            self.gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            self.gl.delete_framebuffer(framebuffer);
            self.viewport(size);
            result
        };
        let [texture, other] = result?;
        // SAFETY: the context is current, and nothing uses this one any more.
        unsafe { self.gl.delete_texture(other) };
        self.blurred.insert(
            key,
            BlurredImage {
                of: Rc::downgrade(bitmap),
                blur: *blur,
                texture,
            },
        );
        Ok(texture)
    }

    /// `place`: where the source is on the result. The first of the textures that it gives back has that.
    unsafe fn blur(
        &self,
        source: glow::Texture,
        place: Rect,
        blur: &Blur,
        size: (u32, u32),
        [mut front, mut back]: [glow::Texture; 2],
    ) -> Result<[glow::Texture; 2], Error> {
        let gl = &self.gl;
        let screen = Rect::new(0.0, 0.0, size.0 as f32, size.1 as f32);
        // SAFETY: the context is current with a framebuffer of ours bound.
        unsafe {
            self.viewport(size);
            let pass = |program: &Program, from: glow::Texture, to: glow::Texture, rect: Rect| {
                gl.framebuffer_texture_2d(
                    glow::FRAMEBUFFER,
                    glow::COLOR_ATTACHMENT0,
                    glow::TEXTURE_2D,
                    Some(to),
                    0,
                );
                gl.bind_texture(glow::TEXTURE_2D, Some(from));
                gl.uniform_1_i32(program.at("image"), 0);
                program.draw(gl, size, rect, 0.0, false);
            };

            self.blur_prepare.start(gl);
            gl.uniform_1_f32(self.blur_prepare.at("contrast"), blur.contrast);
            gl.uniform_1_f32(self.blur_prepare.at("brightness"), blur.brightness);
            pass(&self.blur_prepare, source, front, place);
            if gl.check_framebuffer_status(glow::FRAMEBUFFER) != glow::FRAMEBUFFER_COMPLETE {
                return Err(Error("can't draw into a texture".into()));
            }

            // Each pass halves (doubles) the part of the texture that is used. No more than that is drawn
            let passes = blur.passes.min(8);
            let parts = used_parts(size, passes, blur.size);
            let only = |level: u32| {
                let (width, height) = parts.get(level as usize).copied().unwrap_or(size);
                gl.scissor(0, 0, width as i32, height as i32);
            };
            gl.enable(glow::SCISSOR_TEST);
            self.blur_down.start(gl);
            gl.uniform_1_f32(self.blur_down.at("size"), blur.size);
            gl.uniform_2_f32(
                self.blur_down.at("half_pixel"),
                1.0 / screen.width,
                1.0 / screen.height,
            );
            gl.uniform_1_i32(self.blur_down.at("passes"), passes as i32);
            gl.uniform_1_f32(self.blur_down.at("vibrancy"), blur.vibrancy);
            gl.uniform_1_f32(
                self.blur_down.at("vibrancy_darkness"),
                blur.vibrancy_darkness,
            );
            for level in 1..=passes {
                only(level);
                pass(&self.blur_down, front, back, screen);
                std::mem::swap(&mut front, &mut back);
            }
            self.blur_up.start(gl);
            gl.uniform_1_f32(self.blur_up.at("size"), blur.size);
            gl.uniform_2_f32(
                self.blur_up.at("half_pixel"),
                0.25 / screen.width,
                0.25 / screen.height,
            );
            for level in (0..passes).rev() {
                only(level);
                pass(&self.blur_up, front, back, screen);
                std::mem::swap(&mut front, &mut back);
            }
            gl.disable(glow::SCISSOR_TEST);
            self.blur_finish.start(gl);
            gl.uniform_1_f32(self.blur_finish.at("noise"), blur.noise);
            gl.uniform_1_f32(self.blur_finish.at("brightness"), blur.brightness);
            pass(&self.blur_finish, front, back, screen);
            Ok([back, front])
        }
    }
}

/// How much of the textures of a blur is used, from the top left corner, before and after each of the passes that make it
/// smaller. A pass also reads what is around the part that the next one needs, as far away as the size of the blur says.
fn used_parts((width, height): (u32, u32), passes: u32, size: f32) -> Vec<(u32, u32)> {
    // And one more, as each pixel that is read is between two
    let around = |size: f32| size.max(0.0).ceil() + 2.0;
    // On the way up it reads half as far as on the way down
    let mut margins = vec![0.0];
    for level in 1..=passes as usize {
        let below: f32 = margins.get(level - 1).copied().unwrap_or(0.0);
        margins.push((below / 2.0).ceil() + around(size / 2.0));
    }
    let mut needed = 0.0_f32;
    for margin in margins.iter_mut().rev() {
        *margin = margin.max(needed);
        needed = *margin * 2.0 + around(size);
    }
    let part = |length: u32, level: usize, margin: f32| {
        let used = (length as f32 / (1 << level) as f32).ceil() + margin;
        (used as u32).min(length)
    };
    let parts = margins.iter().enumerate();
    parts
        .map(|(level, margin)| (part(width, level, *margin), part(height, level, *margin)))
        .collect()
}

impl Program {
    unsafe fn new(
        gl: &glow::Context,
        fragment: &str,
        uniforms: &[&'static str],
    ) -> Result<Self, Error> {
        // SAFETY: the context is current.
        unsafe {
            let program = gl.create_program().map_err(|e| fail("shader", e))?;
            for (kind, source) in [
                (glow::VERTEX_SHADER, VERTEX),
                (glow::FRAGMENT_SHADER, fragment),
            ] {
                let shader = gl.create_shader(kind).map_err(|e| fail("shader", e))?;
                gl.shader_source(shader, &format!("{HEADER}{source}"));
                gl.compile_shader(shader);
                if !gl.get_shader_compile_status(shader) {
                    return Err(fail("shader", gl.get_shader_info_log(shader)));
                }
                gl.attach_shader(program, shader);
                gl.delete_shader(shader);
            }
            gl.link_program(program);
            if !gl.get_program_link_status(program) {
                return Err(fail("shader", gl.get_program_info_log(program)));
            }
            let uniforms = uniforms
                .iter()
                .chain(&["surface", "rect", "grow", "up"])
                .filter_map(|name| Some((*name, gl.get_uniform_location(program, name)?)))
                .collect();
            Ok(Self { program, uniforms })
        }
    }

    fn at(&self, name: &str) -> Option<&glow::UniformLocation> {
        self.uniforms.get(name)
    }

    unsafe fn start(&self, gl: &glow::Context) {
        // SAFETY: the context is current.
        unsafe { gl.use_program(Some(self.program)) };
    }

    /// `up`: the first row is at the top, as on a window. Textures have it at the start.
    unsafe fn draw(
        &self,
        gl: &glow::Context,
        surface: (u32, u32),
        rect: Rect,
        grow: f32,
        up: bool,
    ) {
        // SAFETY: the context is current with this program. The vertices are made in the shader.
        unsafe {
            gl.uniform_2_f32(self.at("surface"), surface.0 as f32, surface.1 as f32);
            gl.uniform_4_f32(self.at("rect"), rect.x, rect.y, rect.width, rect.height);
            gl.uniform_1_f32(self.at("grow"), grow);
            gl.uniform_1_f32(self.at("up"), if up { 1.0 } else { -1.0 });
            gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_blur_only_draws_what_it_needs() {
        assert_eq!(used_parts((2560, 1600), 0, 8.0), [(2560, 1600)]);
        let parts = used_parts((2560, 1600), 3, 8.0);
        assert_eq!(parts[0], (2560, 1600), "all of the picture");
        for (level, (width, height)) in parts.iter().enumerate().skip(1) {
            let (whole, high) = (2560 >> level, 1600 >> level);
            assert!(
                *width > whole + 8 && *width < whole + 100,
                "{level}: {width}"
            );
            assert!(
                *height > high + 8 && *height < high + 100,
                "{level}: {height}"
            );
        }
        // Never more than there is
        assert_eq!(used_parts((10, 10), 2, 100.0), [(10, 10); 3]);
    }
}
