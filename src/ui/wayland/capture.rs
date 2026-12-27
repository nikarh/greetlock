//! A picture of the desktop, taken right before locking: to fade from, and to blur behind the lock screen.

use std::rc::Rc;

use greetlock_render::{Bitmap, Pixels};
use wayland_client::protocol::{wl_output, wl_shm};
use wayland_client::{Connection, Dispatch, QueueHandle, WEnum, delegate_noop};
use wayland_protocols::ext::image_capture_source::v1::client::{
    ext_image_capture_source_v1::ExtImageCaptureSourceV1,
    ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1,
};
use wayland_protocols::ext::image_copy_capture::v1::client::{
    ext_image_copy_capture_frame_v1::{self, ExtImageCopyCaptureFrameV1},
    ext_image_copy_capture_manager_v1::{self, ExtImageCopyCaptureManagerV1},
    ext_image_copy_capture_session_v1::{self, ExtImageCopyCaptureSessionV1},
};
use wayland_protocols_wlr::screencopy::v1::client::{
    zwlr_screencopy_frame_v1::{self, ZwlrScreencopyFrameV1},
    zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1,
};

use super::shm::Buffer;
use super::{App, Painter};

/// What the compositor says about the picture while it is taken.
#[derive(Default)]
pub struct Capture {
    frame: Option<Frame>,
    size: (u32, u32),
    format: Option<(wl_shm::Format, u32)>,
    transform: Option<wl_output::Transform>,
    upside_down: bool,
    buffer: Option<Buffer>,
    over: bool,
}

enum Frame {
    Ext(
        ExtImageCopyCaptureSessionV1,
        Option<ExtImageCopyCaptureFrameV1>,
    ),
    Wlr(ZwlrScreencopyFrameV1),
}

impl Capture {
    pub fn is_over(&self) -> bool {
        self.over
    }

    /// Nothing is left to do but to wait.
    pub fn is_requested(&self) -> bool {
        self.over || self.buffer.is_some()
    }
}

impl App {
    /// Whether the compositor can do it at all.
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
                let new = session.create_frame(qh, id);
                new.attach_buffer(&buffer.buffer);
                let (width, height) = (buffer.width.cast_signed(), buffer.height.cast_signed());
                new.damage_buffer(0, 0, width, height);
                new.capture();
                *frame = Some(new);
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
            match capture.frame.take() {
                Some(Frame::Ext(session, frame)) => {
                    if let Some(frame) = frame {
                        frame.destroy();
                    }
                    session.destroy();
                }
                Some(Frame::Wlr(frame)) => frame.destroy(),
                None => {}
            }
            if !capture.over {
                tracing::warn!("a picture of the desktop took too long");
                continue;
            }
            output.desktop = capture.picture(on_gpu).map(Rc::new);
        }
    }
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
            Event::Done => app.capture_into_buffer(*id, qh),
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
        _: &QueueHandle<Self>,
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
            Event::Failed { .. } => app.capture_done(*id, false),
            _ => {}
        }
    }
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
