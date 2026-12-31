//! What is on the screen: the widgets of the config, turned into things to draw.
//!
//! There is a `Scene` for each output. What they have in common, such as the typed password's length and the texts, is
//! in `State`.
#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]

mod field;
mod motion;
mod people;

use std::cell::OnceCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use greetlock_os::LocalTime;
use greetlock_render::text::{self, Fonts, Style, Text};
use greetlock_render::{Bitmap, Colors, Op, Rect, Shader, ZOOMED_AROUND};
use zeroize::Zeroizing;

use self::field::InputView;
use self::motion::Tween;
use self::people::{Letters, Row};
use crate::config::{
    Action, Anchor, Animate, Background, Bar, Button, Color, Config, Gradient, Icon, Image, Label,
    Mode, Only, Place, SCREENSHOT, Shadow, Shape, Stage,
};
use crate::images::Images;
use crate::template::{self, Variables};
use crate::{config, physical};

pub use self::motion::{ease, progress};

/// What all outputs show.
#[derive(Debug, Clone)]
pub struct State {
    pub variables: Variables,
    /// What the commands of the labels printed, by the position of the label in the config
    pub commands: Vec<String>,
    pub field: Field,
    pub stage: Stage,
    pub people: Vec<Person>,
    /// One of them
    pub selected: usize,
    /// How far the boot is, from 0 to 1, if that is known
    pub progress: Option<f32>,
    pub time: LocalTime,
    pub motion: Motion,
}

/// For how long the backgrounds have been moving.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Motion {
    pub all: Duration,
    /// Without the time on the battery
    pub on_ac: Duration,
    pub on_battery: bool,
    /// From nothing, at rest, to `EASE`, at full speed
    speed: Duration,
}

/// How long they take to come to rest on the battery, and to get going again.
const EASE: Duration = Duration::from_millis(1500);

impl Motion {
    pub fn advance(&mut self, by: Duration) {
        self.advance_within(by, EASE);
    }

    /// As `advance`, taking `ease` to get going or to come to rest.
    pub fn advance_within(&mut self, by: Duration, ease: Duration) {
        self.all += by;
        let before = self.speed;
        self.speed = if self.on_battery {
            before.saturating_sub(by)
        } else {
            (before + by).min(ease)
        };
        let changing = before.abs_diff(self.speed);
        let way = (way(self.speed, ease) - way(before, ease)).abs();
        self.on_ac += ease.mul_f64(way);
        if !self.on_battery {
            self.on_ac += by.saturating_sub(changing);
        }
    }

    /// At full speed at once, where nothing at rest was seen before.
    pub fn set_off(&mut self) {
        if !self.on_battery {
            self.speed = EASE;
        }
    }

    /// Where a background is, and whether it goes on.
    fn of(&self, animate: Animate) -> (Duration, bool) {
        match animate {
            Animate::Ac => (self.on_ac, !self.on_battery || !self.speed.is_zero()),
            Animate::Always => (self.all, true),
            Animate::Never => (Duration::ZERO, false),
        }
    }
}

/// How far a background has come on its way from rest to full speed, as a part of the ease at full speed. Its speed follows
/// a smooth step, so that it sets off and arrives without a jerk.
fn way(speed: Duration, ease: Duration) -> f64 {
    let t = speed.div_duration_f64(ease);
    t * t * t * (1.0 - t / 2.0)
}

/// Who can log in.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Person {
    pub user: String,
    /// The full name
    pub name: String,
    /// Where a picture may be
    pub pictures: Vec<String>,
    /// Is logged in
    pub present: bool,
}

/// The password field.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Field {
    /// Nobody asks for anything
    pub hidden: bool,
    /// How many characters were typed
    pub typed: usize,
    /// What was typed, for somebody who wants to see it
    pub shown: Option<String>,
    /// How often a key changed what was typed
    pub strokes: usize,
    pub status: Status,
    /// How often it was the wrong one
    pub failures: usize,
    pub caps_lock: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Status {
    #[default]
    Ready,
    Checking,
    Failed,
    /// Another user is selected, whose session or login screen is somewhere else
    Switch,
}

/// What drawing needs besides the state.
pub struct Tools<'a> {
    pub fonts: &'a mut Fonts,
    pub images: &'a mut Images,
    /// The picture of the desktop of this output
    pub desktop: Option<&'a Rc<Bitmap>>,
    /// There is a GPU for them
    pub shaders: bool,
    pub now: Instant,
}

/// In physical pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Size {
    pub width: u32,
    pub height: u32,
    /// Pixels for each unit of the config's sizes, see `physical`
    pub scale: f32,
}

impl Size {
    fn rect(self) -> Rect {
        Rect::new(0.0, 0.0, self.width as f32, self.height as f32)
    }
}

/// What a click there does.
struct Click(Rect, Action);

pub struct Scene {
    config: Rc<Config>,
    /// By what is in front of what
    widgets: Vec<Widget>,
    clicks: Vec<Click>,
    pointer: Option<(f32, f32)>,
    animating: bool,
    /// The operation of each background that moves, and how long until it wants to be drawn again
    paces: Vec<(usize, Duration)>,
    /// When the cursor in the field comes or goes
    blink: Option<Instant>,
    /// How many operations the last frame took
    ops: usize,
    /// For the text of one widget after the other
    text: String,
}

enum Kind {
    Background(Backdrop),
    Shape,
    Image,
    Avatar(Letters),
    Users(Row),
    Button,
    Label(Cached),
    Bar,
    Input(Box<InputView>),
}

struct Widget {
    kind: Kind,
    /// The position in its list in the config
    index: usize,
    /// None before the first picture
    shown: Option<Tween<f32>>,
}

/// What a widget needs to draw itself.
struct Frame<'a, 'b> {
    config: &'a Config,
    state: &'a State,
    size: Size,
    pointer: Option<(f32, f32)>,
    text: &'a mut String,
    tools: &'a mut Tools<'b>,
    ops: &'a mut Vec<Op>,
}

impl Frame<'_, '_> {
    fn is_under_pointer(&self, rect: Rect) -> bool {
        self.pointer.is_some_and(|(x, y)| rect.contains(x, y))
    }
}

/// The names an output goes by.
#[derive(Debug, Clone, Default)]
pub struct OutputName {
    pub name: String,
    /// The compositor's
    pub description: String,
    /// Maker, model and serial number, as the display says them. Empty if it doesn't
    pub monitor: String,
}

impl OutputName {
    /// Whether this is a part of what the display says it is. The name of the output is only for one that says nothing,
    /// as any display can be plugged in there.
    #[must_use]
    pub fn is_monitor(&self, wanted: &str) -> bool {
        !wanted.is_empty()
            && if self.monitor.is_empty() {
                self.name == wanted
            } else {
                self.monitor.contains(wanted)
            }
    }

    fn is(&self, wanted: Option<&str>) -> bool {
        wanted.is_none_or(|w| {
            !w.is_empty()
                && (self.name == w || self.description.starts_with(w) || self.monitor.contains(w))
        })
    }
}

impl Scene {
    #[must_use]
    pub fn new(config: &Rc<Config>, mode: Mode, output: &OutputName) -> Self {
        let mut widgets = Vec::new();
        macro_rules! add {
            ($list:ident, $kind:expr) => {
                for (index, w) in config.$list.iter().enumerate() {
                    if output.is(w.output.as_deref()) && w.mode.includes(&mode) {
                        let widget = Widget {
                            kind: $kind,
                            index,
                            shown: None,
                        };
                        widgets.push((w.z, widget));
                    }
                }
            };
        }
        add!(
            background,
            Kind::Background(Backdrop {
                scene: config.general.scene,
                ..Backdrop::default()
            })
        );
        add!(shape, Kind::Shape);
        add!(image, Kind::Image);
        add!(avatar, Kind::Avatar(Letters::default()));
        add!(users, Kind::Users(Row::default()));
        add!(button, Kind::Button);
        add!(label, Kind::Label(Cached::default()));
        for (index, w) in config.bar.iter().enumerate() {
            if mode == Mode::Splash && output.is(w.output.as_deref()) {
                let widget = Widget {
                    kind: Kind::Bar,
                    index,
                    shown: None,
                };
                widgets.push((w.z, widget));
            }
        }
        add!(input, Kind::Input(Box::default()));
        // Keeps the order of the config for the same z
        widgets.sort_by_key(|(z, _)| *z);
        Self {
            config: config.clone(),
            widgets: widgets.into_iter().map(|(_, w)| w).collect(),
            clicks: Vec::new(),
            pointer: None,
            animating: false,
            paces: Vec::new(),
            blink: None,
            ops: 0,
            text: String::new(),
        }
    }

    /// Whether the next frame will differ from the last one even if the state stays the same.
    #[must_use]
    pub fn is_animating(&self) -> bool {
        self.animating
    }

    /// How long after the last frame the background wants the next one, if it moves. Not as urgent as `is_animating`.
    /// Those before the operation `covered` are hidden and don't count.
    #[must_use]
    pub fn pace(&self, covered: usize) -> Option<Duration> {
        let seen = self.paces.iter().filter(|(op, _)| *op >= covered);
        seen.map(|(_, pace)| *pace).min()
    }

    /// When the cursor in the field comes or goes next, if there is one.
    #[must_use]
    pub fn next_blink(&self) -> Option<Instant> {
        self.blink
    }

    /// What a click there does.
    #[must_use]
    pub fn action_at(&self, x: f32, y: f32) -> Option<Action> {
        self.click_at((x, y)).map(|(_, click)| click.1)
    }

    fn click_at(&self, (x, y): (f32, f32)) -> Option<(usize, &Click)> {
        let mut clicks = self.clicks.iter().enumerate().rev();
        clicks.find(|(_, click)| click.0.contains(x, y))
    }

    /// Where the pointer is now, if it is on this output. Returns whether something looks different because of that.
    pub fn point(&mut self, at: Option<(f32, f32)>) -> bool {
        let under = |scene: &Self| Some(scene.click_at(scene.pointer?)?.0);
        let before = under(self);
        self.pointer = at;
        under(self) != before
    }

    /// When a text with the time in it changes next.
    #[must_use]
    pub fn next_change(&self, time: &LocalTime) -> Option<Duration> {
        let labels = self.widgets.iter().filter_map(|w| match w.kind {
            Kind::Label(_) => self.config.label.get(w.index),
            _ => None,
        });
        labels
            .filter_map(|l| template::next_change(&l.text, time))
            .min()
    }

    /// Nothing of what the field showed stays in memory once other pictures are on the screen. What it still shows is
    /// drawn again.
    pub fn forget_shown(&mut self) {
        for widget in &mut self.widgets {
            if let Kind::Input(view) = &mut widget.kind {
                view.forget_text();
            }
        }
    }

    pub fn draw(&mut self, state: &State, size: Size, tools: &mut Tools) -> Vec<Op> {
        // Nothing of what is behind may show, whatever the config says
        let mut ops = Vec::with_capacity(self.ops + 4);
        ops.push(Op::fill(size.rect(), Color::new(0, 0, 0, 255)));
        self.clicks.clear();
        self.animating = false;
        self.paces.clear();
        self.blink = None;
        let mut frame = Frame {
            config: &self.config,
            state,
            size,
            pointer: self.pointer,
            text: &mut self.text,
            tools,
            ops: &mut ops,
        };
        for widget in &mut self.widgets {
            let wanted = widget.is_wanted(frame.config, state.stage);
            let target = if wanted { 1.0 } else { 0.0 };
            let shown = widget.shown.get_or_insert_with(|| Tween::new(target));
            let (opacity, moving) =
                shown.to(target, frame.config.animation.stages, frame.tools.now);
            self.animating |= moving;
            if opacity <= 0.0 {
                widget.hidden();
                continue;
            }
            let (ops, clicks) = (frame.ops.len(), self.clicks.len());
            self.animating |= widget.draw(&mut self.clicks, &mut frame);
            if let Kind::Background(backdrop) = &widget.kind {
                // The shader is the last of them
                let op = frame.ops.len() - 1;
                self.paces.extend(backdrop.pace.map(|pace| (op, pace)));
            }
            if let Kind::Input(view) = &widget.kind {
                self.blink = [self.blink, view.blink].into_iter().flatten().min();
            }
            if !wanted {
                self.clicks.truncate(clicks);
            }
            if opacity < 1.0 {
                for op in frame.ops.iter_mut().skip(ops) {
                    *op = op.clone().faded(opacity);
                }
            }
        }
        self.ops = ops.len();
        ops
    }
}

impl Widget {
    fn is_wanted(&self, config: &Config, stage: Stage) -> bool {
        let index = self.index;
        let when: Option<&Only<Stage>> = match self.kind {
            Kind::Background(_) | Kind::Bar => None,
            Kind::Shape => config.shape.get(index).map(|w| &w.when),
            Kind::Image => config.image.get(index).map(|w| &w.when),
            Kind::Avatar(_) => config.avatar.get(index).map(|w| &w.when),
            Kind::Users(_) => config.users.get(index).map(|w| &w.when),
            Kind::Button => config.button.get(index).map(|w| &w.when),
            Kind::Label(_) => config.label.get(index).map(|w| &w.when),
            Kind::Input(_) => config.input.get(index).map(|w| &w.when),
        };
        when.is_none_or(|when| when.includes(&stage))
    }

    /// What happens meanwhile isn't shown later.
    fn hidden(&mut self) {
        if let Kind::Input(view) = &mut self.kind {
            view.forget();
        }
    }

    /// Returns whether it is still moving.
    fn draw(&mut self, clicks: &mut Vec<Click>, frame: &mut Frame) -> bool {
        let (config, index) = (frame.config, self.index);
        let click = match &mut self.kind {
            Kind::Background(backdrop) => {
                if let Some(widget) = config.background.get(index) {
                    backdrop.draw(widget, frame);
                }
                None
            }
            Kind::Shape => config.shape.get(index).and_then(|w| shape(w, frame)),
            Kind::Image => config.image.get(index).and_then(|w| image(w, frame)),
            Kind::Avatar(letters) => {
                let widget = config.avatar.get(index);
                widget.and_then(|w| people::avatar(w, letters, frame))
            }
            Kind::Users(row) => {
                let widget = config.users.get(index);
                return widget.is_some_and(|w| row.draw(w, clicks, frame));
            }
            Kind::Button => config.button.get(index).and_then(|w| button(w, frame)),
            Kind::Label(cached) => {
                let widget = config.label.get(index);
                widget.and_then(|w| label(w, index, cached, frame))
            }
            Kind::Bar => {
                let (bar, done) = (config.bar.get(index), frame.state.progress);
                if let (Some(bar), Some(done)) = (bar, done) {
                    draw_bar(bar, done, frame.size, frame.ops);
                }
                None
            }
            Kind::Input(view) => {
                let widget = config.input.get(index);
                return widget.is_some_and(|w| view.draw(w, clicks, frame));
            }
        };
        clicks.extend(click);
        false
    }
}

fn place(at: Place, width: f32, height: f32, size: Size) -> Rect {
    let whole = size.rect();
    let (x, y) = (
        at.x.resolve(whole.width, size.scale),
        at.y.resolve(whole.height, size.scale),
    );
    let left = match at.anchor {
        Anchor::Left | Anchor::TopLeft | Anchor::BottomLeft => x,
        Anchor::Right | Anchor::TopRight | Anchor::BottomRight => whole.width - width - x,
        Anchor::Center | Anchor::Top | Anchor::Bottom => (whole.width - width) / 2.0 + x,
    };
    let top = match at.anchor {
        Anchor::Top | Anchor::TopLeft | Anchor::TopRight => y,
        Anchor::Bottom | Anchor::BottomLeft | Anchor::BottomRight => whole.height - height - y,
        Anchor::Center | Anchor::Left | Anchor::Right => (whole.height - height) / 2.0 + y,
    };
    Rect::new(left, top, width, height).round()
}

fn shadow_op(shadow: Shadow, rect: Rect, radius: f32, scale: f32) -> Op {
    Op::Shadow {
        rect: rect.moved(shadow.x * scale, shadow.y * scale),
        radius,
        color: shadow.color,
        size: shadow.size * scale,
    }
}

/// What is remembered about a background.
#[derive(Default)]
struct Backdrop {
    /// Those of the config, if there are several
    colors: OnceCell<Rc<Colors>>,
    /// None if it could not be read
    shader: OnceCell<Option<Rc<Shader>>>,
    /// The one in `[general]`
    scene: config::Scene,
    /// How long until it wants to be drawn again, if it moves
    pace: Option<Duration>,
}

impl Backdrop {
    fn draw(&mut self, widget: &Background, frame: &mut Frame) {
        self.pace = None;
        let all = frame.size.rect();
        let zoom = match widget.scene.unwrap_or(self.scene) {
            config::Scene::Whole => 1.0,
            config::Scene::Zoom => physical::zoomed((all.width, all.height), frame.size.scale),
        };
        let of = widget.shader.as_deref().filter(|_| widget.path.is_none());
        if let Some(shader) = of.filter(|_| !frame.tools.shaders) {
            let Size { width, height, .. } = frame.size;
            let around = (all.width * ZOOMED_AROUND.0, all.height * ZOOMED_AROUND.1);
            if let Some((bitmap, side)) = frame.tools.images.still(shader, (width, height)) {
                let (across, down) = bitmap.size();
                frame.ops.push(Op::Image {
                    bitmap,
                    rect: all
                        .cover_from(across, down, side.left())
                        .zoomed(zoom, around),
                    radius: 0.0,
                    opacity: 1.0,
                    clip: None,
                });
                return;
            }
        }
        if widget.has_still() && !widget.overlay {
            background(widget, &self.colors, frame);
        }
        if !frame.tools.shaders {
            return;
        }
        let read = || widget.shader().map(Rc::new);
        let Some(shader) = self.shader.get_or_init(read) else {
            return;
        };
        let (at, moving) = frame.state.motion.of(widget.animate);
        self.pace = moving.then(|| Duration::from_secs_f32(1.0 / widget.fps.clamp(1.0, 240.0)));
        frame.ops.push(Op::Shader {
            shader: shader.clone(),
            seconds: at.as_secs_f32(),
            resolution: widget.resolution.clamp(0.05, 1.0),
            zoom,
        });
    }
}

fn background(background: &Background, colors: &OnceCell<Rc<Colors>>, frame: &mut Frame) {
    let all = frame.size.rect();
    let bitmap = match background.path.as_deref() {
        Some(SCREENSHOT) => frame.tools.desktop.cloned(),
        Some(path) => frame.tools.images.get(path),
        None => None,
    };
    let plain = background.color.colors().len() < 2 && background.glow.is_empty();
    if bitmap.is_none() && !plain {
        let colors = colors.get_or_init(|| {
            Rc::new(Colors {
                gradient: background.color,
                glow: background.glow.clone(),
            })
        });
        return frame.ops.push(Op::Colors(colors.clone()));
    }
    frame.ops.push(Op::fill(all, background.color.first()));
    let Some(bitmap) = bitmap else { return };
    match background.blur {
        Some(blur) if blur.passes > 0 => frame.ops.push(Op::Blurred { bitmap, blur }),
        _ => {
            let (width, height) = bitmap.size();
            frame.ops.push(Op::Image {
                bitmap,
                rect: all.cover(width, height),
                radius: 0.0,
                opacity: 1.0,
                clip: None,
            });
        }
    }
}

fn draw_bar(bar: &Bar, done: f32, size: Size, ops: &mut Vec<Op>) {
    let (width, height) = (size.width as f32, size.height as f32);
    let (width, height) = (
        bar.width.resolve(width, size.scale),
        bar.height.resolve(height, size.scale),
    );
    let whole = place(bar.at, width, height, size);
    let radius = bar.radius.resolve(whole.width, whole.height, size.scale);
    // Never narrower than its round ends
    let done = (whole.width * done.clamp(0.0, 1.0)).max(radius * 2.0);
    for (width, color) in [(whole.width, bar.color), (done, bar.done_color)] {
        ops.push(Op::Box {
            rect: Rect::new(whole.x, whole.y, width, whole.height),
            radius,
            color,
            border: 0.0,
            border_color: Gradient::solid(color),
        });
    }
}

fn shape(shape: &Shape, frame: &mut Frame) -> Option<Click> {
    let (size, ops) = (frame.size, &mut *frame.ops);
    let (width, height) = (size.width as f32, size.height as f32);
    let (width, height) = (
        shape.width.resolve(width, size.scale),
        shape.height.resolve(height, size.scale),
    );
    let rect = place(shape.at, width, height, size);
    let radius = shape.radius.resolve(rect.width, rect.height, size.scale);
    if let Some(shadow) = shape.shadow {
        ops.push(shadow_op(shadow, rect, radius, size.scale));
    }
    if let Some(blur) = shape.blur
        && blur.passes > 0
    {
        ops.push(Op::Glass {
            rect,
            radius,
            blur,
            opacity: 1.0,
        });
    }
    ops.push(Op::Box {
        rect,
        radius,
        color: shape.color,
        border: shape.border * size.scale,
        border_color: shape.border_color,
    });
    shape.on_click.map(|action| Click(rect, action))
}

fn icon_op(icon: Icon, rect: Rect, color: Color, frame: &mut Frame) -> Op {
    let rect = rect.round();
    Op::Image {
        bitmap: frame.tools.images.icon(icon, rect.width as u32, color),
        rect: Rect {
            height: rect.width,
            ..rect
        },
        radius: 0.0,
        opacity: 1.0,
        clip: None,
    }
}

fn button(button: &Button, frame: &mut Frame) -> Option<Click> {
    let size = (button.size * frame.size.scale).round();
    let rect = place(button.at, size, size, frame.size);
    let color = if button.on_click.is_some() && frame.is_under_pointer(rect) {
        button.hover_color
    } else {
        button.color
    };
    frame.ops.push(Op::Box {
        rect,
        radius: size / 2.0,
        color,
        border: 0.0,
        border_color: Gradient::solid(color),
    });
    let icon = icon_op(
        button.icon,
        rect.grow(-size * 0.25),
        button.icon_color,
        frame,
    );
    frame.ops.push(icon);
    button.on_click.map(|action| Click(rect, action))
}

fn image(image: &Image, frame: &mut Frame) -> Option<Click> {
    // Only the login name: the others come from files that users can change, and may lead out of the folder
    let path = image.path.replace("{user}", &frame.state.variables.user);
    let bitmap = frame.tools.images.get(&path)?;
    let (size, ops) = (frame.size, &mut *frame.ops);
    let (width, height) = bitmap.size();
    let scale = image.size * size.scale / width.min(height);
    let rect = place(image.at, width * scale, height * scale, size);
    let radius = image.radius.resolve(rect.width, rect.height, size.scale);
    let border = image.border * size.scale;
    if let Some(shadow) = image.shadow {
        ops.push(shadow_op(
            shadow,
            rect.grow(border),
            radius + border,
            size.scale,
        ));
    }
    if border > 0.0 {
        ops.push(Op::Box {
            rect: rect.grow(border),
            // Square corners stay square
            radius: if radius > 0.0 { radius + border } else { 0.0 },
            color: Color::new(0, 0, 0, 0),
            // One more, or the background shows through between the two
            border: border + 1.0,
            border_color: image.border_color,
        });
    }
    ops.push(Op::Image {
        bitmap,
        rect,
        radius,
        opacity: 1.0,
        clip: None,
    });
    image
        .on_click
        .map(|action| Click(rect.grow(border), action))
}

/// The last text that was drawn, most frames show the same.
#[derive(Default)]
struct Cached(Option<Drawn>);

struct Drawn {
    text: Zeroizing<String>,
    /// The style is always the same for a widget, but for this and the size
    scale: f32,
    /// How wide it may be
    room: f32,
    drawn: Text,
}

impl Cached {
    /// Only calls `draw` for something else than last time.
    fn get(&mut self, text: &str, scale: f32, room: f32, draw: impl FnOnce() -> Text) -> &Text {
        let same = |d: &Drawn| {
            *d.text == text
                && d.scale.to_bits() == scale.to_bits()
                && d.room.to_bits() == room.to_bits()
        };
        if !self.0.as_ref().is_some_and(same) {
            self.0 = None;
        }
        let new = || Drawn {
            text: Zeroizing::new(text.into()),
            scale,
            room,
            drawn: draw(),
        };
        &self.0.get_or_insert_with(new).drawn
    }
}

fn text_op(text: &Text, rect: Rect, opacity: f32, clip: Option<Rect>) -> Op {
    let (width, height) = text.bitmap.size();
    let rect = Rect::new(rect.x - text.margin, rect.y - text.margin, width, height);
    Op::Image {
        bitmap: text.bitmap.clone(),
        rect,
        radius: 0.0,
        opacity,
        clip,
    }
}

fn text_shadow(shadow: Option<Shadow>, scale: f32) -> Option<text::Shadow> {
    shadow.map(|s| text::Shadow {
        size: s.size * scale,
        color: s.color,
        x: s.x * scale,
        y: s.y * scale,
    })
}

fn label(label: &Label, index: usize, cached: &mut Cached, frame: &mut Frame) -> Option<Click> {
    let state = frame.state;
    let text = if label.command.is_empty() {
        template::expand(frame.text, &label.text, &state.variables, &state.time);
        frame.text.as_str()
    } else {
        state.commands.get(index)?
    };
    if text.trim().is_empty() {
        return None;
    }
    let scale = frame.size.scale;
    let style = Style {
        family: label.font.as_ref().unwrap_or(&frame.config.general.font),
        weight: label.weight,
        size: label.size * scale,
        color: label.color,
        align: label.align,
        shadow: text_shadow(label.shadow, scale),
    };
    let fonts = &mut *frame.tools.fonts;
    let text = cached.get(text, scale, f32::MAX, || fonts.draw(text, &style));
    let rect = place(label.at, text.width, text.height, frame.size);
    frame.ops.push(text_op(text, rect, 1.0, None));
    label
        .on_click
        .map(|action| Click(rect.grow(8.0 * scale), action))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn state() -> State {
        State {
            variables: Variables {
                user: "alice".into(),
                name: "Alice".into(),
                ..Variables::default()
            },
            commands: Vec::new(),
            field: Field::default(),
            stage: Stage::Asking,
            people: Vec::new(),
            selected: 0,
            progress: None,
            time: LocalTime::utc(Duration::from_secs(1_798_275_907)),
            motion: Motion::default(),
        }
    }

    const SIZE: Size = Size {
        width: 1000,
        height: 500,
        scale: 1.0,
    };

    struct Screen {
        scene: Scene,
        state: State,
        fonts: Fonts,
        images: Images,
        shaders: bool,
        now: Instant,
    }

    impl Screen {
        fn new(config: &str) -> Self {
            let config = Rc::new(Config::parse(config, Path::new("test")).unwrap());
            let output = OutputName {
                name: "DP-1".into(),
                description: "Dell U2720Q".into(),
                monitor: String::new(),
            };
            Self {
                scene: Scene::new(&config, Mode::Lock, &output),
                state: state(),
                fonts: Fonts::new(greetlock_fontconfig::find),
                images: Images::for_tests(),
                shaders: false,
                now: Instant::now(),
            }
        }

        fn draw(&mut self, after: u64) -> Vec<Op> {
            self.now += Duration::from_millis(after);
            let mut tools = Tools {
                fonts: &mut self.fonts,
                images: &mut self.images,
                desktop: None,
                shaders: self.shaders,
                now: self.now,
            };
            self.scene.draw(&self.state, SIZE, &mut tools)
        }
    }

    fn boxes(ops: &[Op]) -> Vec<Rect> {
        let rects = ops.iter().filter_map(|op| match op {
            Op::Box { rect, .. } => Some(*rect),
            _ => None,
        });
        rects.skip(1).collect()
    }

    #[test]
    fn something_opaque_is_always_at_the_bottom() {
        let ops = Screen::new("").draw(0);
        let Some(Op::Box { rect, color, .. }) = ops.first() else {
            panic!("nothing drawn");
        };
        assert_eq!((*rect, color.a), (SIZE.rect(), 1.0));
    }

    #[test]
    fn the_first_picture_does_not_move() {
        let mut stage = Screen::new("[[input]]");
        stage.state.field.typed = 3;
        let first = stage.draw(0);
        assert!(!stage.scene.is_animating());
        assert!(stage.draw(1000) == first);
        stage.state.field.typed = 4;
        stage.draw(0);
        assert!(stage.scene.is_animating());
    }

    #[test]
    fn places_from_all_sides() {
        for (at, x, y) in [
            ("{}", 450.0, 225.0),
            ("{ x = 10, y = -10 }", 460.0, 215.0),
            ("{ anchor = \"top\", y = \"10%\" }", 450.0, 50.0),
            ("{ anchor = \"bottom\", y = 20 }", 450.0, 430.0),
            ("{ anchor = \"bottom-right\", x = 5, y = 5 }", 895.0, 445.0),
            ("{ anchor = \"left\", x = 5 }", 5.0, 225.0),
        ] {
            let ops =
                Screen::new(&format!("[[shape]]\nwidth = 100\nheight = 50\nat = {at}")).draw(0);
            assert_eq!(boxes(&ops), [Rect::new(x, y, 100.0, 50.0)], "{at}");
        }
    }

    #[test]
    fn widgets_are_for_outputs_and_modes() {
        let count = |keys: &str| boxes(&Screen::new(&format!("[[shape]]\n{keys}")).draw(0)).len();
        assert_eq!(count("output = \"DP-1\""), 1);
        assert_eq!(count("output = \"Dell\""), 1);
        assert_eq!(count("output = \"DP\""), 0);
        assert_eq!(count("output = \"\""), 0);
        assert_eq!(count("mode = \"lock\""), 1);
        assert_eq!(count("mode = \"greeter\""), 0);
    }

    #[test]
    fn the_cursor_blinks_after_what_was_typed() {
        let config = "[animation]\ndots = { ms = 0 }\n[[input]]\nplaceholder = \"\"\nalign = \"left\"\ncursor = true";
        let mut stage = Screen::new(config);
        let first = boxes(&stage.draw(0));
        assert_eq!(first.len(), 2, "the field and the cursor");
        let next = stage.scene.next_blink().unwrap();
        assert!(!stage.scene.is_animating(), "it has its own pace");
        let wait = u64::try_from((next - stage.now).as_millis()).unwrap();
        assert_eq!(boxes(&stage.draw(wait)).len(), 1, "gone");
        // A key brings it back, further on
        stage.state.field.typed = 1;
        let typed = boxes(&stage.draw(10));
        assert_eq!(typed.len(), 3);
        assert!(typed[2].x > first[1].x);
        assert_eq!(boxes(&stage.draw(wait - 10)).len(), 3, "still there");
        assert_eq!(boxes(&stage.draw(10)).len(), 2);

        stage.state.motion.on_battery = true;
        assert!(stage.scene.next_blink().is_some());
        assert_eq!(boxes(&stage.draw(60_000)).len(), 3, "it stays there");
        assert_eq!(stage.scene.next_blink(), None);
        stage.state.field.typed = 2;
        stage.draw(0);
        assert!(stage.scene.next_blink().is_some());
    }

    #[test]
    fn a_field_never_looks_ready_while_it_checks() {
        // With a cursor, with a button, and with neither
        for (more, itself) in [
            ("cursor = true", false),
            ("submit = true", true),
            ("cursor = false", true),
        ] {
            let mut screen = Screen::new(&format!(
                "[animation]\ndots = {{ ms = 0 }}\ncolors = {{ ms = 0 }}\n[[input]]\ndot = \"*\"\nwidth = 400\n{more}"
            ));
            screen.state.field.typed = 4;
            let ready = screen.draw(0);
            screen.state.field.status = Status::Checking;
            let checking = screen.draw(0);
            assert!(checking != ready, "{more}");
            assert_eq!(screen.scene.is_animating(), itself, "{more}");
            // It turns, and the cursor doesn't come back
            let wait = screen.scene.next_blink().map_or(120, |at| {
                u64::try_from((at - screen.now).as_millis()).unwrap()
            });
            let next = screen.draw(wait);
            assert!(next != checking && next != ready, "{more}");
            screen.state.field.status = Status::Ready;
            assert!(screen.draw(0) == ready, "{more}");
        }
    }

    #[test]
    fn dots_appear_one_by_one_and_stay_inside() {
        let mut stage =
            Screen::new("[animation]\ndots = { ms = 100 }\n[[input]]\nplaceholder = \"\"");
        assert_eq!(boxes(&stage.draw(0)).len(), 1);
        stage.state.field.typed = 3;
        stage.draw(0);
        assert!(stage.scene.is_animating());
        let some = boxes(&stage.draw(20)).len();
        assert!((2..=4).contains(&some), "{some}");
        assert_eq!(boxes(&stage.draw(200)).len(), 1 + 3);
        assert!(!stage.scene.is_animating());

        stage.state.field.typed = 400;
        stage.draw(0);
        let all = boxes(&stage.draw(200));
        let (field, dots) = all.split_first().unwrap();
        for dot in dots {
            assert!(
                dot.x > field.x && dot.x + dot.width < field.x + field.width,
                "{dot:?}"
            );
        }
    }

    #[test]
    #[allow(clippy::float_cmp)]
    fn characters_instead_of_dots_stay_inside() {
        let mut stage = Screen::new("[[input]]\nplaceholder = \"\"\ndot = \"*\"");
        let mut signs = |typed| {
            stage.state.field.typed = typed;
            stage.draw(0);
            let ops = stage.draw(1000);
            let field = boxes(&ops)[0];
            assert_eq!(boxes(&ops).len(), 1, "no dots");
            let images = ops.iter().filter_map(|op| match op {
                Op::Image { rect, .. } => Some(*rect),
                _ => None,
            });
            (field, images.collect::<Vec<_>>())
        };
        assert_eq!(signs(0).1, []);
        let (_, three) = signs(3);
        assert_eq!(three.len(), 3);
        // Whatever the font would make of three in a row
        assert!(
            three
                .iter()
                .all(|r| r.y == three[0].y && r.width == three[0].width)
        );
        assert!(three.windows(2).all(|r| r[0].x < r[1].x));
        let (field, all) = signs(400);
        assert!(all.len() > 3 && all.len() < 400);
        let last = all.last().unwrap();
        assert!(all[0].x > field.x && last.x + last.width < field.x + field.width);
    }

    #[test]
    fn hidden_length_shows_no_dots() {
        let mut stage = Screen::new("[[input]]\nhide_length = true\nplaceholder = \"\"");
        stage.state.field.typed = 3;
        stage.draw(0);
        assert_eq!(boxes(&stage.draw(1000)).len(), 1);
    }

    #[test]
    fn the_last_widget_gets_the_click() {
        let stage =
            "[[shape]]\non_click = \"reboot\"\n[[shape]]\non_click = \"suspend\"\nwidth = 10";
        let mut stage = Screen::new(stage);
        stage.draw(0);
        assert_eq!(stage.scene.action_at(500.0, 250.0), Some(Action::Suspend));
        assert_eq!(stage.scene.action_at(530.0, 250.0), Some(Action::Reboot));
        assert_eq!(stage.scene.action_at(5.0, 5.0), None);
    }

    #[test]
    fn a_clock_does_not_move() {
        let mut stage = Screen::new("[[label]]\ntext = \"{time:%H:%M:%S}\"\nfont = \"sans-serif\"");
        let mut places = Vec::new();
        // 11:11:11 and 08:08:08
        for time in [40_271, 29_288] {
            stage.state.time = LocalTime::utc(Duration::from_secs(time));
            let ops = stage.draw(0);
            let Some(Op::Image { rect, .. }) = ops.last() else {
                panic!("no text");
            };
            places.push(*rect);
        }
        assert_eq!(places[0], places[1]);
    }

    /// The places of all texts and bars, with what they say.
    fn texts(screen: &Screen, size: Size) -> Vec<(String, Rect)> {
        let config = &screen.scene.config;
        let widgets = screen.scene.widgets.iter();
        let wanted = widgets.filter(|w| w.is_wanted(config, screen.state.stage));
        let found = wanted.filter_map(|widget| match &widget.kind {
            Kind::Label(Cached(Some(drawn))) => {
                let at = config.label[widget.index].at;
                let rect = place(at, drawn.drawn.width, drawn.drawn.height, size);
                Some((drawn.text.to_string(), rect))
            }
            Kind::Bar if screen.state.progress.is_some() => {
                let bar = &config.bar[widget.index];
                let width = bar.width.resolve(size.width as f32, size.scale);
                let height = bar.height.resolve(size.height as f32, size.scale);
                Some(("the bar".into(), place(bar.at, width, height, size)))
            }
            Kind::Input(_) if !screen.state.field.hidden => {
                let input = &config.input[widget.index];
                let width = input.width.resolve(size.width as f32, size.scale);
                let height = input.height.resolve(size.height as f32, size.scale);
                Some(("the field".into(), place(input.at, width, height, size)))
            }
            _ => None,
        });
        found.collect()
    }

    #[test]
    fn no_text_of_a_theme_is_on_another_one() {
        const THEMES: [&str; 10] = [
            "arcade", "aurora", "dunes", "dusk", "ink", "lagoon", "orbit", "poster", "rain",
            "terminal",
        ];
        let variables = |set: &dyn Fn(&mut Variables)| {
            let mut variables = state().variables;
            set(&mut variables);
            variables
        };
        let step = "Stopping User Manager for UID 1000 (12 s of 2 min)";
        // What the splash has on the screen at the same time, see `News`
        let splash = [
            (
                Stage::Idle,
                Some(0.4),
                variables(&|v| {
                    v.step = step.into();
                    v.left = "12 s".into();
                    v.info = "Installing updates, keep the computer on".into();
                    v.failures = "2 services failed".into();
                }),
            ),
            (
                Stage::Asking,
                None,
                variables(&|v| {
                    v.prompt = "Please enter LUKS2 token PIN".into();
                    v.info = "Checking the disk".into();
                    v.other_layout = "Russian".into();
                    v.failures = "2 services failed".into();
                }),
            ),
        ];
        let sizes = [
            (2560, 1600, 1.65),
            (2560, 1440, 0.853),
            (1920, 1080, 1.0),
            (1280, 800, 1.0),
        ];
        let mut wrong = Vec::new();
        for theme in THEMES {
            for (stage, progress, variables) in &splash {
                for (width, height, scale) in sizes {
                    let size = Size {
                        width,
                        height,
                        scale,
                    };
                    let mut screen = Screen::new(&format!("[general]\ntheme = {theme:?}"));
                    let output = OutputName {
                        name: "DP-1".into(),
                        description: String::new(),
                        monitor: String::new(),
                    };
                    screen.scene = Scene::new(&screen.scene.config, Mode::Splash, &output);
                    screen.state.stage = *stage;
                    screen.state.progress = *progress;
                    screen.state.variables = variables.clone();
                    screen.state.field.hidden = *stage == Stage::Idle;
                    let mut tools = Tools {
                        fonts: &mut screen.fonts,
                        images: &mut screen.images,
                        desktop: None,
                        shaders: false,
                        now: screen.now,
                    };
                    screen.scene.draw(&screen.state, size, &mut tools);
                    let all = texts(&screen, size);
                    for (index, (text, rect)) in all.iter().enumerate() {
                        for (other, on) in all.iter().skip(index + 1) {
                            // The lines of a text are higher than its letters
                            let letters = |r: &Rect| Rect {
                                y: r.y + r.height * 0.16,
                                height: r.height * 0.68,
                                ..*r
                            };
                            let both = letters(rect).intersection(letters(on));
                            if both.width > 1.0 && both.height > 1.0 {
                                wrong.push(format!(
                                    "{theme} {width}x{height}: {text:?} and {other:?}"
                                ));
                            }
                        }
                    }
                }
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    #[test]
    fn eases() {
        let linear = [0.0, 0.0, 1.0, 1.0];
        assert!((ease(linear, 0.25) - 0.25).abs() < 0.01);
        let smooth = [0.25, 0.1, 0.25, 1.0];
        assert!(ease(smooth, 0.0) < 0.001 && ease(smooth, 1.0) > 0.999);
        assert!(ease(smooth, 0.5) > 0.7);
    }

    fn people(count: usize) -> Vec<Person> {
        let person = |i| Person {
            user: format!("user{i}"),
            name: format!("User {i}"),
            ..Person::default()
        };
        (0..count).map(person).collect()
    }

    #[test]
    fn widgets_come_and_go_with_the_stage() {
        let mut screen = Screen::new(
            "[animation]\nstages = { ms = 100 }\n\
             [[shape]]\nwhen = \"idle\"\non_click = \"ask\"\n\
             [[shape]]\nwhen = [\"asking\", \"choosing\"]\nwidth = 30\non_click = \"submit\"",
        );
        screen.state.stage = Stage::Idle;
        assert_eq!(boxes(&screen.draw(0)).len(), 1);
        assert!(!screen.scene.is_animating());
        assert_eq!(screen.scene.action_at(460.0, 250.0), Some(Action::Ask));

        // The one that goes can't be clicked any more, while both are still there
        screen.state.stage = Stage::Asking;
        screen.draw(0);
        assert_eq!(boxes(&screen.draw(50)).len(), 2);
        assert!(screen.scene.is_animating());
        assert_eq!(screen.scene.action_at(460.0, 250.0), None);
        assert_eq!(screen.scene.action_at(500.0, 250.0), Some(Action::Submit));
        let last = boxes(&screen.draw(100));
        assert_eq!(last.iter().map(|r| r.width).collect::<Vec<_>>(), [30.0]);
        assert!(!screen.scene.is_animating());
    }

    /// Three of them fit next to each other: at 400, 500 and 600.
    fn choosing(count: usize) -> Screen {
        let mut screen = Screen::new(
            "[animation]\nstages = { ms = 100 }\n[[users]]\ncolumns = 3\nstep = 100\nsize = 60",
        );
        screen.state.people = people(count);
        screen.state.stage = Stage::Choosing;
        screen
    }

    #[test]
    fn a_click_selects_who_is_there() {
        let mut screen = choosing(5);
        screen.draw(0);
        assert!(!screen.scene.is_animating());
        let at = |screen: &Screen, x| screen.scene.action_at(x, 240.0);
        assert_eq!(at(&screen, 400.0), Some(Action::User(0)));
        assert_eq!(at(&screen, 600.0), Some(Action::User(2)));
        // An arrow only to where there are more
        assert_eq!(at(&screen, 335.0), None);
        assert_eq!(at(&screen, 665.0), Some(Action::Look(4)));
        // The others come into view when they are selected
        for (selected, first) in [(3, 1), (4, 2), (3, 2), (2, 2), (1, 1), (0, 0)] {
            screen.state.selected = selected;
            screen.draw(0);
            screen.draw(100);
            assert_eq!(at(&screen, 400.0), Some(Action::User(first)), "{selected}");
            let back = (first > 0).then_some(Action::Look(0));
            assert_eq!(at(&screen, 335.0), back, "{selected}");
            assert_eq!(at(&screen, 665.0).is_some(), first < 2, "{selected}");
        }
        screen.state.people.truncate(1);
        screen.draw(0);
        assert_eq!(at(&screen, 500.0), Some(Action::User(0)));
        assert_eq!(at(&screen, 400.0), None);
        screen.state.people.clear();
        screen.draw(0);
        assert_eq!(at(&screen, 500.0), None);
    }

    #[test]
    fn who_was_chosen_comes_to_the_middle_without_another_size() {
        let mut screen = choosing(3);
        screen.state.selected = 2;
        let faces = |ops: &[Op]| -> Vec<Rect> {
            let rects = ops.iter().filter_map(|op| match op {
                Op::Image { rect, radius, .. } if *radius > 0.0 => Some(*rect),
                _ => None,
            });
            rects.collect()
        };
        let before = faces(&screen.draw(0));
        assert_eq!(
            before.iter().map(|r| r.x).collect::<Vec<_>>(),
            [370.0, 470.0, 570.0]
        );
        screen.state.stage = Stage::Asking;
        screen.draw(0);
        let between = faces(&screen.draw(30));
        let last = between.last().unwrap().x;
        assert!(last > 470.0 && last < 570.0, "{last}");
        let after = faces(&screen.draw(100));
        assert_eq!(
            after,
            [Rect {
                x: 470.0,
                ..before[2]
            }]
        );
        assert!(!screen.scene.is_animating());
        let action = |screen: &Screen, x| screen.scene.action_at(x, 240.0);
        assert_eq!(action(&screen, 500.0), Some(Action::ChooseUser));
        assert_eq!(action(&screen, 600.0), None);
        // Nobody else to choose
        screen.state.people.truncate(1);
        screen.state.selected = 0;
        screen.draw(0);
        assert_eq!(action(&screen, 500.0), None);
    }

    #[test]
    fn long_names_are_cut_only_next_to_others() {
        let mut screen = choosing(3);
        screen.state.people[1].name = "Bartholomew Featherstonehaugh".into();
        screen.state.selected = 1;
        let widest = |ops: &[Op]| {
            let widths = ops.iter().filter_map(|op| match op {
                Op::Image { rect, radius, .. } if *radius == 0.0 => Some(rect.width),
                _ => None,
            });
            widths.fold(0.0, f32::max)
        };
        let next_to_others = widest(&screen.draw(0));
        assert!(next_to_others <= 100.0, "{next_to_others}");
        screen.state.stage = Stage::Asking;
        screen.draw(0);
        assert!(widest(&screen.draw(200)) > 150.0);
    }

    #[test]
    fn the_pointer_only_matters_over_what_it_can_click() {
        let mut screen = Screen::new("[[button]]\nsize = 40\non_click = \"reboot\"");
        let plain = screen.draw(0);
        assert!(!screen.scene.point(Some((10.0, 10.0))));
        assert!(screen.draw(0) == plain);
        assert!(screen.scene.point(Some((500.0, 250.0))));
        assert!(screen.draw(0) != plain);
        assert!(!screen.scene.point(Some((501.0, 250.0))));
        assert!(screen.scene.point(None));
        assert!(screen.draw(0) == plain);
    }

    #[test]
    fn submits_with_a_click_once_there_is_something() {
        let mut screen = Screen::new("[[input]]\nsubmit = true\nwidth = 400\nheight = 60");
        screen.draw(0);
        let at = |screen: &Screen| screen.scene.action_at(670.0, 250.0);
        assert_eq!(at(&screen), None);
        screen.state.field.typed = 1;
        screen.draw(0);
        assert_eq!(at(&screen), Some(Action::Submit));
        screen.state.field.status = Status::Checking;
        screen.draw(0);
        assert!(screen.scene.is_animating(), "it turns");
        assert_eq!(at(&screen), None);
    }

    #[test]
    fn shakes_after_a_failure_and_comes_back() {
        let mut screen = Screen::new("[animation]\nshake = { ms = 400 }\n[[input]]\nshake = 10");
        screen.state.field.failures = 2;
        let place = |ops: &[Op]| boxes(ops)[0].x;
        let rest = place(&screen.draw(0));
        assert!(!screen.scene.is_animating());
        screen.state.field.failures = 3;
        screen.draw(0);
        let places: Vec<_> = (0..10).map(|_| place(&screen.draw(30))).collect();
        assert!(places.iter().any(|x| *x > rest + 2.0), "{places:?}");
        assert!(places.iter().any(|x| *x < rest - 2.0), "{places:?}");
        assert!(places.iter().all(|x| (x - rest).abs() <= 10.0));
        screen.draw(300);
        let field_only: Vec<_> = boxes(&screen.draw(300));
        assert!((field_only[0].x - rest).abs() < f32::EPSILON);
        assert!(!screen.scene.is_animating());
    }

    #[test]
    fn a_shader_moves_only_without_the_battery() {
        let mut screen = Screen::new("[[background]]\nshader = \"glow\"\nfps = 20");
        let seconds = |ops: &[Op]| match ops {
            [_, Op::Shader { seconds, .. }] => *seconds,
            _ => panic!("{} operations", ops.len()),
        };
        assert_eq!(screen.draw(0).len(), 1, "nothing without a GPU");
        screen.shaders = true;
        assert!(seconds(&screen.draw(0)).abs() < f32::EPSILON);
        let pace = screen.scene.pace(0).unwrap();
        assert!(pace.abs_diff(Duration::from_millis(50)) < Duration::from_micros(1));
        assert!(!screen.scene.is_animating(), "it has its own pace");
        let ease = EASE.as_secs_f32();
        screen.state.motion.advance(EASE);
        screen.state.motion.advance(Duration::from_secs(2));
        let before = 2.0 + ease / 2.0;
        assert!((seconds(&screen.draw(0)) - before).abs() < 0.001);

        screen.state.motion.on_battery = true;
        screen.state.motion.advance(EASE / 2);
        let slower = before + ease * 0.40625;
        assert!((seconds(&screen.draw(0)) - slower).abs() < 0.001);
        assert!(screen.scene.pace(0).is_some(), "it isn't at rest yet");
        screen.state.motion.advance(Duration::from_secs(60));
        let rest = before + ease / 2.0;
        assert!((seconds(&screen.draw(0)) - rest).abs() < 0.001);
        assert_eq!(screen.scene.pace(0), None, "stays as it is");
        screen.state.motion.advance(Duration::from_secs(60));
        screen.state.motion.on_battery = false;
        assert!(
            (seconds(&screen.draw(0)) - rest).abs() < 0.001,
            "goes on from there"
        );
        screen.state.motion.advance(EASE + Duration::from_secs(1));
        assert!((seconds(&screen.draw(0)) - rest - ease / 2.0 - 1.0).abs() < 0.001);
    }

    #[test]
    fn hidden_backgrounds_have_no_pace() {
        let config = "[[background]]\nshader = \"aurora\"\n[[background]]\nshader = \"glow\"\nanimate = \"never\"";
        let mut screen = Screen::new(config);
        screen.shaders = true;
        assert_eq!(screen.draw(0).len(), 3);
        assert!(screen.scene.pace(1).is_some(), "the last one doesn't work");
        assert_eq!(screen.scene.pace(2), None);

        let config = "[[background]]\nshader = \"aurora\"\n[[background]]\ncolor = \"#102030\"";
        let mut screen = Screen::new(config);
        screen.shaders = true;
        let covered = screen.draw(0).iter().rposition(|op| op.covers((1, 1)));
        assert_eq!(covered, Some(2));
        assert_eq!(screen.scene.pace(2), None);
    }

    #[test]
    fn sets_off_at_once() {
        let passed = Duration::from_millis(100);
        let mut motion = Motion::default();
        motion.set_off();
        motion.advance(passed);
        assert_eq!(motion.on_ac, passed);

        let mut motion = Motion {
            on_battery: true,
            ..Motion::default()
        };
        motion.set_off();
        motion.advance(passed);
        assert_eq!(motion.on_ac, Duration::ZERO);
    }

    #[test]
    fn a_background_never_jumps() {
        let frame = Duration::from_millis(16);
        let mut motion = Motion::default();
        let mut last = Duration::ZERO;
        // Plugged in and out, also before it has come to rest
        for i in 0..2000 {
            motion.on_battery = [40, 70, 300, 301, 900]
                .iter()
                .filter(|at| i >= **at)
                .count()
                % 2
                == 1;
            let before = motion.on_ac;
            motion.advance(frame);
            let step = motion.on_ac.saturating_sub(before);
            let change = step.abs_diff(last);
            assert!(
                step <= frame && change < frame / 50,
                "{i}: {last:?}, {step:?}"
            );
            last = step;
        }
        assert_eq!(motion.of(Animate::Ac).1, !motion.on_battery);
    }

    #[test]
    fn a_shader_can_have_a_still_picture() {
        let config = "[[background]]\nshader = \"/nowhere.frag\"\ncolor = \"#ff0000\"";
        let mut screen = Screen::new(config);
        assert_eq!(screen.draw(0).len(), 2);
        screen.shaders = true;
        assert_eq!(screen.draw(0).len(), 2, "it can't be read");
        assert_eq!(screen.scene.pace(0), None);
    }
}
