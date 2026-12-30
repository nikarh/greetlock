//! A surface that covers an output, and drawing on it.
#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]

use std::rc::Rc;
use std::time::{Duration, Instant};

use greetlock_render::{Error, Op, Rect, cpu};
use wayland_client::protocol::wl_buffer::WlBuffer;
use wayland_client::protocol::{
    wl_callback, wl_callback::WlCallback, wl_shm, wl_surface::WlSurface,
};
use wayland_client::{Connection, Dispatch, QueueHandle, delegate_noop};
use wayland_protocols::ext::session_lock::v1::client::ext_session_lock_surface_v1::{
    self, ExtSessionLockSurfaceV1,
};
use wayland_protocols::wp::alpha_modifier::v1::client::{
    wp_alpha_modifier_surface_v1::WpAlphaModifierSurfaceV1, wp_alpha_modifier_v1::WpAlphaModifierV1,
};
use wayland_protocols::wp::fractional_scale::v1::client::{
    wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1,
    wp_fractional_scale_v1::{self, WpFractionalScaleV1},
};
use wayland_protocols::wp::presentation_time::client::{
    wp_presentation::WpPresentation,
    wp_presentation_feedback::{self, WpPresentationFeedback},
};
use wayland_protocols::wp::viewporter::client::{
    wp_viewport::WpViewport, wp_viewporter::WpViewporter,
};
use wayland_protocols::xdg::shell::client::{
    xdg_surface::{self, XdgSurface},
    xdg_toplevel::{self, XdgToplevel},
    xdg_wm_base::{self, XdgWmBase},
};
use wayland_protocols_wlr::layer_shell::v1::client::{
    zwlr_layer_shell_v1::{Layer, ZwlrLayerShellV1},
    zwlr_layer_surface_v1::{self, Anchor, KeyboardInteractivity, ZwlrLayerSurfaceV1},
};

use super::capture::OnGpu;
use super::shm::Buffer;
use super::{App, Painter};
use greetlock_scene::config::{Color, Fade};
use greetlock_scene::scene::{Scene, Size, Tools};

pub enum Role {
    /// Drawn ahead of time, before the screen is locked
    None,
    Lock(ExtSessionLockSurfaceV1),
    Layer(ZwlrLayerSurfaceV1),
    Window(XdgSurface, XdgToplevel),
}

enum Canvas {
    Gl(greetlock_gl::Window),
    Shm(Vec<Buffer>),
}

pub struct View {
    pub surface: WlSurface,
    pub role: Role,
    pub scene: Scene,
    viewport: Option<WpViewport>,
    fractional: Option<WpFractionalScaleV1>,
    alpha: Option<WpAlphaModifierSurfaceV1>,
    canvas: Option<Canvas>,
    /// In logical pixels, once the compositor said it
    pub size: Option<(u32, u32)>,
    /// To answer along with the next frame
    configured: Option<u32>,
    /// What was drawn but not shown yet, and how large
    pub drawn: Option<Size>,
    pub dirty: bool,
    /// When a moving background is drawn again, if nothing else is before
    background: Option<Instant>,
    /// The compositor will say when it wants the next frame
    pub waiting: bool,
    /// The frame of `drawn`, if nothing had to be drawn for it
    pub first: Option<WlBuffer>,
    /// A transparent pixel, if that was it
    nothing: Option<Buffer>,
    /// How opaque the frame of `drawn` is over the picture of the desktop
    opacity: f32,
    /// The last frame that was handed over still shows the desktop
    pub shows_desktop: bool,
    /// Whether the display has a frame that isn't faded
    complete: Complete,
    /// The questions about such frames that the compositor hasn't answered
    asked: Vec<u32>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Complete {
    No,
    HandedOver,
    Shown,
    /// All that were handed over so far never got there
    Discarded,
}

impl View {
    /// Whether the display shows it without the desktop. A compositor says that it drew a frame before the display has it,
    /// and that may never come if the compositor ends first, or another session takes the displays.
    pub fn is_complete(&self) -> bool {
        self.complete == Complete::Shown
    }

    /// Whether there is nothing more to wait for unless another frame is drawn.
    pub fn is_answered(&self) -> bool {
        matches!(self.complete, Complete::Shown | Complete::Discarded)
    }

    /// When a background moves on, or the cursor comes or goes.
    ///
    /// Not while the compositor has to do something first: show the last frame, or say how large the next one is.
    pub fn next_background(&self) -> Option<Instant> {
        [self.background, self.scene.next_blink()]
            .into_iter()
            .flatten()
            .min()
            .filter(|_| !self.waiting && self.drawn.is_none())
    }
}

/// A transparent pixel over the desktop: tells the scale of the output and when the compositor draws.
pub struct Prelock {
    surface: WlSurface,
    layer: ZwlrLayerSurfaceV1,
    fractional: Option<WpFractionalScaleV1>,
    pixel: Buffer,
    configured: bool,
    waiting: bool,
    /// How many frames the compositor drew with it
    frames: u32,
    /// Not before that it drew the last one
    drawn: Option<Instant>,
}

impl Prelock {
    /// The compositor said how large it is.
    #[cfg(test)]
    pub fn is_ready(&self) -> bool {
        self.configured
    }

    /// The compositor drew a frame a moment ago, and will show it before it draws the next one. When there is enough time
    /// until then, what it is told now is in that one as a whole.
    pub fn has_time(&self, now: Instant, refresh: Duration) -> bool {
        // One that had nothing to do draws the first one at once, at any time between two refreshes of the display
        let in_step = self.frames >= 2;
        // Half of it, since it may well draw some time before the display needs it
        let early = |drawn| now.saturating_duration_since(drawn) < refresh / 2;
        in_step && self.drawn.is_some_and(early)
    }
}

impl Drop for Prelock {
    fn drop(&mut self) {
        if let Some(fractional) = &self.fractional {
            fractional.destroy();
        }
        self.layer.destroy();
        self.surface.destroy();
    }
}

/// Which frame callback it is.
pub enum FrameOf {
    View(u32),
    /// One that isn't faded, with the number of the question
    Complete(u32),
    Prelock(u32),
}

impl App {
    pub fn add_prelock(&mut self, id: u32, qh: &QueueHandle<Self>) {
        let globals = &self.globals;
        let (Some(compositor), Some(shell), Some(shm)) =
            (&globals.compositor, &globals.layer_shell, &globals.shm)
        else {
            return;
        };
        let Some(output) = self.outputs.iter_mut().find(|o| o.id == id) else {
            return;
        };
        if output.prelock.is_some() {
            return;
        }
        let Ok(pixel) = Buffer::new(shm, qh, (1, 1), 4, wl_shm::Format::Argb8888) else {
            return;
        };
        let surface = compositor.create_surface(qh, ());
        let fractional = globals
            .fractional
            .as_ref()
            .map(|f| f.get_fractional_scale(&surface, qh, id));
        let layer = shell.get_layer_surface(
            &surface,
            Some(&output.output),
            Layer::Overlay,
            "greetlock".into(),
            qh,
            id,
        );
        // All of the output, like a lock surface
        layer.set_size(0, 0);
        layer.set_anchor(Anchor::all());
        layer.set_exclusive_zone(-1);
        // The keyboard and the pointer stay where they are
        let nowhere = compositor.create_region(qh, ());
        surface.set_input_region(Some(&nowhere));
        nowhere.destroy();
        surface.commit();
        output.prelock = Some(Prelock {
            surface,
            layer,
            fractional,
            pixel,
            configured: false,
            waiting: false,
            frames: 0,
            drawn: None,
        });
    }

    /// The next frame with the transparent pixels, wherever none is waited for.
    pub fn request_prelock_frames(&mut self, qh: &QueueHandle<Self>) {
        // Nobody has to know when it draws one if it fades
        if self.lock.is_some() || self.core.fade == Fade::Compositor {
            return;
        }
        for output in &mut self.outputs {
            let ready = |p: &&mut Prelock| p.configured && !p.waiting;
            if let Some(prelock) = output.prelock.as_mut().filter(ready) {
                prelock.waiting = true;
                prelock.surface.frame(qh, FrameOf::Prelock(output.id));
                prelock.surface.attach(Some(&prelock.pixel.buffer), 0, 0);
                prelock.surface.damage_buffer(0, 0, 1, 1);
                prelock.surface.commit();
            }
        }
    }

    /// Without a role the surface isn't shown, but can be drawn on.
    pub fn add_view(&mut self, id: u32, qh: &QueueHandle<Self>) {
        let globals = &self.globals;
        let Some(compositor) = &globals.compositor else {
            return;
        };
        let Some(output) = self.outputs.iter_mut().find(|o| o.id == id) else {
            return;
        };
        if output.view.is_some() {
            return;
        }
        let surface = compositor.create_surface(qh, ());
        // Both or none: the scale is only of use with a buffer that isn't a multiple of the size
        let (viewport, fractional) = match (&globals.viewporter, &globals.fractional) {
            (Some(viewporter), Some(manager)) => (
                Some(viewporter.get_viewport(&surface, qh, ())),
                Some(manager.get_fractional_scale(&surface, qh, id)),
            ),
            _ => (None, None),
        };
        let compositor_fades = self.core.fade == Fade::Compositor;
        let alpha = globals
            .alpha
            .as_ref()
            .filter(|_| compositor_fades)
            .map(|a| a.get_surface(&surface, qh, ()));
        // Whatever is shown before the first drawn frame: without this it counts as opaque, and a compositor that waits for
        // that says that the screen is locked while the desktop is still to fade out
        if let Some(alpha) = &alpha {
            alpha.set_multiplier(0);
        }
        output.view = Some(View {
            surface,
            role: Role::None,
            scene: output
                .scene
                .take()
                .unwrap_or_else(|| Scene::new(&self.core.config, self.core.mode, &output.name)),
            viewport,
            fractional,
            alpha,
            canvas: None,
            size: None,
            configured: None,
            drawn: None,
            first: None,
            nothing: None,
            dirty: true,
            background: None,
            waiting: false,
            opacity: 0.0,
            shows_desktop: false,
            complete: Complete::No,
            asked: Vec::new(),
        });
    }

    pub fn show_on_lock(&mut self, id: u32, qh: &QueueHandle<Self>) {
        self.add_view(id, qh);
        let Some(lock) = &self.lock else { return };
        if let Some(output) = self.outputs.iter_mut().find(|o| o.id == id)
            && let Some(view) = &mut output.view
            && matches!(view.role, Role::None)
        {
            let surface = lock.get_lock_surface(&view.surface, &output.output, qh, id);
            view.role = Role::Lock(surface);
        }
    }

    pub fn show_greeter(&mut self, id: u32, qh: &QueueHandle<Self>) {
        // A window can't be on every output, one has to do
        let layers = self.globals.layer_shell.is_some();
        if !layers && self.outputs.iter().any(|o| o.view.is_some()) {
            return;
        }
        self.add_view(id, qh);
        let globals = &self.globals;
        let Some(output) = self.outputs.iter_mut().find(|o| o.id == id) else {
            return;
        };
        let Some(view) = &mut output.view else { return };
        if let Some(shell) = &globals.layer_shell {
            let layer = shell.get_layer_surface(
                &view.surface,
                Some(&output.output),
                Layer::Overlay,
                "greetlock".into(),
                qh,
                id,
            );
            layer.set_size(0, 0);
            layer.set_anchor(Anchor::all());
            layer.set_exclusive_zone(-1);
            layer.set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
            view.role = Role::Layer(layer);
        } else if let Some(shell) = &globals.xdg_shell {
            let xdg_surface = shell.get_xdg_surface(&view.surface, qh, id);
            let window = xdg_surface.get_toplevel(qh, id);
            window.set_title("greetlock".into());
            window.set_app_id("greetlock".into());
            window.set_fullscreen(None);
            view.role = Role::Window(xdg_surface, window);
        }
        view.surface.commit();
    }

    pub fn remove_view(&mut self, id: u32) {
        let view = self
            .outputs
            .iter_mut()
            .find(|o| o.id == id)
            .and_then(|o| o.view.take());
        let Some(view) = view else { return };
        drop(view.canvas);
        // The role goes before the surface
        match view.role {
            Role::None => {}
            Role::Lock(surface) => surface.destroy(),
            Role::Layer(layer) => layer.destroy(),
            Role::Window(surface, window) => {
                window.destroy();
                surface.destroy();
            }
        }
        if let Some(alpha) = view.alpha {
            alpha.destroy();
        }
        if let Some(fractional) = view.fractional {
            fractional.destroy();
        }
        if let Some(viewport) = view.viewport {
            viewport.destroy();
        }
        view.surface.destroy();
    }

    /// Whether nothing has to be drawn for the first picture, since the fade hasn't begun in it: it is the picture of the
    /// desktop as the compositor made it, or nothing if that shows the desktop itself. The memory for the others can wait
    /// until it is shown.
    pub fn starts_with_desktop(&mut self, id: u32, now: Instant, qh: &QueueHandle<Self>) -> bool {
        // Less than any of the 255 steps of a color
        let begins = self.core.opacity(now) < 1.0 / 512.0;
        let Some(output) = self.outputs.iter_mut().find(|o| o.id == id) else {
            return false;
        };
        let size = output.size(None, &self.core.config);
        let (Some(size), Some(view), true) = (size, &mut output.view, begins) else {
            return false;
        };
        view.first = match (self.core.fade, &output.desktop, &view.viewport) {
            (Fade::Capture, Some(desktop), _) => {
                let fits = (desktop.width(), desktop.height()) == (size.width, size.height);
                let there = output.desktop_buffer.as_ref().and_then(OnGpu::buffer);
                there.filter(|_| fits).cloned()
            }
            (Fade::Compositor, _, Some(_)) => {
                let shm = self.globals.shm.as_ref();
                let new = |shm| Buffer::new(shm, qh, (1, 1), 4, wl_shm::Format::Argb8888);
                view.nothing = shm.and_then(|shm| new(shm).ok());
                view.nothing.as_ref().map(|nothing| nothing.buffer.clone())
            }
            _ => None,
        };
        if view.first.is_some() {
            view.drawn = Some(size);
            view.opacity = 0.0;
        }
        view.first.is_some()
    }

    /// Draws the first frame before there is a place for it, which takes the longest: the images go to the GPU and
    /// get blurred. The size is a guess that is almost always right.
    pub fn draw_ahead(&mut self, id: u32, now: Instant) -> Result<(), Error> {
        let Some(size) = self
            .outputs
            .iter()
            .find(|o| o.id == id)
            .and_then(|o| o.size(None, &self.core.config))
        else {
            return Ok(());
        };
        self.draw_ahead_of(id, size, now)
    }

    fn draw_ahead_of(&mut self, id: u32, size: Size, now: Instant) -> Result<(), Error> {
        self.draw(id, size, now)?;
        // The GPU has something to do until it is shown
        if let Painter::Gl(gl) = &self.painter {
            gl.flush();
        }
        Ok(())
    }

    /// Images, colors and blurs for a display that is new, while the compositor makes up its mind how large its picture is.
    /// Together with the picture itself they can take longer than there is for a frame of the others.
    pub fn prepare_view(&mut self, id: u32, now: Instant) -> Result<(), Error> {
        let Some(output) = self.outputs.iter_mut().find(|o| o.id == id) else {
            return Ok(());
        };
        let size = output.size(None, &self.core.config);
        let (Some(size), Some(view)) = (size, &mut output.view) else {
            return Ok(());
        };
        let mut tools = Tools {
            fonts: &mut self.core.fonts,
            images: &mut self.core.images,
            desktop: output.desktop.as_ref(),
            shaders: matches!(self.painter, Painter::Gl(_)),
            now,
        };
        let ops = view.scene.draw(&self.core.state, size, &mut tools);
        let pixels = (size.width, size.height);
        match &mut self.painter {
            Painter::Gl(gl) => gl.prepare(pixels, &ops),
            Painter::Cpu(painter) => {
                painter.prepare(pixels, &ops);
                Ok(())
            }
        }
    }

    /// A picture that is there only now, while the screen is locked: goes to the GPU part by part, is made ready for each
    /// display, and only then it is shown. Each time one step, so that no frame has to wait for all of it.
    pub fn take_in(&mut self, now: Instant) -> Result<(), Error> {
        let Some(arriving) = &mut self.arriving else {
            return Ok(());
        };
        if let Some(bitmap) = arriving.pictures.last() {
            let uploaded = match &mut self.painter {
                Painter::Gl(gl) => gl.upload(bitmap)?,
                Painter::Cpu(_) => true,
            };
            if uploaded {
                arriving.pictures.pop();
            }
        } else if let Some(id) = arriving.displays.pop() {
            self.core.images.show_arriving(true);
            let result = self.prepare_view(id, now);
            self.core.images.show_arriving(false);
            result?;
        } else {
            self.arriving = None;
            self.core.images.arrived();
            self.core.redraw();
        }
        Ok(())
    }

    pub fn finish_drawing(&self) {
        if let Painter::Gl(gl) = &self.painter {
            gl.finish();
        }
    }

    /// While the compositor shows a first picture that wasn't drawn here, there is time to get the memory for the next one.
    pub fn prepare_fade(&mut self, now: Instant) -> Result<(), Error> {
        for id in self.ids() {
            let Some(output) = self.outputs.iter().find(|o| o.id == id) else {
                continue;
            };
            let Some(view) = &output.view else { continue };
            let size = view.size.filter(|_| view.waiting && view.canvas.is_none());
            let Some(size) = size.and_then(|size| output.size(Some(size), &self.core.config))
            else {
                continue;
            };
            self.draw_ahead_of(id, size, now)?;
            // Again once it is known when it is shown
            if let Some(output) = self.outputs.iter_mut().find(|o| o.id == id)
                && let Some(view) = &mut output.view
            {
                view.drawn = None;
            }
        }
        Ok(())
    }

    /// The next picture shows everything as it is, and nothing on its way there. The compositor gets it at once.
    pub fn start_scenes_over(&mut self) {
        for output in &mut self.outputs {
            if let Some(view) = &mut output.view {
                view.scene = Scene::new(&self.core.config, self.core.mode, &output.name);
                view.dirty = true;
                view.drawn = None;
                view.waiting = false;
                view.complete = Complete::No;
                view.asked.clear();
            }
        }
    }

    /// Draws what changed, wherever the compositor is ready for it.
    pub fn render(&mut self, now: Instant, qh: &QueueHandle<Self>) -> Result<(), Error> {
        if std::mem::take(&mut self.core.stale) {
            for view in self.outputs.iter_mut().filter_map(|o| o.view.as_mut()) {
                view.dirty = true;
            }
        }
        self.core.move_backgrounds(now);
        for view in self.outputs.iter_mut().filter_map(|o| o.view.as_mut()) {
            view.dirty |= view.next_background().is_some_and(|at| now >= at);
        }
        let faded_in = self.core.opacity(now) >= 1.0;
        for index in 0..self.outputs.len() {
            let Some(output) = self.outputs.get(index) else {
                continue;
            };
            let id = output.id;
            let Some(view) = &output.view else { continue };
            // An output that is off doesn't ask for frames. Once the fade is over the desktop must not wait there for
            // somebody to wake it up
            let late = faded_in && view.shows_desktop;
            // A new size can't wait, the compositor does
            if !view.dirty || (view.waiting && view.configured.is_none() && !late) {
                continue;
            }
            let Some(logical) = view.size else { continue };
            let Some(size) = output.size(Some(logical), &self.core.config) else {
                continue;
            };
            // What was drawn ahead is the start of the fade, which may be over
            if view.drawn != Some(size) || (faded_in && view.opacity < 1.0) {
                self.draw(id, size, now)?;
            }
            self.show(id, logical, qh)?;
            self.core.shown.get_or_insert(now);
        }
        Ok(())
    }

    fn draw(&mut self, id: u32, size: Size, now: Instant) -> Result<(), Error> {
        let opacity = self.core.opacity(now);
        let fading = self.core.is_fading(now);
        let lock = self.core.is_lock();
        let shm = self.globals.shm.clone();
        let Some(output) = self.outputs.iter_mut().find(|o| o.id == id) else {
            return Ok(());
        };
        let Some(view) = &mut output.view else {
            return Ok(());
        };
        let mut tools = Tools {
            fonts: &mut self.core.fonts,
            images: &mut self.core.images,
            desktop: output.desktop.as_ref(),
            shaders: matches!(self.painter, Painter::Gl(_)),
            now,
        };
        let mut ops = view.scene.draw(&self.core.state, size, &mut tools);
        if opacity < 1.0 && view.alpha.is_none() {
            let screen = Rect::new(0.0, 0.0, size.width as f32, size.height as f32);
            let rest = 1.0 - opacity;
            if !lock {
                ops.push(Op::fill(screen, Color::new(0, 0, 0, 255).fade(rest)));
            } else if self.core.fade == Fade::Capture
                && let Some(desktop) = &output.desktop
            {
                ops.push(Op::Image {
                    bitmap: desktop.clone(),
                    rect: screen,
                    radius: 0.0,
                    opacity: rest,
                    clip: None,
                });
            }
        }
        if let Some(alpha) = &view.alpha {
            alpha.set_multiplier((f64::from(opacity) * f64::from(u32::MAX)) as u32);
        }

        let pixels = (size.width, size.height);
        let mut covered = 0;
        match &mut self.painter {
            Painter::Gl(gl) => {
                if view.canvas.is_none() {
                    view.canvas = Some(Canvas::Gl(gl.open(&view.surface, pixels)?));
                }
                if let Some(Canvas::Gl(window)) = &view.canvas {
                    covered = gl.draw(window, pixels, &ops)?;
                }
            }
            Painter::Cpu(painter) => {
                let canvas = view.canvas.get_or_insert_with(|| Canvas::Shm(Vec::new()));
                let (Canvas::Shm(buffers), Some(shm)) = (canvas, shm) else {
                    return Err(Error("no shared memory".into()));
                };
                let fits = |b: &Buffer| (b.width, b.height) == pixels;
                buffers.retain(|b| b.is_busy() || fits(b));
                let free = buffers.iter().position(|b| !b.is_busy() && fits(b));
                let mut buffer = if let Some(free) = free {
                    buffers.remove(free)
                } else {
                    let stride = size.width * 4;
                    Buffer::new(&shm, &self.qh, pixels, stride, wl_shm::Format::Argb8888)
                        .map_err(|e| Error(format!("shared memory: {e}")))?
                };
                let before = buffer.ops.take();
                let mut target = cpu::Target {
                    data: buffer.data(),
                    width: size.width as usize,
                    height: size.height as usize,
                    pitch: size.width as usize * 4,
                };
                match before {
                    Some(before) => painter.redraw(&mut target, &before, &ops),
                    None => painter.draw(&mut target, &ops),
                }
                // A picture of what was typed would stay in memory with them
                buffer.ops = (!ops.iter().any(Op::is_private)).then_some(ops);
                // The last one is the one to show
                buffers.push(buffer);
            }
        }
        view.dirty = view.scene.is_animating() || fading;
        // At an even pace, whatever else was drawn meanwhile and however late this is
        view.background = view.scene.pace(covered).map(|pace| match view.background {
            Some(at) if at > now => at,
            Some(at) if at + pace > now => at + pace,
            _ => now + pace,
        });
        view.drawn = Some(size);
        view.first = None;
        view.opacity = opacity;
        Ok(())
    }

    fn show(&mut self, id: u32, logical: (u32, u32), qh: &QueueHandle<Self>) -> Result<(), Error> {
        let Some(output) = self.outputs.iter_mut().find(|o| o.id == id) else {
            return Ok(());
        };
        let scale = output.scale() as i32;
        let Some(view) = &mut output.view else {
            return Ok(());
        };
        if let Some(serial) = view.configured.take() {
            match &view.role {
                Role::None => return Ok(()),
                Role::Lock(surface) => surface.ack_configure(serial),
                Role::Layer(layer) => layer.ack_configure(serial),
                Role::Window(surface, _) => surface.ack_configure(serial),
            }
        }
        if let Some(viewport) = &view.viewport {
            viewport.set_destination(logical.0.cast_signed(), logical.1.cast_signed());
        } else {
            view.surface.set_buffer_scale(scale);
        }
        view.shows_desktop = view.opacity < 1.0;
        if !view.waiting {
            view.waiting = true;
            view.surface.frame(qh, FrameOf::View(id));
        }
        if !view.shows_desktop && view.complete != Complete::Shown {
            // Each of them, since the next one may come before the display has this one, and is there instead
            if let Some(presentation) = &self.globals.presentation {
                self.questions += 1;
                view.asked.push(self.questions);
                presentation.feedback(&view.surface, qh, self.questions);
            } else if view.complete == Complete::No {
                // Not the callback above, which may still be about a frame before this one
                self.questions += 1;
                view.asked.push(self.questions);
                view.surface.frame(qh, FrameOf::Complete(self.questions));
            }
            view.complete = Complete::HandedOver;
        }
        view.drawn = None;
        // A login screen hides all that is behind it, once it has faded in. Compositors that keep a boot splash's picture
        // until something covers it need to know. It goes with the next commit
        if let Some(compositor) = &self.globals.compositor
            && !self.core.is_lock()
        {
            let region = (view.opacity >= 1.0).then(|| {
                let region = compositor.create_region(qh, ());
                region.add(0, 0, logical.0.cast_signed(), logical.1.cast_signed());
                region
            });
            view.surface.set_opaque_region(region.as_ref());
            if let Some(region) = region {
                region.destroy();
            }
        }
        if let Some(first) = view.first.take() {
            view.surface.attach(Some(&first), 0, 0);
            view.surface.damage_buffer(0, 0, i32::MAX, i32::MAX);
            view.surface.commit();
            return Ok(());
        }
        match (&view.canvas, &self.painter) {
            (Some(Canvas::Gl(window)), Painter::Gl(gl)) => gl.present(window)?,
            (Some(Canvas::Shm(buffers)), _) => {
                if let Some(buffer) = buffers.last() {
                    buffer.set_busy();
                    view.surface.attach(Some(&buffer.buffer), 0, 0);
                    view.surface.damage_buffer(0, 0, i32::MAX, i32::MAX);
                    view.surface.commit();
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Those of the backgrounds, which can take the driver a tenth of a second.
    pub fn compile_shaders(&mut self) -> Result<(), Error> {
        let Painter::Gl(gl) = &mut self.painter else {
            return Ok(());
        };
        let mode = self.core.mode;
        let mut ops = Vec::new();
        for background in &self.core.config.background {
            if background.mode.includes(&mode)
                && let Some(shader) = background.shader()
            {
                ops.push(Op::Shader {
                    shader: Rc::new(shader),
                    seconds: 0.0,
                    resolution: 1.0,
                    zoom: 1.0,
                });
            }
        }
        // The size doesn't matter for them
        gl.prepare((1, 1), &ops)?;
        Ok(())
    }

    /// Images, fonts and blurs for a lock screen that isn't shown yet.
    pub fn warm_up(&mut self, now: Instant) -> Result<(), Error> {
        for output in &mut self.outputs {
            let Some(size) = output.size(None, &self.core.config) else {
                continue;
            };
            let new = || Scene::new(&self.core.config, self.core.mode, &output.name);
            let scene = output.scene.get_or_insert_with(new);
            let mut tools = Tools {
                fonts: &mut self.core.fonts,
                images: &mut self.core.images,
                desktop: None,
                shaders: matches!(self.painter, Painter::Gl(_)),
                now,
            };
            let ops = scene.draw(&self.core.state, size, &mut tools);
            if let Painter::Gl(gl) = &mut self.painter {
                gl.prepare((size.width, size.height), &ops)?;
            }
        }
        Ok(())
    }

    /// Whether the display has the frame that was asked about.
    fn display_has(&mut self, question: u32, shown: bool) {
        let mut views = self.outputs.iter_mut().filter_map(|o| o.view.as_mut());
        // It may have been about a frame of before the scenes started over, or of a view that is gone
        let Some(view) = views.find(|view| view.asked.contains(&question)) else {
            return;
        };
        if shown {
            view.complete = Complete::Shown;
            view.asked.clear();
            return;
        }
        view.asked.retain(|asked| *asked != question);
        if view.asked.is_empty() {
            view.complete = Complete::Discarded;
            // Somebody waits for one that gets there
            view.dirty |= !self.core.said_shown;
        }
    }

    fn configure(&mut self, id: u32, serial: u32, size: (u32, u32)) {
        let Some(output) = self.outputs.iter_mut().find(|o| o.id == id) else {
            return;
        };
        let guess = output.logical_size();
        if let Some(view) = &mut output.view {
            view.configured = Some(serial);
            view.dirty = true;
            view.size = if size.0 > 0 && size.1 > 0 {
                Some(size)
            } else {
                guess
            };
        }
    }
}

impl Dispatch<ExtSessionLockSurfaceV1, u32> for App {
    fn event(
        app: &mut Self,
        _: &ExtSessionLockSurfaceV1,
        event: ext_session_lock_surface_v1::Event,
        id: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let ext_session_lock_surface_v1::Event::Configure {
            serial,
            width,
            height,
        } = event
        {
            app.configure(*id, serial, (width, height));
        }
    }
}

impl Dispatch<ZwlrLayerSurfaceV1, u32> for App {
    fn event(
        app: &mut Self,
        proxy: &ZwlrLayerSurfaceV1,
        event: zwlr_layer_surface_v1::Event,
        id: &u32,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        let Some(output) = app.outputs.iter_mut().find(|o| o.id == *id) else {
            return;
        };
        let prelock = output.prelock.as_mut().filter(|p| p.layer == *proxy);
        match event {
            zwlr_layer_surface_v1::Event::Configure {
                serial,
                width,
                height,
            } => {
                if let Some(prelock) = prelock {
                    prelock.layer.ack_configure(serial);
                    prelock.configured = true;
                    if width > 0 && height > 0 {
                        output.known_size = Some((width, height));
                    }
                    if app.core.phase == crate::ui::core::Phase::Locking {
                        app.request_prelock_frames(qh);
                    }
                } else {
                    app.configure(*id, serial, (width, height));
                }
            }
            zwlr_layer_surface_v1::Event::Closed => {
                if prelock.is_some() {
                    output.prelock = None;
                } else {
                    app.remove_view(*id);
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<XdgSurface, u32> for App {
    fn event(
        app: &mut Self,
        _: &XdgSurface,
        event: xdg_surface::Event,
        id: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            let size = app.window_size;
            app.configure(*id, serial, size);
        }
    }
}

impl Dispatch<XdgToplevel, u32> for App {
    fn event(
        app: &mut Self,
        _: &XdgToplevel,
        event: xdg_toplevel::Event,
        _: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_toplevel::Event::Configure { width, height, .. } = event {
            let size = |x: i32| u32::try_from(x).unwrap_or(0);
            app.window_size = (size(width), size(height));
        }
    }
}

impl Dispatch<XdgWmBase, ()> for App {
    fn event(
        _: &mut Self,
        shell: &XdgWmBase,
        event: xdg_wm_base::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            shell.pong(serial);
        }
    }
}

impl Dispatch<WpFractionalScaleV1, u32> for App {
    fn event(
        app: &mut Self,
        _: &WpFractionalScaleV1,
        event: wp_fractional_scale_v1::Event,
        id: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event
            && let Some(output) = app.outputs.iter_mut().find(|o| o.id == *id)
        {
            output.fractional = Some(scale as f32 / 120.0);
            if let Some(view) = &mut output.view {
                view.dirty = true;
            }
        }
    }
}

impl Dispatch<WlCallback, FrameOf> for App {
    fn event(
        app: &mut Self,
        _: &WlCallback,
        _: wl_callback::Event,
        of: &FrameOf,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match of {
            FrameOf::View(id) => app.display_shows(*id),
            FrameOf::Complete(question) => app.display_has(*question, true),
            FrameOf::Prelock(_) => {}
        }
        for output in &mut app.outputs {
            match of {
                FrameOf::View(id) if *id == output.id => {
                    if let Some(view) = &mut output.view {
                        view.waiting = false;
                    }
                }
                FrameOf::Prelock(id) if *id == output.id => {
                    if let Some(prelock) = &mut output.prelock {
                        prelock.waiting = false;
                        prelock.frames += 1;
                        prelock.drawn = Some(app.quiet);
                    }
                }
                _ => {}
            }
        }
        // Until the lock is asked for, which is at most a few of them
        if matches!(of, FrameOf::Prelock(_)) {
            app.request_prelock_frames(qh);
        }
    }
}

impl Dispatch<WpPresentationFeedback, u32> for App {
    fn event(
        app: &mut Self,
        _: &WpPresentationFeedback,
        event: wp_presentation_feedback::Event,
        question: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wp_presentation_feedback::Event::Presented { .. } => app.display_has(*question, true),
            wp_presentation_feedback::Event::Discarded => app.display_has(*question, false),
            _ => {}
        }
    }
}

// Which clock its times are of
delegate_noop!(App: ignore WpPresentation);
delegate_noop!(App: ignore WlSurface);
delegate_noop!(App: wayland_client::protocol::wl_region::WlRegion);
delegate_noop!(App: WpViewporter);
delegate_noop!(App: WpViewport);
delegate_noop!(App: WpFractionalScaleManagerV1);
delegate_noop!(App: WpAlphaModifierV1);
delegate_noop!(App: WpAlphaModifierSurfaceV1);
delegate_noop!(App: ZwlrLayerShellV1);
