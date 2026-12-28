//! The other end of the Wayland connection: takes pictures and gives them back, as a compositor would that shows each of
//! them at once. Only what lies over the desktop has to wait for the display's next frame, since the lock screen looks at
//! those before it locks. It has no display, no input and no socket that others could find, only one end of a socket pair.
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
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

use crate::FRAME;
use rustix::event::{PollFd, PollFlags, Timespec};
use rustix::fs::MemfdFlags;
use wayland_backend::protocol::{Argument, Interface, Message};
use wayland_backend::server::{
    Backend, ClientData, ClientId, GlobalHandler, GlobalId, Handle, ObjectData, ObjectId,
};
use wayland_client::protocol::{
    wl_buffer::WlBuffer, wl_compositor::WlCompositor, wl_output::WlOutput, wl_seat::WlSeat, wl_shm::WlShm,
};
use wayland_client::{Connection, Proxy};
use wayland_protocols::ext::image_capture_source::v1::client::ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1;
use wayland_protocols::ext::image_copy_capture::v1::client::ext_image_copy_capture_manager_v1::ExtImageCopyCaptureManagerV1;
use wayland_protocols::ext::session_lock::v1::client::ext_session_lock_manager_v1::ExtSessionLockManagerV1;
use wayland_protocols::wp::alpha_modifier::v1::client::wp_alpha_modifier_v1::WpAlphaModifierV1;
use wayland_protocols::wp::fractional_scale::v1::client::wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1;
use wayland_protocols::wp::linux_dmabuf::zv1::client::zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1;
use wayland_protocols::wp::presentation_time::client::wp_presentation::WpPresentation;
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
    /// Nothing of the desktop is visible behind it
    pub covers: bool,
    /// It was said before it that the screen is locked
    pub locked: bool,
}

/// Whether somebody may ask to lock the screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Locks {
    Never,
    AsAsked,
    /// The desktop is visible behind a lock screen that says that it is translucent, and the screen is only locked once
    /// all of them are opaque. After that it becomes visible again behind one that isn't, for it to fade out
    OnceCovered,
}

/// What the stand-in does when it is asked for a picture of the desktop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Copies {
    Good,
    /// It can't draw into memory of the GPU after all
    FailOnGpu,
    Fail,
    /// Nothing is heard of them
    Never,
    /// Nobody can ask for one, as if the compositor refused it. Only from the start
    NotOffered,
}

/// Whether the displays show what they are given, for who asks. Frames are drawn in any case, and the stand-in says that.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flips {
    /// Nobody can ask. Only from the start
    NotOffered,
    /// At once
    Good,
    /// Not yet: whatever was asked is answered with the next change of this
    Held,
    /// Something else is there instead
    Discarded,
}

enum Order {
    Key(u32),
    Copies(Copies),
    Flips(Flips),
}

/// Ends with the connection.
pub struct Stub {
    orders: Sender<Order>,
    wake: UnixStream,
    commits: Receiver<Commit>,
    bound: Arc<Mutex<Vec<&'static str>>>,
}

impl Stub {
    /// With a keyboard, and the keymap of `keymap`.
    #[must_use]
    pub fn start(
        outputs: &[Output],
        keymap: &str,
        locks: Locks,
        copies: Copies,
        flips: Flips,
    ) -> (Self, Connection) {
        let bound = Arc::default();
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
            attached: HashMap::new(),
            drawn: vec![None; outputs.len()],
            due: Vec::new(),
            copies,
            flips,
            held: Vec::new(),
            bound: Arc::clone(&bound),
            multipliers: HashMap::new(),
            lock: None,
            said_locked: false,
            committed,
        };
        // Takes long without optimization, and later somebody waits for it
        let sizes = outputs.iter().map(|output| output.size);
        let largest = sizes.map(|(width, height)| width * height * 4).max();
        drop(desktop(largest.unwrap_or_default() as usize));
        std::thread::spawn(move || serve(state, ours, &woken, &ordered));
        let connection = Connection::from_socket(theirs).expect("libwayland-client");
        let stub = Self {
            orders,
            wake,
            commits,
            bound,
        };
        (stub, connection)
    }

    /// Somebody presses a key and lets go of it, by the kernel's number.
    pub fn press(&self, key: u32) {
        self.orders.send(Order::Key(key)).expect("the stub");
        (&self.wake).write_all(b"x").expect("the stub");
    }

    /// From now on.
    pub fn set_copies(&self, copies: Copies) {
        self.orders.send(Order::Copies(copies)).expect("the stub");
        (&self.wake).write_all(b"x").expect("the stub");
    }

    /// From now on, and for all that were held.
    pub fn set_flips(&self, flips: Flips) {
        self.orders.send(Order::Flips(flips)).expect("the stub");
        (&self.wake).write_all(b"x").expect("the stub");
    }

    /// The interfaces of everything that was asked for so far, by whoever is on this connection: also by the driver of the GPU.
    #[must_use]
    pub fn bound(&self) -> Vec<&'static str> {
        self.bound.lock().expect("the stub").clone()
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
    /// Who asks whether the display shows the next picture
    questions: Vec<ObjectId>,
    /// One over the desktop, until it knows its size
    layer: Option<(ObjectId, usize)>,
    locks: bool,
    covers: bool,
    /// The output that it lies over, with the desktop below
    over: Option<usize>,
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
    /// The buffers for pictures of the desktop, by what asks for one
    attached: HashMap<ObjectId, ObjectId>,
    /// When there was a frame last, or will be the next one, for each output
    drawn: Vec<Option<Instant>>,
    /// Who hears of the next one, and when. A picture of the desktop is one of a frame
    due: Vec<(Instant, ObjectId)>,
    copies: Copies,
    flips: Flips,
    /// Who asked whether a picture is on the display, and has no answer
    held: Vec<ObjectId>,
    bound: Arc<Mutex<Vec<&'static str>>>,
    /// Of the surfaces, by what sets them. Counts from the next commit on
    multipliers: HashMap<ObjectId, (ObjectId, u32)>,
    lock: Option<ObjectId>,
    said_locked: bool,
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
    add(WpAlphaModifierV1::interface(), 1, 0);
    add(ExtSessionLockManagerV1::interface(), 1, 0);
    let copies = state.copies != Copies::NotOffered;
    if copies {
        add(ZwlrScreencopyManagerV1::interface(), 3, 0);
    }
    if state.locks != Locks::Never {
        add(ZwlrLayerShellV1::interface(), 4, 0);
    }
    if state.locks != Locks::Never && copies {
        add(ExtOutputImageCaptureSourceManagerV1::interface(), 1, 0);
        add(ExtImageCopyCaptureManagerV1::interface(), 1, 0);
    }
    if state.flips != Flips::NotOffered {
        add(WpPresentation::interface(), 1, 0);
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
            let due = state.due.iter().map(|(at, _)| *at).min();
            let wait = due.map(|at| at.saturating_duration_since(Instant::now()));
            let wait = wait.and_then(|wait| Timespec::try_from(wait).ok());
            let _ = rustix::event::poll(&mut polls, wait.as_ref());
            if polls[1].revents().contains(PollFlags::HUP) {
                return;
            }
        }
        let _ = std::io::Read::read(&mut &*woken, &mut [0; 64]);
        for order in orders.try_iter() {
            match order {
                Order::Key(key) => state.press(&backend.handle(), key),
                Order::Copies(copies) => state.copies = copies,
                Order::Flips(flips) => {
                    state.flips = flips;
                    state.flip(&backend.handle());
                }
            }
        }
        let _ = backend.dispatch_all_clients(&mut state);
        state.draw(&backend.handle());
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
        let mut bound = state.bound.lock().expect("the stub");
        bound.push(id.interface().name);
        drop(bound);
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

/// They belong to one, and what is made with them does too.
const OF_OUTPUT: [&str; 2] = ["wl_output", "ext_image_capture_source_v1"];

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
            Argument::Object(id) if OF_OUTPUT.contains(&id.interface().name) => {
                let data = handle.get_object_data::<State>(id.clone()).ok()?;
                Some(data.downcast_ref::<Self>()?.0)
            }
            _ => None,
        });
        let output = output.unwrap_or(self.0);
        let data = new.is_some().then(|| Arc::new(Self(output)) as _);
        state.request(handle, message, new, output);
        data
    }

    fn destroyed(self: Arc<Self>, _: &Handle, state: &mut State, _: ClientId, id: ObjectId) {
        state.surfaces.remove(&id);
        state.pools.remove(&id);
        state.buffers.remove(&id);
        state.attached.remove(&id);
        state.multipliers.remove(&id);
        state.due.retain(|(_, callback)| *callback != id);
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
        let sender = message.sender_id.clone();
        let int = |argument: Option<&Argument<ObjectId, OwnedFd>>| match argument {
            Some(Argument::Int(value)) => u64::try_from(*value).unwrap_or(0),
            _ => 0,
        };
        match (sender.interface().name, message.opcode, new) {
            ("ext_session_lock_manager_v1", 1, Some(lock)) if self.locks != Locks::Never => {
                self.lock = Some(lock);
                if self.locks == Locks::AsAsked {
                    self.say_locked(handle);
                }
            }
            ("wp_alpha_modifier_v1", 1, Some(modifier)) => {
                if let Some(Argument::Object(surface)) = message.args.get(1) {
                    self.multipliers
                        .insert(modifier, (surface.clone(), u32::MAX));
                }
            }
            ("wp_alpha_modifier_surface_v1", 1, _) => {
                if let (Some((_, multiplier)), Some(Argument::Uint(new))) =
                    (self.multipliers.get_mut(&sender), message.args.first())
                {
                    *multiplier = *new;
                }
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
                    surface.over = Some(output);
                }
            }
            ("ext_session_lock_manager_v1", 1, _) => {
                // Not even by mistake
                let _ = writeln!(std::io::stderr(), "the benchmark may not lock a screen");
                std::process::abort();
            }
            ("wp_presentation", 1, Some(question)) => self.ask(message.args.first(), question),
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
            (_, _, new) => self.capture(handle, &message, new, output),
        }
    }

    fn say_locked(&mut self, handle: &Handle) {
        if let Some(lock) = self.lock.as_ref().filter(|_| !self.said_locked) {
            send(handle, lock, 0, vec![]);
            self.said_locked = true;
        }
    }

    /// Pictures of the desktop, for the lock screen to fade from.
    fn capture(
        &mut self,
        handle: &Handle,
        message: &Message<ObjectId, OwnedFd>,
        new: Option<ObjectId>,
        output: usize,
    ) {
        let sender = message.sender_id.clone();
        match (sender.interface().name, message.opcode, new) {
            ("ext_image_copy_capture_manager_v1", 0, Some(session)) => {
                self.constraints(handle, &session, output);
            }
            ("ext_image_copy_capture_frame_v1", 1, _) => {
                if let Some(Argument::Object(buffer)) = message.args.first() {
                    self.attached.insert(sender, buffer.clone());
                }
            }
            ("ext_image_copy_capture_frame_v1", 3, _) => {
                // On the GPU it stays empty: drawing it is up to the compositor, and takes the lock screen no time
                let buffer = self.attached.get(&sender);
                let on_gpu = buffer.is_some_and(|buffer| !self.buffers.contains_key(buffer));
                match self.copies {
                    Copies::Good => {}
                    Copies::FailOnGpu if !on_gpu => {}
                    Copies::Never | Copies::NotOffered => return,
                    Copies::FailOnGpu | Copies::Fail => {
                        send(handle, &sender, 4, vec![Argument::Uint(0)]);
                        return;
                    }
                }
                if let Some(buffer) = buffer {
                    self.fill(buffer);
                }
                let at = self.next_frame(output);
                self.due.push((at, sender));
            }
            ("zwp_linux_buffer_params_v1", 2, _) => {
                let made = handle.get_client(sender.clone()).and_then(|client| {
                    let (buffer, data) = (WlBuffer::interface(), Arc::new(Object(output)));
                    handle.create_object::<Self>(client, buffer, 1, data)
                });
                if let Ok(buffer) = made {
                    send(handle, &sender, 0, vec![Argument::NewId(buffer)]);
                }
            }
            _ => {}
        }
    }

    /// Which memory it can put a picture of the desktop into.
    fn constraints(&self, handle: &Handle, session: &ObjectId, output: usize) {
        let (width, height) = self.outputs[output].size;
        let size = [width, height].map(Argument::Uint);
        send(handle, session, 0, size.to_vec());
        send(handle, session, 1, vec![Argument::Uint(1)]);
        if let Some(gpu) = self.gpu {
            send(handle, session, 2, vec![bytes(&gpu.to_ne_bytes())]);
            let modifiers = MODIFIERS.map(u64::to_ne_bytes).concat();
            for format in FORMATS {
                let format = vec![Argument::Uint(format), bytes(&modifiers)];
                send(handle, session, 3, format);
            }
        }
        send(handle, session, 4, vec![]);
    }

    /// Says so to who wants to hear of a frame, if it is time for one.
    fn draw(&mut self, handle: &Handle) {
        let now = Instant::now();
        let time = self.started.elapsed().as_millis() as u32;
        for (_, waiting) in self.due.extract_if(.., |(at, _)| *at <= now) {
            if waiting.interface().name == "wl_callback" {
                send(handle, &waiting, 0, vec![Argument::Uint(time)]);
            } else {
                send(handle, &waiting, 0, vec![Argument::Uint(0)]);
                send(handle, &waiting, 3, vec![]);
            }
        }
    }

    /// Somebody wants to know whether the next picture of the surface gets to the display.
    fn ask(&mut self, surface: Option<&Argument<ObjectId, OwnedFd>>, question: ObjectId) {
        if let Some(Argument::Object(surface)) = surface
            && let Some(surface) = self.surfaces.get_mut(surface)
        {
            surface.questions.push(question);
        }
    }

    /// Says whether the pictures are on the displays, to who asked.
    fn flip(&mut self, handle: &Handle) {
        let answer = match self.flips {
            Flips::NotOffered | Flips::Held => return,
            Flips::Good => (1, vec![Argument::Uint(0); 7]),
            Flips::Discarded => (2, vec![]),
        };
        for question in self.held.drain(..) {
            send(handle, &question, answer.0, answer.1.clone());
        }
    }

    /// When the output draws next: at once if it had nothing to do, else once the display shows what it drew last.
    fn next_frame(&mut self, output: usize) -> Instant {
        let now = Instant::now();
        let next = self.drawn[output].map_or(now, |drawn| {
            let refreshes = (drawn - self.started).as_nanos() / FRAME.as_nanos() + 1;
            let shown = self.started + FRAME * refreshes as u32;
            if drawn > now { drawn } else { now.max(shown) }
        });
        self.drawn[output] = Some(next);
        next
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
                    let mut multipliers = self.multipliers.values();
                    surface.covers = multipliers.all(|(of, x)| of != id || *x == u32::MAX);
                    let _ = self.committed.send(Commit {
                        at: Instant::now(),
                        locks: surface.locks,
                        covers: surface.covers,
                        locked: self.said_locked,
                    });
                    // It is on the screen, and the one before isn't any more
                    let before = surface.shown.replace(next.clone());
                    if let Some(before) = before.filter(|before| *before != next) {
                        send(handle, &before, 0, vec![]);
                    }
                }
                let callbacks = std::mem::take(&mut surface.callbacks);
                self.held.append(&mut surface.questions);
                let (over, layer, locks) = (surface.over, surface.layer.take(), surface.locks);
                let covering = self.surfaces.values().filter(|s| s.locks && s.covers);
                if locks && covering.count() == self.outputs.len() {
                    self.say_locked(handle);
                }
                let at = over.map_or_else(Instant::now, |output| self.next_frame(output));
                self.due
                    .extend(callbacks.into_iter().map(|callback| (at, callback)));
                if let Some((role, output)) = layer {
                    self.configure(handle, &role, output);
                }
                self.flip(handle);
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
        let (Some(picture), Some(file)) = (self.buffers.get(buffer), self.pools.get(buffer)) else {
            return;
        };
        let desktop = desktop(picture.length);
        let part = &desktop[..picture.length];
        file.write_all_at(part, picture.offset)
            .expect("the memory of the picture");
    }
}

/// A picture of a desktop, at least that many bytes. Made once.
fn desktop(length: usize) -> MutexGuard<'static, Vec<u8>> {
    static DESKTOP: Mutex<Vec<u8>> = Mutex::new(Vec::new());
    let mut desktop = DESKTOP.lock().expect("the desktop");
    let mut random = 1_u32;
    while desktop.len() < length {
        random = random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let place = (desktop.len() >> 12) as u8;
        desktop.extend([place, place ^ (random >> 27) as u8, 90, 255]);
    }
    desktop
}
