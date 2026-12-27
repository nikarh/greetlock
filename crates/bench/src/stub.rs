//! The other end of the Wayland connection: takes pictures and gives them back, as a compositor would that shows each of
//! them at once. It has no display, no input and no socket that others could find, only one end of a socket pair.
//!
//! It can't lock anything. It says that it could, since the lock screen doesn't start otherwise, and ends the benchmark if
//! it is asked to, but for the one that measures how long that takes: that one hears that the screen is locked, and nothing
//! else happens.

use std::collections::HashMap;
use std::io::Write;
use std::os::fd::{AsFd, AsRawFd, OwnedFd};
use std::os::unix::fs::{FileExt, MetadataExt};
use std::os::unix::net::UnixStream;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use rustix::event::{PollFd, PollFlags};
use rustix::fs::MemfdFlags;
use wayland_backend::protocol::{Argument, Interface, Message};
use wayland_backend::server::{
    Backend, ClientData, ClientId, GlobalHandler, GlobalId, Handle, ObjectData, ObjectId,
};
use wayland_client::protocol::{
    wl_compositor::WlCompositor, wl_output::WlOutput, wl_seat::WlSeat, wl_shm::WlShm,
};
use wayland_client::{Connection, Proxy};
use wayland_protocols::ext::session_lock::v1::client::ext_session_lock_manager_v1::ExtSessionLockManagerV1;
use wayland_protocols::wp::fractional_scale::v1::client::wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1;
use wayland_protocols::wp::linux_dmabuf::zv1::client::zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1;
use wayland_protocols::wp::viewporter::client::wp_viewporter::WpViewporter;
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::ZwlrLayerShellV1;
use wayland_protocols_wlr::screencopy::v1::client::zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1;

/// `XRGB8888` and `ARGB8888`, as the kernel calls them.
const FORMATS: [u32; 2] = [0x3432_5258, 0x3432_5241];
/// How pictures may lie in memory: as the driver likes it, line by line, and what compositors offer on Intel's GPUs. The
/// driver takes the best that it knows.
const MODIFIERS: [u64; 5] = [
    0x00ff_ffff_ffff_ffff,
    0,
    0x0100_0000_0000_0009,
    0x0100_0000_0000_000d,
    0x0100_0000_0000_000f,
];

/// The kernel's number of the key.
pub const CAPS_LOCK: u32 = 58;

#[derive(Debug, Clone, Copy)]
pub struct Output {
    pub name: &'static str,
    pub size: (u32, u32),
    pub millimeters: (u32, u32),
    /// Pixels for each logical one
    pub scale: f32,
}

/// A picture arrived.
#[derive(Debug, Clone, Copy)]
pub struct Commit {
    pub at: Instant,
    /// For a locked screen
    pub locks: bool,
}

/// Whether somebody may ask to lock the screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Locks {
    Never,
    AsAsked,
}

enum Order {
    Key(u32),
}

/// Ends with the connection.
pub struct Stub {
    orders: Sender<Order>,
    wake: UnixStream,
    commits: Receiver<Commit>,
}

impl Stub {
    /// With a keyboard, and the keymap of `keymap`.
    #[must_use]
    pub fn start(outputs: &[Output], keymap: &str, locks: Locks) -> (Self, Connection) {
        let (ours, theirs) = UnixStream::pair().expect("a socket pair");
        let (wake, woken) = UnixStream::pair().expect("a socket pair");
        let (orders, ordered) = channel();
        let (committed, commits) = channel();
        let state = State {
            outputs: outputs.to_vec(),
            keymap: keymap.to_owned(),
            gpu: gpu(),
            surfaces: HashMap::new(),
            pools: HashMap::new(),
            buffers: HashMap::new(),
            keyboard: None,
            locked: 0,
            locks,
            serial: 0,
            started: Instant::now(),
            committed,
        };
        std::thread::spawn(move || serve(state, ours, &woken, &ordered));
        let connection = Connection::from_socket(theirs).expect("libwayland-client");
        let stub = Self {
            orders,
            wake,
            commits,
        };
        (stub, connection)
    }

    /// Somebody presses a key and lets go of it, by the kernel's number.
    pub fn press(&self, key: u32) {
        self.orders.send(Order::Key(key)).expect("the stub");
        (&self.wake).write_all(b"x").expect("the stub");
    }

    /// The pictures since the last time.
    #[must_use]
    pub fn commits(&self) -> Vec<Commit> {
        self.commits.try_iter().collect()
    }

    /// Only what comes from now on counts.
    pub fn forget_commits(&self) {
        self.commits.try_iter().for_each(drop);
    }
}

/// The number of the node to draw with. None: the driver draws with the CPU.
fn gpu() -> Option<u64> {
    let nodes = std::fs::read_dir("/dev/dri").ok()?;
    let mut nodes: Vec<_> = nodes
        .flatten()
        .filter(|node| node.file_name().to_string_lossy().starts_with("renderD"))
        .collect();
    nodes.sort_by_key(std::fs::DirEntry::file_name);
    Some(nodes.first()?.metadata().ok()?.rdev())
}

#[derive(Default)]
struct Surface {
    next: Option<ObjectId>,
    shown: Option<ObjectId>,
    callbacks: Vec<ObjectId>,
    /// One over the desktop, until it knows its size
    layer: Option<(ObjectId, usize)>,
    locks: bool,
}

struct Picture {
    pool: Option<ObjectId>,
    offset: u64,
    length: usize,
}

struct State {
    outputs: Vec<Output>,
    keymap: String,
    gpu: Option<u64>,
    surfaces: HashMap<ObjectId, Surface>,
    /// The memory that pictures without a GPU are in
    pools: HashMap<ObjectId, std::fs::File>,
    buffers: HashMap<ObjectId, Picture>,
    keyboard: Option<ObjectId>,
    /// The modifiers that stay on
    locked: u32,
    locks: Locks,
    serial: u32,
    started: Instant,
    committed: Sender<Commit>,
}

fn serve(mut state: State, client: UnixStream, woken: &UnixStream, orders: &Receiver<Order>) {
    struct Client;
    impl ClientData for Client {}

    let mut backend = Backend::<State>::new().expect("a server");
    let mut handle = backend.handle();
    let add = |interface: &'static Interface, version, index| {
        handle.create_global::<State>(interface, version, Arc::new(Global(index)));
    };
    add(WlCompositor::interface(), 6, 0);
    add(WlShm::interface(), 1, 0);
    add(WlSeat::interface(), 7, 0);
    add(WpViewporter::interface(), 1, 0);
    add(WpFractionalScaleManagerV1::interface(), 1, 0);
    add(ExtSessionLockManagerV1::interface(), 1, 0);
    add(ZwlrScreencopyManagerV1::interface(), 3, 0);
    if state.locks == Locks::AsAsked {
        add(ZwlrLayerShellV1::interface(), 4, 0);
    }
    if state.gpu.is_some() {
        add(ZwpLinuxDmabufV1::interface(), 4, 0);
    }
    for index in 0..state.outputs.len() {
        add(WlOutput::interface(), 4, index);
    }
    handle
        .insert_client(client, Arc::new(Client))
        .expect("a client");
    woken.set_nonblocking(true).expect("a socket");
    loop {
        {
            let clients = backend.poll_fd();
            let mut polls =
                [clients, woken.as_fd()].map(|fd| PollFd::from_borrowed_fd(fd, PollFlags::IN));
            let _ = rustix::event::poll(&mut polls, None);
            if polls[1].revents().contains(PollFlags::HUP) {
                return;
            }
        }
        let _ = std::io::Read::read(&mut &*woken, &mut [0; 64]);
        for Order::Key(key) in orders.try_iter() {
            state.press(&backend.handle(), key);
        }
        let _ = backend.dispatch_all_clients(&mut state);
        let _ = backend.flush(None);
    }
}

type Arguments<Fd> = Vec<Argument<ObjectId, Fd>>;

fn send(handle: &Handle, to: &ObjectId, opcode: u16, args: Arguments<i32>) {
    // It may be gone already
    let _ = handle.send_event(Message {
        sender_id: to.clone(),
        opcode,
        args: args.into_iter().collect(),
    });
}

fn text(text: &str) -> Argument<ObjectId, i32> {
    let text = std::ffi::CString::new(text).expect("a text");
    Argument::Str(Some(Box::new(text)))
}

fn bytes(bytes: &[u8]) -> Argument<ObjectId, i32> {
    Argument::Array(Box::new(bytes.to_vec()))
}

/// Shares some memory, with an event that has the file and its length after `first`.
fn send_file(handle: &Handle, to: &ObjectId, first: Option<u32>, content: &[u8]) {
    let file = rustix::fs::memfd_create("stub", MemfdFlags::CLOEXEC).expect("memory");
    let file = std::fs::File::from(file);
    file.write_all_at(content, 0).expect("memory");
    let mut args: Arguments<i32> = first.map(Argument::Uint).into_iter().collect();
    args.push(Argument::Fd(file.as_raw_fd()));
    args.push(Argument::Uint(content.len() as u32));
    // It is copied while this runs
    send(handle, to, u16::from(first.is_none()), args);
}

struct Global(usize);

impl GlobalHandler<State> for Global {
    fn bind(
        self: Arc<Self>,
        handle: &Handle,
        state: &mut State,
        _: ClientId,
        _: GlobalId,
        id: ObjectId,
    ) -> Arc<dyn ObjectData<State>> {
        match id.interface().name {
            "wl_shm" => {
                for format in [0, 1] {
                    send(handle, &id, 0, vec![Argument::Uint(format)]);
                }
            }
            // Only a keyboard
            "wl_seat" => send(handle, &id, 0, vec![Argument::Uint(2)]),
            "wl_output" => {
                let output = state.outputs[self.0];
                let int = |x: u32| Argument::Int(x.cast_signed());
                let (width, height) = output.millimeters;
                let (zero, name) = (Argument::Int(0), text(output.name));
                let place = [
                    zero.clone(),
                    zero.clone(),
                    int(width),
                    int(height),
                    zero.clone(),
                ];
                let mut geometry = place.to_vec();
                geometry.extend([text("stub"), name.clone(), zero]);
                send(handle, &id, 0, geometry);
                let (width, height) = output.size;
                let mode = [Argument::Uint(3), int(width), int(height), int(90_000)];
                send(handle, &id, 1, mode.to_vec());
                send(handle, &id, 3, vec![int(output.scale.ceil() as u32)]);
                send(handle, &id, 4, vec![name]);
                send(handle, &id, 2, vec![]);
            }
            _ => {}
        }
        Arc::new(Object(self.0))
    }
}

/// With the position of the output it belongs to, if any.
struct Object(usize);

impl ObjectData<State> for Object {
    fn request(
        self: Arc<Self>,
        handle: &Handle,
        state: &mut State,
        _: ClientId,
        message: Message<ObjectId, OwnedFd>,
    ) -> Option<Arc<dyn ObjectData<State>>> {
        let new = message.args.iter().find_map(|argument| match argument {
            Argument::NewId(id) => Some(id.clone()),
            _ => None,
        });
        // A picture is of the output that it was asked for with
        let output = message.args.iter().find_map(|argument| match argument {
            Argument::Object(id) if id.interface().name == "wl_output" => {
                let data = handle.get_object_data::<State>(id.clone()).ok()?;
                Some(data.downcast_ref::<Self>()?.0)
            }
            _ => None,
        });
        let output = output.unwrap_or(0);
        let data = new.is_some().then(|| Arc::new(Self(output)) as _);
        state.request(handle, message, new, output);
        data
    }

    fn destroyed(self: Arc<Self>, _: &Handle, state: &mut State, _: ClientId, id: ObjectId) {
        state.surfaces.remove(&id);
        state.pools.remove(&id);
        state.buffers.remove(&id);
        state.keyboard.take_if(|keyboard| *keyboard == id);
    }
}

impl State {
    /// `new` is what the request makes.
    fn request(
        &mut self,
        handle: &Handle,
        message: Message<ObjectId, OwnedFd>,
        new: Option<ObjectId>,
        output: usize,
    ) {
        let sender = message.sender_id;
        let int = |argument: Option<&Argument<ObjectId, OwnedFd>>| match argument {
            Some(Argument::Int(value)) => u64::try_from(*value).unwrap_or(0),
            _ => 0,
        };
        match (sender.interface().name, message.opcode, new) {
            ("ext_session_lock_manager_v1", 1, Some(lock)) if self.locks == Locks::AsAsked => {
                send(handle, &lock, 0, vec![]);
            }
            ("ext_session_lock_v1", 1, Some(role)) => {
                let surface = message.args.iter().find_map(|argument| match argument {
                    Argument::Object(id) if self.surfaces.contains_key(id) => Some(id),
                    _ => None,
                });
                let surface = surface.and_then(|id| self.surfaces.get_mut(id));
                if let Some(surface) = surface {
                    surface.locks = true;
                    self.configure(handle, &role, output);
                }
            }
            ("zwlr_layer_shell_v1", 0, Some(role)) => {
                let surface = message.args.iter().find_map(|argument| match argument {
                    Argument::Object(id) if self.surfaces.contains_key(id) => Some(id),
                    _ => None,
                });
                let surface = surface.and_then(|id| self.surfaces.get_mut(id));
                if let Some(surface) = surface {
                    surface.layer = Some((role, output));
                }
            }
            ("ext_session_lock_manager_v1", 1, _) => {
                // Not even by mistake
                let _ = writeln!(std::io::stderr(), "the benchmark may not lock a screen");
                std::process::abort();
            }
            ("wl_compositor", 0, Some(surface)) => {
                self.surfaces.insert(surface, Surface::default());
            }
            ("wl_surface", opcode, new) => {
                self.surface(handle, &sender, opcode, new, &message.args);
            }
            ("wl_shm", 0, Some(pool)) => {
                if let Some(Argument::Fd(file)) = message.args.into_iter().nth(1) {
                    self.pools.insert(pool, file.into());
                }
            }
            ("wl_shm_pool", 0, Some(buffer)) => {
                let [offset, height, stride] = [1, 3, 4].map(|i| int(message.args.get(i)));
                let picture = Picture {
                    pool: Some(sender),
                    offset,
                    length: (height * stride) as usize,
                };
                // The pool goes before the buffer, its memory stays
                self.keep(&buffer, &picture);
                self.buffers.insert(buffer, picture);
            }
            ("wl_seat", 1, Some(keyboard)) => {
                let mut keymap = self.keymap.clone().into_bytes();
                keymap.push(0);
                send_file(handle, &keyboard, Some(1), &keymap);
                let repeat = [600, 40].map(Argument::Int);
                send(handle, &keyboard, 5, repeat.to_vec());
                self.keyboard = Some(keyboard);
            }
            ("zwp_linux_dmabuf_v1", 2 | 3, Some(feedback)) => self.offer(handle, &feedback),
            ("zwlr_screencopy_manager_v1", 0, Some(frame)) => {
                let (width, height) = self.outputs[output].size;
                let buffer = [1, width, height, width * 4].map(Argument::Uint);
                send(handle, &frame, 0, buffer.to_vec());
                send(handle, &frame, 6, vec![]);
            }
            ("zwlr_screencopy_frame_v1", 0, _) => {
                if let Some(Argument::Object(buffer)) = message.args.first() {
                    self.fill(buffer);
                }
                send(handle, &sender, 1, vec![Argument::Uint(0)]);
                send(handle, &sender, 2, vec![Argument::Uint(0); 3]);
            }
            _ => {}
        }
    }

    fn surface(
        &mut self,
        handle: &Handle,
        id: &ObjectId,
        opcode: u16,
        new: Option<ObjectId>,
        args: &[Argument<ObjectId, OwnedFd>],
    ) {
        let Some(surface) = self.surfaces.get_mut(id) else {
            return;
        };
        match (opcode, new, args.first()) {
            (1, _, Some(Argument::Object(buffer))) => {
                surface.next = Some(buffer.clone()).filter(|buffer| !buffer.is_null());
            }
            (3, Some(callback), _) => surface.callbacks.push(callback),
            (6, ..) => {
                if let Some(next) = surface.next.take() {
                    let _ = self.committed.send(Commit {
                        at: Instant::now(),
                        locks: surface.locks,
                    });
                    // It is on the screen, and the one before isn't any more
                    let before = surface.shown.replace(next.clone());
                    if let Some(before) = before.filter(|before| *before != next) {
                        send(handle, &before, 0, vec![]);
                    }
                }
                let time = self.started.elapsed().as_millis() as u32;
                for callback in surface.callbacks.drain(..) {
                    send(handle, &callback, 0, vec![Argument::Uint(time)]);
                }
                if let Some((role, output)) = surface.layer.take() {
                    self.configure(handle, &role, output);
                }
            }
            _ => {}
        }
    }

    /// Says how large a surface is that covers an output.
    fn configure(&mut self, handle: &Handle, role: &ObjectId, output: usize) {
        self.serial += 1;
        let Output { size, scale, .. } = self.outputs[output];
        let [width, height] = [size.0, size.1].map(|x| (x as f32 / scale).round() as u32);
        let event = [self.serial, width, height].map(Argument::Uint);
        send(handle, role, 0, event.to_vec());
    }

    fn press(&mut self, handle: &Handle, key: u32) {
        let Some(keyboard) = &self.keyboard else {
            return;
        };
        for down in [1, 0] {
            self.serial += 1;
            let time = self.started.elapsed().as_millis() as u32;
            let event = [self.serial, time, key, down].map(Argument::Uint);
            send(handle, keyboard, 3, event.to_vec());
        }
        if key == CAPS_LOCK {
            // Clients are told what it does
            self.locked ^= 2;
            let modifiers = [self.serial, 0, 0, self.locked, 0].map(Argument::Uint);
            send(handle, keyboard, 4, modifiers.to_vec());
        }
    }

    /// Which pictures it takes from the GPU.
    fn offer(&self, handle: &Handle, feedback: &ObjectId) {
        let Some(gpu) = self.gpu else { return };
        let mut table = Vec::new();
        for format in FORMATS {
            for modifier in MODIFIERS {
                table.extend(format.to_ne_bytes());
                table.extend([0; 4]);
                table.extend(modifier.to_ne_bytes());
            }
        }
        let count = (FORMATS.len() * MODIFIERS.len()) as u16;
        let all: Vec<u8> = (0..count).flat_map(u16::to_ne_bytes).collect();
        send_file(handle, feedback, None, &table);
        send(handle, feedback, 2, vec![bytes(&gpu.to_ne_bytes())]);
        send(handle, feedback, 4, vec![bytes(&gpu.to_ne_bytes())]);
        send(handle, feedback, 6, vec![Argument::Uint(0)]);
        send(handle, feedback, 5, vec![bytes(&all)]);
        send(handle, feedback, 3, vec![]);
        send(handle, feedback, 0, vec![]);
    }

    fn keep(&mut self, buffer: &ObjectId, picture: &Picture) {
        let pool = picture.pool.as_ref().and_then(|pool| self.pools.get(pool));
        if let Some(file) = pool.and_then(|pool| pool.try_clone().ok()) {
            self.pools.insert(buffer.clone(), file);
        }
    }

    /// Puts a picture of a desktop there.
    fn fill(&self, buffer: &ObjectId) {
        static DESKTOP: Mutex<Vec<u8>> = Mutex::new(Vec::new());
        let (Some(picture), Some(file)) = (self.buffers.get(buffer), self.pools.get(buffer)) else {
            return;
        };
        let mut desktop = DESKTOP.lock().expect("the desktop");
        let mut random = 1_u32;
        while desktop.len() < picture.length {
            random = random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let place = (desktop.len() >> 12) as u8;
            desktop.extend([place, place ^ (random >> 27) as u8, 90, 255]);
        }
        let part = &desktop[..picture.length];
        file.write_all_at(part, picture.offset)
            .expect("the memory of the picture");
    }
}
