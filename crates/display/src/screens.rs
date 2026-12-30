//! The displays, straight on the kernel's drivers: a card has connectors, and what is plugged in there gets a picture of
//! its own.

use std::fs::File;
use std::io;
use std::os::fd::{AsFd, BorrowedFd};
use std::rc::Rc;

use crate::monitor;
use drm::buffer::{Buffer as _, DrmFourcc, DrmModifier, PlanarBuffer};
use drm::control::{
    Device as _, Event, FbCmd2Flags, Mode, ModeTypeFlags, PageFlipFlags, connector, crtc,
    dumbbuffer::DumbBuffer, framebuffer, plane, property,
};
use greetlock_os::mailbox::{Inbox, Mailbox};
use greetlock_render::Op;
use greetlock_render::cpu::{Painter, Target};
use greetlock_scene::config::{General, Sizes};
use greetlock_scene::manifest::Display;
use greetlock_scene::physical;
use greetlock_scene::scene::{OutputName, Size};

use crate::devices::Open;

/// The drivers that only draw on what the firmware has set up. They make up a size for the display.
const FIRMWARE: [&str; 4] = ["simpledrm", "efidrm", "vesadrm", "ofdrm"];

/// The same ones, by the names that the kernel's devices have for them.
const FIRMWARE_DEVICES: [&str; 4] = [
    "simple-framebuffer",
    "efi-framebuffer",
    "vesa-framebuffer",
    "of-display",
];

struct Device(File);

impl AsFd for Device {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}

impl drm::Device for Device {}
impl drm::control::Device for Device {}

impl Device {
    /// Takes away what others have left in front of the picture of a display, such as the pointer of the session that was
    /// on it before.
    fn clear(&self, crtc: crtc::Handle) {
        // Errors: there is none. The newer way needs more than this driver may have
        #[allow(deprecated)]
        let _ = self.set_cursor(crtc, None::<&DumbBuffer>);
        for plane in self.plane_handles().unwrap_or_default() {
            let on_it = |plane: &plane::Info| plane.crtc() == Some(crtc);
            if self.get_plane(plane).is_ok_and(|plane| on_it(&plane))
                && let Err(error) = self.set_plane(plane, crtc, None, 0, (0, 0, 0, 0), (0, 0, 0, 0))
            {
                tracing::warn!("something may be left in front of the picture: {error}");
            }
        }
    }
}

/// Something to draw on, one of the two of a display.
struct Buffer {
    memory: DumbBuffer,
    framebuffer: framebuffer::Handle,
    /// What it was painted with, nothing if that isn't known any more
    ops: Option<Vec<Op>>,
}

/// Which side of the panel is up in the machine, `panel orientation` of the driver.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Up {
    Top,
    Bottom,
    Left,
    Right,
}

/// For a panel that isn't the right way up: the picture as it is looked at.
struct Turned {
    up: Up,
    picture: Vec<u8>,
    ops: Option<Vec<Op>>,
}

/// What `T` is for each display is up to who draws.
pub struct Screen<T> {
    pub name: OutputName,
    /// As it is looked at
    pub size: Size,
    pub content: T,
    /// Whether it has to be drawn again
    pub stale: bool,
    connector: connector::Handle,
    crtc: crtc::Handle,
    mode: Mode,
    /// The first one is on the screen
    buffers: [Buffer; 2],
    /// The mode is set with the first picture
    lit: bool,
    /// Until the kernel says that the last picture is on the screen
    flipping: bool,
    turned: Option<Turned>,
    /// Framebuffers of buffers that somebody else draws into, by their handles
    foreign: Vec<(u32, framebuffer::Handle)>,
}

impl<T> Screen<T> {
    pub fn is_ready(&self) -> bool {
        self.stale && !self.flipping
    }

    /// The panel is mounted on its side, so pictures are turned by the CPU.
    pub fn is_turned(&self) -> bool {
        self.turned.is_some()
    }

    /// The last picture that was drawn is the one on the screen.
    pub fn is_shown(&self) -> bool {
        self.lit && !self.flipping
    }
}

pub struct Card<T> {
    /// Below `/dev`
    name: String,
    device: Device,
    firmware: bool,
    /// Some of what can be plugged in wasn't there yet
    early: bool,
    pub screens: Vec<Screen<T>>,
}

pub struct Cards<T> {
    devices: Rc<dyn Open>,
    scales: Scales,
    pub cards: Vec<Card<T>>,
    /// Leaves alone what the firmware has set up, as if there were no display
    pub skip_firmware: bool,
    /// The names of the cards whose displays were asked, see `ask`
    asked: (Mailbox<String>, Inbox<String>),
}

/// How large things are on each display.
#[derive(Debug, Default)]
pub struct Scales {
    pub config: General,
    /// For the firmware's picture
    pub known: Vec<Display>,
}

impl Scales {
    fn of(
        &self,
        output: &OutputName,
        pixels: (u32, u32),
        size: Option<(u32, u32)>,
        firmware: bool,
    ) -> f32 {
        // Only a letter that would otherwise be tiny is a reason to guess
        let guess = if pixels.0.min(pixels.1) > 1440 {
            2.0
        } else {
            1.0
        };
        if firmware && self.config.sizes == Sizes::Physical {
            let mut known = self.known.iter().filter(|display| display.pixels == pixels);
            let first = known.next().map(|display| display.scale);
            // It could be any of them
            let sure = first.filter(|scale| known.all(|other| (other.scale - scale).abs() < 0.01));
            return physical::configured(&self.config, output)
                .or(sure)
                .unwrap_or(guess * self.config.zoom());
        }
        physical::choose(&self.config, output, pixels, size, guess)
    }
}

/// A display as its driver knows it.
#[derive(Debug, Clone)]
pub struct Plugged {
    pub name: OutputName,
    pub pixels: (u32, u32),
    /// The same as it is looked at
    pub screen: (u32, u32),
    pub scale: f32,
    /// It says how large it is, or the config says the scale. Otherwise that is a guess
    pub sure: bool,
}

impl Plugged {
    /// For `Scales` when there is only the firmware's picture.
    #[must_use]
    pub fn known(all: &[Self]) -> Vec<Display> {
        let sure = all.iter().filter(|display| display.sure);
        sure.map(|display| Display {
            pixels: display.pixels,
            scale: display.scale,
        })
        .collect()
    }
}

/// The displays that are plugged in.
pub fn plugged(devices: &dyn Open, config: &General) -> Vec<Plugged> {
    let mut found = Vec::new();
    for name in devices.list("dri") {
        if !name.starts_with("dri/card") {
            continue;
        }
        let Ok(device) = devices.open(&name).map(Device) else {
            continue;
        };
        let Ok(resources) = device.resource_handles() else {
            continue;
        };
        if is_firmware(&device) {
            continue;
        }
        for connector in resources.connectors() {
            // What the driver knows already, without asking the display again
            let Ok(info) = device.get_connector(*connector, false) else {
                continue;
            };
            let Some(mode) = marked(&info, ModeTypeFlags::USERDEF)
                .or_else(|| marked(&info, ModeTypeFlags::PREFERRED))
                .or_else(|| info.modes().first().copied())
            else {
                continue;
            };
            let pixels = (mode.size().0.into(), mode.size().1.into());
            if info.state() != connector::State::Connected {
                continue;
            }
            let output = named(&info);
            let turned = matches!(up(&device, *connector), Up::Left | Up::Right);
            let scales = Scales {
                config: config.clone(),
                known: Vec::new(),
            };
            found.push(Plugged {
                scale: scales.of(&output, pixels, info.size(), false),
                sure: physical::is_known(config, &output, pixels, info.size()),
                name: output,
                pixels,
                screen: if turned { (pixels.1, pixels.0) } else { pixels },
            });
        }
    }
    found
}

fn up(device: &Device, connector: connector::Handle) -> Up {
    let Ok(properties) = device.get_properties(connector) else {
        return Up::Top;
    };
    for (handle, value) in properties {
        let Ok(info) = device.get_property(handle) else {
            continue;
        };
        if info.name().to_bytes() != b"panel orientation" {
            continue;
        }
        if let property::Value::Enum(Some(value)) = info.value_type().convert_value(value) {
            return match value.name().to_bytes() {
                b"Upside Down" => Up::Bottom,
                b"Left Side Up" => Up::Left,
                b"Right Side Up" => Up::Right,
                _ => Up::Top,
            };
        }
    }
    Up::Top
}

fn named(info: &connector::Info) -> OutputName {
    let name = info.to_string();
    OutputName {
        monitor: monitor::name(&name, ""),
        description: String::new(),
        name,
    }
}

/// The first mode of a display with this mark.
fn marked(info: &connector::Info, mark: ModeTypeFlags) -> Option<Mode> {
    let mut modes = info.modes().iter();
    modes.find(|mode| mode.mode_type().contains(mark)).copied()
}

fn is_firmware(device: &Device) -> bool {
    let driver = drm::Device::get_driver(device);
    driver.is_ok_and(|driver| FIRMWARE.iter().any(|name| driver.name() == *name))
}

impl<T> Cards<T> {
    pub fn new(devices: Rc<dyn Open>, scales: Scales) -> io::Result<Self> {
        Ok(Self {
            devices,
            scales,
            cards: Vec::new(),
            skip_firmware: false,
            asked: Mailbox::new()?,
        })
    }

    /// Something was plugged in or out. What can be plugged in there has to say what it is, which may take a tenth of a
    /// second for each: that happens on another thread. `answered` has the name of the card afterwards.
    pub fn ask(&self, name: &str) {
        let (answered, _) = &self.asked;
        let known = self.cards.iter().find(|card| card.name == name);
        let device = known.and_then(|card| card.device.0.try_clone().ok());
        let (answered, name) = (answered.clone(), name.to_owned());
        // One that is new is asked when it is opened
        let Some(device) = device.map(Device) else {
            return answered.send(name);
        };
        std::thread::spawn(move || {
            // The kernel remembers what they say
            for connector in device
                .resource_handles()
                .iter()
                .flat_map(drm::control::ResourceHandles::connectors)
            {
                let _ = device.get_connector(*connector, true);
            }
            answered.send(name);
        });
    }

    /// Readable when there is an answer.
    #[must_use]
    pub fn answers(&self) -> BorrowedFd<'_> {
        self.asked.1.fd()
    }

    /// Looks at the displays of the cards that were asked, unless somebody else draws: then everything is looked at again
    /// later. Returns whether there were any.
    pub fn answered(&mut self, active: bool, content: &mut impl FnMut(&OutputName) -> T) -> bool {
        let mut any = false;
        while let Some(name) = self.asked.1.next() {
            if active {
                any = true;
                self.look_at(&name, false, content);
            }
        }
        any
    }

    /// Whether a card came with displays that can't be used yet. The kernel says that a card is there before it has set up
    /// what can be plugged in, and doesn't always say when it has.
    #[must_use]
    pub fn are_early(&self) -> bool {
        self.cards.iter().any(|card| card.early)
    }

    /// Opens all that aren't yet, and looks again at what is plugged into the others.
    pub fn find(&mut self, content: &mut impl FnMut(&OutputName) -> T) {
        for name in self.devices.list("dri") {
            self.look(&name, content);
        }
    }

    /// A card that is new, or where something was plugged in or out.
    fn look(&mut self, name: &str, content: &mut impl FnMut(&OutputName) -> T) {
        self.look_at(name, true, content);
    }

    /// `ask` the displays, or go by what they have said.
    fn look_at(&mut self, name: &str, ask: bool, content: &mut impl FnMut(&OutputName) -> T) {
        if !name.starts_with("dri/card") {
            return;
        }
        let ask = ask || !self.cards.iter().any(|card| card.name == name);
        if !self.cards.iter().any(|card| card.name == name) {
            // Not even opened: the kernel clears the display when the last one closes it
            let driver = self.skip_firmware.then(|| self.devices.driver(name));
            if let Some(driver) = driver.flatten()
                && FIRMWARE_DEVICES.contains(&driver.as_str())
            {
                return;
            }
            match Card::open(&*self.devices, name) {
                Ok(card) if card.firmware && self.skip_firmware => return,
                Ok(card) => self.cards.push(card),
                Err(error) => return tracing::warn!("can't open {name}: {error}"),
            }
        }
        for card in self.cards.iter_mut().filter(|card| card.name == name) {
            if let Err(error) = card.look(&self.scales, ask, content) {
                tracing::warn!("can't see what is plugged into {name}: {error}");
            }
        }
    }

    pub fn remove(&mut self, name: &str) {
        self.cards.retain(|card| card.name != name);
    }

    pub fn fds(&self) -> impl Iterator<Item = BorrowedFd<'_>> {
        self.cards.iter().map(|card| card.device.as_fd())
    }

    /// Lets somebody else draw. The pictures stay as long as the cards are open.
    pub fn deactivate(&mut self) {
        for card in &mut self.cards {
            if let Err(error) = drm::Device::release_master_lock(&card.device) {
                tracing::warn!("can't let go of {}: {error}", card.name);
            }
        }
    }

    /// Draws again after somebody else did.
    pub fn activate(&mut self) {
        for card in &mut self.cards {
            if !self.devices.decides()
                && let Err(error) = drm::Device::acquire_master_lock(&card.device)
            {
                tracing::warn!("can't get {} back: {error}", card.name);
            }
            for screen in &mut card.screens {
                (screen.stale, screen.lit, screen.flipping) = (true, false, false);
            }
        }
    }

    /// Until the next picture, which turns each of them on again.
    pub fn turn_off(&mut self) {
        for card in &mut self.cards {
            for screen in card.screens.iter_mut().filter(|screen| screen.lit) {
                if let Err(error) = card.device.set_crtc(screen.crtc, None, (0, 0), &[], None) {
                    tracing::warn!("can't turn {} off: {error}", screen.name.name);
                }
                (screen.stale, screen.lit, screen.flipping) = (true, false, false);
            }
        }
    }

    /// The pictures stay even when the cards are closed, until somebody draws.
    pub fn leave_pictures(&mut self) {
        for card in &self.cards {
            for screen in card.screens.iter().filter(|screen| screen.lit) {
                let [shown, _] = &screen.buffers;
                let framebuffer = u32::from(shown.framebuffer);
                if let Err(error) = greetlock_os::screen::leave_on_screen(&card.device, framebuffer)
                {
                    tracing::warn!("{} goes dark: {error}", screen.name.name);
                }
            }
        }
    }

    pub fn screens(&mut self) -> impl Iterator<Item = &mut Screen<T>> {
        self.cards.iter_mut().flat_map(|card| &mut card.screens)
    }
}

impl<T> Card<T> {
    /// Below `/dev`
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    #[must_use]
    pub fn fd(&self) -> BorrowedFd<'_> {
        self.device.as_fd()
    }

    fn open(devices: &dyn Open, name: &str) -> io::Result<Self> {
        let device = Device(devices.open(name)?);
        // Whoever opens a card first is its master anyway
        if !devices.decides()
            && let Err(error) = drm::Device::acquire_master_lock(&device)
        {
            tracing::warn!("somebody else draws on {name}: {error}");
        }
        Ok(Self {
            name: name.into(),
            firmware: is_firmware(&device),
            device,
            screens: Vec::new(),
            early: false,
        })
    }

    fn look(
        &mut self,
        scales: &Scales,
        ask: bool,
        content: &mut impl FnMut(&OutputName) -> T,
    ) -> io::Result<()> {
        let resources = self.device.resource_handles()?;
        let mut plugged = Vec::new();
        self.early = false;
        for handle in resources.connectors() {
            let info = match self.device.get_connector(*handle, ask) {
                Ok(info) => info,
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    self.early = true;
                    continue;
                }
                Err(error) => {
                    tracing::warn!("{}: {error}", self.name);
                    continue;
                }
            };
            if info.state() == connector::State::Connected && !info.modes().is_empty() {
                plugged.push(info);
            }
        }
        // First those that are gone, others may need their place
        let device = &self.device;
        self.screens.retain_mut(|screen| {
            let still = plugged.iter().any(|info| {
                info.handle() == screen.connector && info.modes().contains(&screen.mode)
            });
            if !still {
                tracing::info!("{} is gone", screen.name.name);
                let _ = device.set_crtc(screen.crtc, None, (0, 0), &[], None);
                for buffer in &screen.buffers {
                    buffer.free(device);
                }
            }
            still
        });
        for info in plugged {
            if self.screens.iter().any(|s| s.connector == info.handle()) {
                continue;
            }
            match self.screen(&resources, &info, scales, content) {
                Ok(screen) => {
                    let Size {
                        width,
                        height,
                        scale,
                    } = screen.size;
                    tracing::info!("{} is {width}x{height}, scale {scale}", screen.name.name);
                    self.screens.push(screen);
                }
                Err(error) => tracing::warn!("{} {info}: {error}", self.name),
            }
        }
        Ok(())
    }

    fn screen(
        &self,
        resources: &drm::control::ResourceHandles,
        info: &connector::Info,
        scales: &Scales,
        content: &mut impl FnMut(&OutputName) -> T,
    ) -> io::Result<Screen<T>> {
        let free = |crtc: &crtc::Handle| self.screens.iter().all(|s| s.crtc != *crtc);
        // The one that the firmware or the driver has it on, so that the picture only changes and doesn't go dark
        let current = info
            .current_encoder()
            .and_then(|encoder| self.device.get_encoder(encoder).ok()?.crtc())
            .filter(free);
        let mode = current
            .and_then(|crtc| self.device.get_crtc(crtc).ok()?.mode())
            .filter(|mode| info.modes().contains(mode));
        let possible = || {
            let encoders = info.encoders().iter();
            let encoders = encoders.filter_map(|encoder| self.device.get_encoder(*encoder).ok());
            encoders
                .flat_map(|encoder| resources.filter_crtcs(encoder.possible_crtcs()))
                .find(free)
        };
        let crtc = current
            .or_else(possible)
            .ok_or_else(|| io::Error::other("the card can't light any more displays"))?;
        // The one of `video=` on the kernel's command line comes first: the compositor behind this is likely to set it, and
        // a change of the mode on the way there blanks the display
        let mode = marked(info, ModeTypeFlags::USERDEF)
            .or(mode)
            .or_else(|| marked(info, ModeTypeFlags::PREFERRED))
            .or_else(|| info.modes().first().copied())
            .ok_or_else(|| io::Error::other("it has no modes"))?;

        let up = up(&self.device, info.handle());
        let (width, height) = mode.size();
        let first = Buffer::new(&self.device, width.into(), height.into())?;
        let second = Buffer::new(&self.device, width.into(), height.into())
            .inspect_err(|_| first.free(&self.device))?;
        let name = named(info);
        let on_its_side = matches!(up, Up::Left | Up::Right);
        let (across, down) = if on_its_side {
            (height, width)
        } else {
            (width, height)
        };
        let pixels = (width.into(), height.into());
        let scale = scales.of(&name, pixels, info.size(), self.firmware);
        Ok(Screen {
            content: content(&name),
            name,
            turned: (up != Up::Top).then(|| Turned {
                up,
                picture: vec![0; usize::from(width) * usize::from(height) * 4],
                ops: None,
            }),
            size: Size {
                width: across.into(),
                height: down.into(),
                scale,
            },
            stale: true,
            connector: info.handle(),
            crtc,
            mode,
            buffers: [first, second],
            lit: false,
            flipping: false,
            foreign: Vec::new(),
        })
    }

    /// Puts a picture on a display.
    pub fn show(&mut self, index: usize, ops: Vec<Op>, painter: &mut Painter) -> io::Result<()> {
        let device = &self.device;
        let Some(screen) = self.screens.get_mut(index) else {
            return Ok(());
        };
        screen.stale = false;
        let [_, next] = &mut screen.buffers;
        let pitch = next.memory.pitch() as usize;
        let (width, height) = (screen.size.width as usize, screen.size.height as usize);
        // If this fails in between nobody knows what is in there
        let before = next.ops.take();
        {
            let mut memory = device.map_dumb_buffer(&mut next.memory)?;
            if let Some(turned) = &mut screen.turned {
                let mut target = Target {
                    data: &mut turned.picture,
                    width,
                    height,
                    pitch: width * 4,
                };
                paint(painter, &mut target, turned.ops.as_deref(), &ops);
                turn(turned.up, &turned.picture, width, &mut memory, pitch);
                turned.ops = Some(ops);
            } else {
                let mut target = Target {
                    data: &mut memory,
                    width,
                    height,
                    pitch,
                };
                paint(painter, &mut target, before.as_deref(), &ops);
                next.ops = Some(ops);
            }
        }
        let framebuffer = next.framebuffer;
        let flipped = screen.lit
            && device
                .page_flip(screen.crtc, framebuffer, PageFlipFlags::EVENT, None)
                .is_ok();
        if flipped {
            screen.flipping = true;
        } else {
            device.clear(screen.crtc);
            let (connectors, mode) = ([screen.connector], Some(screen.mode));
            device.set_crtc(screen.crtc, Some(framebuffer), (0, 0), &connectors, mode)?;
            screen.lit = true;
        }
        screen.buffers.swap(0, 1);
        Ok(())
    }

    /// Puts a picture on a display that the GPU drew: an `XRGB8888` buffer of this card, of the display's size.
    pub fn present(&mut self, index: usize, picture: &Picture) -> io::Result<()> {
        let device = &self.device;
        let Some(screen) = self.screens.get_mut(index) else {
            return Ok(());
        };
        screen.stale = false;
        let handle = picture.handles[0];
        let known = screen.foreign.iter().find(|(known, _)| *known == handle);
        let framebuffer = if let Some((_, framebuffer)) = known {
            *framebuffer
        } else {
            let size = screen.mode.size();
            let buffer = Foreign {
                size: (size.0.into(), size.1.into()),
                picture: *picture,
            };
            // Cards that don't take how the pixels lie have to find out themselves
            let framebuffer = picture
                .modifier
                .and_then(|_| {
                    device
                        .add_planar_framebuffer(&buffer, FbCmd2Flags::MODIFIERS)
                        .ok()
                })
                .map_or_else(|| device.add_framebuffer(&buffer, 24, 32), Ok)?;
            screen.foreign.push((handle, framebuffer));
            framebuffer
        };
        let flipped = screen.lit
            && device
                .page_flip(screen.crtc, framebuffer, PageFlipFlags::EVENT, None)
                .is_ok();
        if flipped {
            screen.flipping = true;
        } else {
            let (connectors, mode) = ([screen.connector], Some(screen.mode));
            device.set_crtc(screen.crtc, Some(framebuffer), (0, 0), &connectors, mode)?;
            screen.lit = true;
        }
        Ok(())
    }

    /// Takes the news of which pictures are on the screen.
    pub fn read(&mut self) {
        while let Ok(events) = self.device.receive_events() {
            for event in events {
                let Event::PageFlip(flip) = event else {
                    continue;
                };
                for screen in self.screens.iter_mut().filter(|s| s.crtc == flip.crtc) {
                    screen.flipping = false;
                }
            }
        }
    }
}

/// A picture that somebody else drew: an `XRGB8888` buffer of the display's card, of the display's size.
#[derive(Clone, Copy)]
pub struct Picture {
    /// For each plane its buffer, the bytes of a line, and where it starts
    pub handles: [u32; 4],
    pub pitches: [u32; 4],
    pub offsets: [u32; 4],
    /// How the pixels lie in memory, if the driver says
    pub modifier: Option<u64>,
}

struct Foreign {
    size: (u32, u32),
    picture: Picture,
}

/// Zero is no buffer
fn buffer(handle: u32) -> Option<drm::buffer::Handle> {
    drm::control::from_u32(handle)
}

impl drm::buffer::Buffer for Foreign {
    fn size(&self) -> (u32, u32) {
        self.size
    }

    fn format(&self) -> DrmFourcc {
        DrmFourcc::Xrgb8888
    }

    fn pitch(&self) -> u32 {
        self.picture.pitches[0]
    }

    fn handle(&self) -> drm::buffer::Handle {
        // libgbm gives no picture without one
        buffer(self.picture.handles[0]).unwrap_or_else(|| unreachable!("a buffer 0"))
    }
}

impl PlanarBuffer for Foreign {
    fn size(&self) -> (u32, u32) {
        self.size
    }

    fn format(&self) -> DrmFourcc {
        DrmFourcc::Xrgb8888
    }

    fn modifier(&self) -> Option<DrmModifier> {
        self.picture.modifier.map(DrmModifier::from)
    }

    fn pitches(&self) -> [u32; 4] {
        self.picture.pitches
    }

    fn handles(&self) -> [Option<drm::buffer::Handle>; 4] {
        self.picture.handles.map(buffer)
    }

    fn offsets(&self) -> [u32; 4] {
        self.picture.offsets
    }
}

impl Buffer {
    fn new(device: &Device, width: u32, height: u32) -> io::Result<Self> {
        let memory = device.create_dumb_buffer((width, height), DrmFourcc::Xrgb8888, 32)?;
        match device.add_framebuffer(&memory, 24, 32) {
            Ok(framebuffer) => Ok(Self {
                memory,
                framebuffer,
                ops: None,
            }),
            Err(error) => {
                let _ = device.destroy_dumb_buffer(memory);
                Err(error)
            }
        }
    }

    fn free(&self, device: &Device) {
        let _ = device.destroy_framebuffer(self.framebuffer);
        let _ = device.destroy_dumb_buffer(self.memory);
    }
}

/// Draws where the target still has the picture of `before`, or all of it.
pub fn paint(painter: &mut Painter, target: &mut Target, before: Option<&[Op]>, ops: &[Op]) {
    match before {
        Some(before) => painter.redraw(target, before, ops),
        None => painter.draw(target, ops),
    }
}

/// Puts a picture, `width` pixels wide as it is looked at, on a panel whose lines are `pitch` bytes long.
fn turn(up: Up, picture: &[u8], width: usize, panel: &mut [u8], pitch: usize) {
    let picture = picture.as_chunks::<4>().0;
    let height = picture.len() / width.max(1);
    let (columns, rows) = match up {
        Up::Top | Up::Bottom => (width, height),
        Up::Left | Up::Right => (height, width),
    };
    for (y, line) in panel.chunks_mut(pitch).take(rows).enumerate() {
        let line = line.as_chunks_mut::<4>().0;
        for (x, pixel) in line.iter_mut().take(columns).enumerate() {
            // Where this place of the panel is for who looks at it
            let (x, y) = match up {
                Up::Top => (x, y),
                Up::Bottom => (width - 1 - x, height - 1 - y),
                Up::Left => (width - 1 - y, x),
                Up::Right => (y, height - 1 - x),
            };
            if let Some(from) = picture.get(y * width + x) {
                *pixel = *from;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turned_panels() {
        // As it is looked at: 1 2 3 above 4 5 6
        let picture: Vec<u8> = (1..=6).flat_map(|n| [n; 4]).collect();
        for (up, columns, expected) in [
            (Up::Top, 3, [1, 2, 3, 4, 5, 6]),
            (Up::Bottom, 3, [6, 5, 4, 3, 2, 1]),
            // The panel's left column is the upper line, from below
            (Up::Left, 2, [3, 6, 2, 5, 1, 4]),
            (Up::Right, 2, [4, 1, 5, 2, 6, 3]),
        ] {
            let pitch = columns * 4 + 8;
            let mut panel = vec![0; pitch * (6 / columns)];
            turn(up, &picture, 3, &mut panel, pitch);
            let lines = panel.chunks(pitch);
            let found: Vec<u8> = lines
                .flat_map(|line| line[..columns * 4].iter().step_by(4).copied())
                .collect();
            assert_eq!(found, expected, "{up:?}");
        }
    }

    #[test]
    fn scales() {
        let display = |pixels, scale| Display { pixels, scale };
        let scales = Scales {
            config: General {
                scale: [("DP-1".to_owned(), 3.0)].into(),
                ..General::default()
            },
            known: vec![
                display((2560, 1600), 1.64),
                display((1920, 1080), 0.7),
                display((1920, 1080), 1.2),
            ],
        };
        // What simpledrm makes up for 2560x1600
        let fake = Some((677, 423));
        for (output, pixels, size, firmware, expected) in [
            ("eDP-1", (2560, 1600), Some((312, 195)), false, 1.64),
            ("Unknown-1", (2560, 1600), fake, true, 1.64),
            ("DP-1", (2560, 1600), fake, false, 3.0),
            // Two that differ, one that was never there, and one that says nothing
            ("Unknown-1", (1920, 1080), fake, true, 1.0),
            ("Unknown-1", (3840, 2160), fake, true, 2.0),
            ("DP-2", (2560, 1440), None, false, 1.0),
        ] {
            let name = OutputName {
                name: output.into(),
                ..OutputName::default()
            };
            let found = scales.of(&name, pixels, size, firmware);
            assert!(
                (found - expected).abs() < 0.01,
                "{output} {pixels:?} {found}"
            );
        }
    }
}
