//! A picture of the desktop, taken right before locking: to fade from, and to blur behind the lock screen.
//!
//! The compositor draws it into memory of the GPU if it can (`greetlock_gl::Shared`), else into memory that both share. That
//! takes much longer, for it to come from the GPU and for us to send it back.

use std::rc::Rc;

use std::os::fd::AsFd;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use greetlock_render::{Bitmap, Error, Pixels};
use wayland_client::protocol::{wl_buffer::WlBuffer, wl_output, wl_shm};
use wayland_client::{
    Connection, Dispatch, QueueHandle, WEnum, delegate_noop, event_created_child,
};
use wayland_protocols::ext::image_capture_source::v1::client::{
    ext_image_capture_source_v1::ExtImageCaptureSourceV1,
    ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1,
};
use wayland_protocols::ext::image_copy_capture::v1::client::{
    ext_image_copy_capture_frame_v1::{self, ExtImageCopyCaptureFrameV1},
    ext_image_copy_capture_manager_v1::{self, ExtImageCopyCaptureManagerV1},
    ext_image_copy_capture_session_v1::{self, ExtImageCopyCaptureSessionV1},
};
use wayland_protocols::wp::linux_dmabuf::zv1::client::{
    zwp_linux_buffer_params_v1::{self, ZwpLinuxBufferParamsV1},
    zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1,
};
use wayland_protocols_wlr::screencopy::v1::client::{
    zwlr_screencopy_frame_v1::{self, ZwlrScreencopyFrameV1},
    zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1,
};

use super::shm::{Buffer, Release};
use super::{App, Painter};

/// What the compositor says about the picture while it is taken.
#[derive(Default)]
pub struct Capture {
    frame: Option<Frame>,
    size: (u32, u32),
    format: Option<(wl_shm::Format, u32)>,
    /// The GPU of the compositor, and what it can draw into there
    device: Option<u64>,
    gpu_formats: Vec<greetlock_gl::Format>,
    /// On the GPU, once that was tried. Without `Ok` it can't be done there
    on_gpu: Option<Result<OnGpu, ()>>,
    transform: Option<wl_output::Transform>,
    upside_down: bool,
    buffer: Option<Buffer>,
    over: bool,
}

pub struct OnGpu {
    picture: Rc<Bitmap>,
    params: ZwpLinuxBufferParamsV1,
    /// Once the compositor took it
    buffer: Option<WlBuffer>,
}

impl OnGpu {
    pub fn buffer(&self) -> Option<&WlBuffer> {
        self.buffer.as_ref()
    }
}

impl Drop for OnGpu {
    fn drop(&mut self) {
        self.params.destroy();
        if let Some(buffer) = &self.buffer {
            buffer.destroy();
        }
    }
}

enum Frame {
    Ext(
        ExtImageCopyCaptureSessionV1,
        Option<ExtImageCopyCaptureFrameV1>,
    ),
    Wlr(ZwlrScreencopyFrameV1),
}

impl Capture {
    fn end(&mut self) {
        match self.frame.take() {
            Some(Frame::Ext(session, frame)) => {
                if let Some(frame) = frame {
                    frame.destroy();
                }
                session.destroy();
            }
            Some(Frame::Wlr(frame)) => frame.destroy(),
            None => {}
        }
    }

    pub fn is_over(&self) -> bool {
        self.over
    }

    /// Nothing is left to do but to wait.
    pub fn is_requested(&self) -> bool {
        let on_gpu = |on_gpu: &OnGpu| on_gpu.buffer.is_some();
        self.over || self.buffer.is_some() || matches!(&self.on_gpu, Some(Ok(b)) if on_gpu(b))
    }
}

impl App {
    /// What can be done before somebody asks for the lock. Not the memory for the pictures, which is a lot for all day long
    /// and takes little time to get.
    pub fn prepare_captures(&mut self) {
        let possible = self.globals.dmabuf.is_some() && self.globals.copy.is_some();
        if let Painter::Gl(gl) = &mut self.painter
            && possible
            && self.core.wants_desktop()
        {
            gl.prepare_to_share();
        }
    }

    /// Nobody needs the pictures any more: they are overwritten, and what was made from them.
    pub fn forget_desktop(&mut self) {
        self.forget_desktop_of(None);
    }

    /// None: of all outputs
    pub fn forget_desktop_of(&mut self, id: Option<u32>) {
        let outputs = self.outputs.iter_mut();
        for output in outputs.filter(|o| id.is_none_or(|id| o.id == id)) {
            output.desktop_buffer = None;
            let Some(desktop) = output.desktop.take() else {
                continue;
            };
            if let Painter::Gl(gl) = &mut self.painter {
                gl.wipe(&desktop);
            }
            desktop.wipe();
        }
    }

    /// Asks for one, if the compositor can do it at all.
    pub fn start_capture(&mut self, id: u32, qh: &QueueHandle<Self>) {
        let Some(output) = self.outputs.iter_mut().find(|o| o.id == id) else {
            return;
        };
        let frame = if let (Some(manager), Some(sources)) =
            (&self.globals.copy, &self.globals.copy_sources)
        {
            let source = sources.create_source(&output.output, qh, ());
            let options = ext_image_copy_capture_manager_v1::Options::empty();
            let session = manager.create_session(&source, options, qh, id);
            source.destroy();
            Frame::Ext(session, None)
        } else if let Some(manager) = &self.globals.screencopy {
            Frame::Wlr(manager.capture_output(0, &output.output, qh, id))
        } else {
            return;
        };
        output.capture = Some(Capture {
            frame: Some(frame),
            ..Capture::default()
        });
    }

    fn capture(&mut self, id: u32) -> Option<&mut Capture> {
        let output = self.outputs.iter_mut().find(|o| o.id == id)?;
        output.capture.as_mut()
    }

    fn capture_format(&mut self, id: u32, format: WEnum<wl_shm::Format>, stride: u32) {
        if let (Some(capture), WEnum::Value(format)) = (self.capture(id), format)
            && capture.format.is_none()
            && layout(format).is_some()
        {
            capture.format = Some((format, stride));
        }
    }

    /// Everything about the buffer is known: the compositor can fill one.
    fn capture_into_any(&mut self, id: u32, qh: &QueueHandle<Self>) {
        let Some(capture) = self.capture(id) else {
            return;
        };
        if capture.on_gpu.is_none() {
            let shared = self.share(id, qh);
            if let Err(error) = &shared {
                tracing::debug!("no picture of the desktop on the GPU: {error}");
            }
            if let Some(capture) = self.capture(id) {
                capture.on_gpu = Some(shared.map_err(|_| ()));
            }
        }
        // Otherwise the compositor says whether it takes the one on the GPU
        let refused = |c: &mut Capture| matches!(c.on_gpu, Some(Err(())));
        if self.capture(id).is_some_and(refused) {
            self.capture_into_buffer(id, qh);
        }
    }

    /// Memory of the GPU for it, which the compositor is told about.
    fn share(&mut self, id: u32, qh: &QueueHandle<Self>) -> Result<OnGpu, Error> {
        let not = |why: &str| Error(why.into());
        let output = self.outputs.iter().find(|o| o.id == id);
        let output = output.ok_or_else(|| not("the display is gone"))?;
        let capture = output.capture.as_ref();
        let capture = capture.ok_or_else(|| not("nobody wants it any more"))?;
        let dmabuf = self.globals.dmabuf.as_ref();
        let dmabuf = dmabuf.ok_or_else(|| not("no linux-dmabuf"))?;
        let device = capture.device.ok_or_else(|| not("not offered"))?;
        if output.transform != wl_output::Transform::Normal {
            return Err(not("the display is turned"));
        }
        let Painter::Gl(gl) = &mut self.painter else {
            return Err(not("drawing without the GPU"));
        };
        let shared = gl.share(capture.size, device, &capture.gpu_formats)?;
        let params = dmabuf.create_params(qh, id);
        let [high, low] = [shared.modifier >> 32, shared.modifier & 0xffff_ffff]
            .map(|half| u32::try_from(half).unwrap_or_default());
        for (index, plane) in (0..).zip(&shared.planes) {
            let (offset, stride) = (plane.offset, plane.stride);
            params.add(plane.file.as_fd(), index, offset, stride, high, low);
        }
        let (width, height) = (capture.size.0.cast_signed(), capture.size.1.cast_signed());
        let flags = zwp_linux_buffer_params_v1::Flags::empty();
        params.create(width, height, shared.format, flags);
        Ok(OnGpu {
            picture: shared.bitmap,
            params,
            buffer: None,
        })
    }

    /// The compositor took the memory of the GPU, or didn't.
    fn shared(&mut self, id: u32, buffer: Option<WlBuffer>, qh: &QueueHandle<Self>) {
        let Some(capture) = self.capture(id) else {
            return;
        };
        let size = capture.size;
        if let (Some(buffer), Some(Frame::Ext(session, frame)), Some(Ok(on_gpu))) =
            (buffer, &mut capture.frame, &mut capture.on_gpu)
        {
            *frame = Some(ask(session, &buffer, size, qh, id));
            on_gpu.buffer = Some(buffer);
        } else {
            self.not_on_gpu(id, qh);
        }
    }

    /// Takes it the other way.
    fn not_on_gpu(&mut self, id: u32, qh: &QueueHandle<Self>) {
        tracing::debug!("the compositor doesn't draw the desktop on the GPU for us");
        if let Some(capture) = self.capture(id) {
            capture.on_gpu = Some(Err(()));
            // There can only be one at a time
            if let Some(Frame::Ext(_, frame)) = &mut capture.frame
                && let Some(frame) = frame.take()
            {
                frame.destroy();
            }
        }
        self.capture_into_buffer(id, qh);
    }

    fn capture_into_buffer(&mut self, id: u32, qh: &QueueHandle<Self>) {
        let Some(shm) = self.globals.shm.clone() else {
            return;
        };
        let Some(capture) = self.capture(id).filter(|c| c.buffer.is_none()) else {
            return;
        };
        let buffer = capture
            .format
            .ok_or_else(|| std::io::Error::other("no usable format"))
            .and_then(|(format, stride)| {
                let stride = if stride == 0 {
                    capture.size.0 * 4
                } else {
                    stride
                };
                Buffer::new(&shm, qh, capture.size, stride, format)
            });
        let buffer = match buffer {
            Ok(buffer) => buffer,
            Err(error) => {
                tracing::warn!("can't take a picture of the desktop: {error}");
                capture.over = true;
                return;
            }
        };
        match &mut capture.frame {
            Some(Frame::Ext(session, frame)) => {
                let size = (buffer.width, buffer.height);
                *frame = Some(ask(session, &buffer.buffer, size, qh, id));
            }
            Some(Frame::Wlr(frame)) => frame.copy(&buffer.buffer),
            None => return,
        }
        capture.buffer = Some(buffer);
    }

    fn capture_done(&mut self, id: u32, good: bool) {
        if !good {
            tracing::warn!("the compositor doesn't give a picture of the desktop");
        }
        if let Some(capture) = self.capture(id) {
            capture.over = true;
            if !good {
                capture.buffer = None;
                capture.on_gpu = None;
            }
        }
    }

    /// Takes the pictures that are ready and gives up on the others.
    pub fn finish_captures(&mut self) {
        let on_gpu = matches!(self.painter, Painter::Gl(_));
        for output in &mut self.outputs {
            let Some(mut capture) = output.capture.take() else {
                continue;
            };
            capture.end();
            if !capture.over {
                tracing::warn!("a picture of the desktop took too long");
                if let (Some(Ok(on_gpu)), Painter::Gl(gl)) = (&capture.on_gpu, &mut self.painter) {
                    gl.wipe(&on_gpu.picture);
                }
                continue;
            }
            if let Some(Ok(on_gpu)) = capture.on_gpu.take() {
                output.desktop = Some(on_gpu.picture.clone());
                output.desktop_buffer = Some(on_gpu);
            } else {
                output.desktop = capture.picture(on_gpu).map(Rc::new);
            }
        }
    }
}

/// For the next picture of the output, all of it.
fn ask(
    session: &ExtImageCopyCaptureSessionV1,
    buffer: &WlBuffer,
    (width, height): (u32, u32),
    qh: &QueueHandle<App>,
    id: u32,
) -> ExtImageCopyCaptureFrameV1 {
    let frame = session.create_frame(qh, id);
    frame.attach_buffer(buffer);
    frame.damage_buffer(0, 0, width.cast_signed(), height.cast_signed());
    frame.capture();
    frame
}

/// Without an alpha channel, which would make the desktop transparent. What the compositor likes most comes first.
fn is_opaque(format: u32) -> bool {
    // "XR24" and so on
    format.to_le_bytes().first() == Some(&b'X')
}

impl Capture {
    #[allow(clippy::indexing_slicing)] // Fixed positions in 4 bytes
    fn picture(mut self, on_gpu: bool) -> Option<Bitmap> {
        let (format, stride) = self.format?;
        let layout = layout(format)?;
        let mut buffer = self.buffer.take()?;
        let (width, height) = (buffer.width as usize, buffer.height as usize);
        let stride = if stride == 0 {
            width * 4
        } else {
            stride as usize
        };
        let transform = self.transform.unwrap_or(wl_output::Transform::Normal);
        // Almost always. The picture is large, and somebody waits for the screen to be locked
        if on_gpu
            && let Layout::Bytes(channels) = layout
            && stride == width * 4
            && !self.upside_down
            && transform == wl_output::Transform::Normal
        {
            return Bitmap::shared((buffer.width, buffer.height), Box::new(buffer), channels);
        }
        let mut data = Vec::with_capacity(width * height * 4);
        let rows = buffer.data().chunks_exact(stride);
        let mut add = |row: &[u8]| {
            for p in row.as_chunks::<4>().0.iter().take(width) {
                data.extend_from_slice(&match layout {
                    Layout::Bytes([r, g, b]) => [p[r], p[g], p[b], 255],
                    Layout::Bits10 { red_first } => {
                        let value = u32::from_le_bytes(*p);
                        let part = |shift: u32| value.unbounded_shr(shift + 2).to_le_bytes()[0];
                        let (low, middle, high) = (part(0), part(10), part(20));
                        if red_first {
                            [low, middle, high, 255]
                        } else {
                            [high, middle, low, 255]
                        }
                    }
                });
            }
        };
        if self.upside_down {
            rows.rev().for_each(&mut add);
        } else {
            rows.for_each(&mut add);
        }
        let pixels = Pixels {
            width: buffer.width,
            height: buffer.height,
            data,
        };
        Some(turn(pixels, transform).into())
    }
}

#[derive(Clone, Copy)]
enum Layout {
    /// Where red, green and blue are
    Bytes([usize; 3]),
    Bits10 {
        /// In the lowest bits
        red_first: bool,
    },
}

fn layout(format: wl_shm::Format) -> Option<Layout> {
    use wl_shm::Format;
    Some(match format {
        Format::Xrgb8888 | Format::Argb8888 => Layout::Bytes([2, 1, 0]),
        Format::Xbgr8888 | Format::Abgr8888 => Layout::Bytes([0, 1, 2]),
        Format::Rgbx8888 | Format::Rgba8888 => Layout::Bytes([3, 2, 1]),
        Format::Bgrx8888 | Format::Bgra8888 => Layout::Bytes([1, 2, 3]),
        Format::Xrgb2101010 | Format::Argb2101010 => Layout::Bits10 { red_first: false },
        Format::Xbgr2101010 | Format::Abgr2101010 => Layout::Bits10 { red_first: true },
        _ => return None,
    })
}

/// The picture is as the panel shows it. Turns it to how it is looked at.
fn turn(pixels: Pixels, transform: wl_output::Transform) -> Pixels {
    use wl_output::Transform;
    // How often to turn by 90° clockwise, and whether to mirror before
    let (turns, mirror) = match transform {
        Transform::_90 => (1, false),
        Transform::_180 => (2, false),
        Transform::_270 => (3, false),
        Transform::Flipped => (0, true),
        // Mirrored after it was turned, which is turned the other way after it was mirrored
        Transform::Flipped90 => (3, true),
        Transform::Flipped180 => (2, true),
        Transform::Flipped270 => (1, true),
        _ => return pixels,
    };
    let (width, height) = (pixels.width as usize, pixels.height as usize);
    let (new_width, new_height) = if turns % 2 == 1 {
        (height, width)
    } else {
        (width, height)
    };
    let source = pixels.data.as_chunks::<4>().0;
    let mut data = Vec::with_capacity(pixels.data.len());
    for y in 0..new_height {
        for x in 0..new_width {
            let (from_x, from_y) = match turns {
                0 => (x, y),
                1 => (y, height - 1 - x),
                2 => (width - 1 - x, height - 1 - y),
                _ => (width - 1 - y, x),
            };
            let from_x = if mirror { width - 1 - from_x } else { from_x };
            let pixel = source.get(from_y * width + from_x);
            data.extend_from_slice(pixel.unwrap_or(&[0, 0, 0, 255]));
        }
    }
    let (width, height) = if turns % 2 == 1 {
        (pixels.height, pixels.width)
    } else {
        (pixels.width, pixels.height)
    };
    Pixels {
        width,
        height,
        data,
    }
}

impl Dispatch<ExtImageCopyCaptureSessionV1, u32> for App {
    fn event(
        app: &mut Self,
        _: &ExtImageCopyCaptureSessionV1,
        event: ext_image_copy_capture_session_v1::Event,
        id: &u32,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        use ext_image_copy_capture_session_v1::Event;
        match event {
            Event::BufferSize { width, height } => {
                if let Some(capture) = app.capture(*id) {
                    capture.size = (width, height);
                }
            }
            Event::ShmFormat { format } => app.capture_format(*id, format, 0),
            Event::DmabufDevice { device } => {
                if let Some(capture) = app.capture(*id) {
                    capture.device = device.try_into().ok().map(u64::from_ne_bytes);
                }
            }
            Event::DmabufFormat { format, modifiers } if is_opaque(format) => {
                let modifiers = modifiers.as_chunks::<8>().0.iter();
                let modifiers = modifiers.map(|m| u64::from_ne_bytes(*m)).collect();
                if let Some(capture) = app.capture(*id) {
                    capture.gpu_formats.push((format, modifiers));
                }
            }
            Event::Done => app.capture_into_any(*id, qh),
            Event::Stopped => app.capture_done(*id, false),
            _ => {}
        }
    }
}

impl Dispatch<ExtImageCopyCaptureFrameV1, u32> for App {
    fn event(
        app: &mut Self,
        _: &ExtImageCopyCaptureFrameV1,
        event: ext_image_copy_capture_frame_v1::Event,
        id: &u32,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        use ext_image_copy_capture_frame_v1::Event;
        match event {
            Event::Transform {
                transform: WEnum::Value(transform),
            } => {
                if let Some(capture) = app.capture(*id) {
                    capture.transform = Some(transform);
                }
            }
            Event::Ready => app.capture_done(*id, true),
            Event::Failed { .. } => {
                if app.capture(*id).is_some_and(|c| c.buffer.is_none()) {
                    app.not_on_gpu(*id, qh);
                } else {
                    app.capture_done(*id, false);
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwpLinuxBufferParamsV1, u32> for App {
    fn event(
        app: &mut Self,
        _: &ZwpLinuxBufferParamsV1,
        event: zwp_linux_buffer_params_v1::Event,
        id: &u32,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            zwp_linux_buffer_params_v1::Event::Created { buffer } => {
                app.shared(*id, Some(buffer), qh);
            }
            _ => app.shared(*id, None, qh),
        }
    }

    event_created_child!(App, ZwpLinuxBufferParamsV1, [
        zwp_linux_buffer_params_v1::EVT_CREATED_OPCODE =>
            (WlBuffer, Release::new(Arc::new(AtomicBool::new(false)))),
    ]);
}

impl Dispatch<ZwlrScreencopyFrameV1, u32> for App {
    fn event(
        app: &mut Self,
        frame: &ZwlrScreencopyFrameV1,
        event: zwlr_screencopy_frame_v1::Event,
        id: &u32,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        use wayland_client::Proxy;
        use zwlr_screencopy_frame_v1::{Event, Flags};
        match event {
            Event::Buffer {
                format,
                width,
                height,
                stride,
            } => {
                if let Some(capture) = app.capture(*id) {
                    capture.size = (width, height);
                }
                app.capture_format(*id, format, stride);
                // Older versions don't say that this was all
                if frame.version() < 3 {
                    app.capture_into_buffer(*id, qh);
                }
            }
            Event::BufferDone => app.capture_into_buffer(*id, qh),
            Event::Flags {
                flags: WEnum::Value(flags),
            } => {
                // This protocol doesn't say how the output is turned, but wl_output does
                let transform = app
                    .outputs
                    .iter()
                    .find(|o| o.id == *id)
                    .map(|o| o.transform);
                if let Some(capture) = app.capture(*id) {
                    capture.upside_down = flags.contains(Flags::YInvert);
                    capture.transform = transform;
                }
            }
            Event::Ready { .. } => app.capture_done(*id, true),
            Event::Failed => app.capture_done(*id, false),
            _ => {}
        }
    }
}

delegate_noop!(App: ExtImageCopyCaptureManagerV1);
delegate_noop!(App: ignore ZwpLinuxDmabufV1);
delegate_noop!(App: ExtOutputImageCaptureSourceManagerV1);
delegate_noop!(App: ExtImageCaptureSourceV1);
delegate_noop!(App: ZwlrScreencopyManagerV1);

#[cfg(test)]
mod tests {
    use super::*;

    /// 3x2, each pixel with a number: 0 1 2 / 3 4 5
    fn turned(transform: wl_output::Transform) -> (u32, Vec<u8>) {
        let data = (0..6).flat_map(|i| [i, 0, 0, 255]).collect();
        let pixels = turn(
            Pixels {
                width: 3,
                height: 2,
                data,
            },
            transform,
        );
        (
            pixels.width,
            pixels.data.iter().copied().step_by(4).collect(),
        )
    }

    #[test]
    fn turns() {
        use wl_output::Transform;
        assert_eq!(turned(Transform::Normal), (3, vec![0, 1, 2, 3, 4, 5]));
        assert_eq!(turned(Transform::_90), (2, vec![3, 0, 4, 1, 5, 2]));
        assert_eq!(turned(Transform::_180), (3, vec![5, 4, 3, 2, 1, 0]));
        assert_eq!(turned(Transform::_270), (2, vec![2, 5, 1, 4, 0, 3]));
        assert_eq!(turned(Transform::Flipped), (3, vec![2, 1, 0, 5, 4, 3]));
        assert_eq!(turned(Transform::Flipped90), (2, vec![0, 3, 1, 4, 2, 5]));
        assert_eq!(turned(Transform::Flipped180), (3, vec![3, 4, 5, 0, 1, 2]));
        assert_eq!(turned(Transform::Flipped270), (2, vec![5, 2, 4, 1, 3, 0]));
    }
}
