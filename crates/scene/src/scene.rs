//! What is on the screen: the widgets of the config, turned into things to draw.
//!
//! There is a `Scene` for each output. What they have in common, such as the typed password's length and the texts, is
//! in `State`.
#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]

use std::rc::Rc;
use std::time::{Duration, Instant};

use greetlock_os::LocalTime;
use greetlock_render::text::{self, Fonts, Style, Text};
use greetlock_render::{Bitmap, Op, Rect};

use crate::config::{
    Action, Anchor, Animation, Bar, Color, Config, Gradient, Input, Label, Mode, Place, SCREENSHOT,
    Shadow,
};
use crate::images::Images;
use crate::template::{self, Variables};

/// What all outputs show.
#[derive(Debug, Clone)]
pub struct State {
    pub variables: Variables,
    /// What the commands of the labels printed, by the position of the label in the config
    pub commands: Vec<String>,
    pub field: Field,
    /// How far the boot is, from 0 to 1, if that is known
    pub progress: Option<f32>,
    pub time: LocalTime,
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

pub struct Scene {
    config: Rc<Config>,
    /// By what is in front of what
    widgets: Vec<Widget>,
    clickable: Vec<(Rect, Action)>,
    animating: bool,
    /// How many operations the last frame took
    ops: usize,
    /// For the text of one widget after the other
    text: String,
}

enum Kind {
    Background,
    Shape,
    Image,
    Label(Cached),
    Bar,
    Input(Box<InputView>),
}

struct Widget {
    kind: Kind,
    /// The position in its list in the config
    index: usize,
}

/// The names an output goes by.
#[derive(Debug, Clone, Default)]
pub struct OutputName {
    pub name: String,
    pub description: String,
}

impl OutputName {
    fn is(&self, wanted: Option<&str>) -> bool {
        wanted.is_none_or(|w| !w.is_empty() && (self.name == w || self.description.starts_with(w)))
    }
}

impl Scene {
    #[must_use]
    pub fn new(config: &Rc<Config>, mode: Mode, output: &OutputName) -> Self {
        let shown = |wanted: &Option<String>, only: Option<Mode>| {
            output.is(wanted.as_deref()) && only.is_none_or(|m| m == mode)
        };
        let mut widgets = Vec::new();
        for (index, w) in config.background.iter().enumerate() {
            if shown(&w.output, w.mode) {
                widgets.push((
                    w.z,
                    Widget {
                        kind: Kind::Background,
                        index,
                    },
                ));
            }
        }
        for (index, w) in config.shape.iter().enumerate() {
            if shown(&w.output, w.mode) {
                widgets.push((
                    w.z,
                    Widget {
                        kind: Kind::Shape,
                        index,
                    },
                ));
            }
        }
        for (index, w) in config.image.iter().enumerate() {
            if shown(&w.output, w.mode) {
                widgets.push((
                    w.z,
                    Widget {
                        kind: Kind::Image,
                        index,
                    },
                ));
            }
        }
        for (index, w) in config.label.iter().enumerate() {
            if shown(&w.output, w.mode) {
                widgets.push((
                    w.z,
                    Widget {
                        kind: Kind::Label(Cached::default()),
                        index,
                    },
                ));
            }
        }
        for (index, w) in config.bar.iter().enumerate() {
            if mode == Mode::Splash && output.is(w.output.as_deref()) {
                widgets.push((
                    w.z,
                    Widget {
                        kind: Kind::Bar,
                        index,
                    },
                ));
            }
        }
        for (index, w) in config.input.iter().enumerate() {
            if shown(&w.output, w.mode) {
                let view = Box::default();
                widgets.push((
                    w.z,
                    Widget {
                        kind: Kind::Input(view),
                        index,
                    },
                ));
            }
        }
        // Keeps the order of the config for the same z
        widgets.sort_by_key(|(z, _)| *z);
        Self {
            config: config.clone(),
            widgets: widgets.into_iter().map(|(_, w)| w).collect(),
            clickable: Vec::new(),
            animating: false,
            ops: 0,
            text: String::new(),
        }
    }

    /// Whether the next frame will differ from the last one even if the state stays the same.
    #[must_use]
    pub fn is_animating(&self) -> bool {
        self.animating
    }

    /// What a click there does.
    #[must_use]
    pub fn action_at(&self, x: f32, y: f32) -> Option<Action> {
        let hit = self
            .clickable
            .iter()
            .rev()
            .find(|(area, _)| area.contains(x, y));
        hit.map(|(_, action)| *action)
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

    pub fn draw(&mut self, state: &State, size: Size, tools: &mut Tools) -> Vec<Op> {
        // Nothing of what is behind may show, whatever the config says
        let mut ops = Vec::with_capacity(self.ops + 4);
        ops.push(Op::fill(size.rect(), Color::new(0, 0, 0, 255)));
        self.clickable.clear();
        self.animating = false;
        let config = &self.config;
        let text = &mut self.text;
        for widget in &mut self.widgets {
            let clickable = match &mut widget.kind {
                Kind::Background => {
                    background(config, widget.index, size, tools, &mut ops);
                    None
                }
                Kind::Shape => shape(config, widget.index, size, &mut ops),
                Kind::Image => image(config, widget.index, state, size, tools, &mut ops),
                Kind::Label(cached) => config.label.get(widget.index).and_then(|l| {
                    label(
                        config,
                        l,
                        widget.index,
                        cached,
                        text,
                        state,
                        size,
                        tools,
                        &mut ops,
                    )
                }),
                Kind::Bar => {
                    let (bar, done) = (config.bar.get(widget.index), state.progress);
                    if let (Some(bar), Some(done)) = (bar, done) {
                        draw_bar(bar, done, size, &mut ops);
                    }
                    None
                }
                Kind::Input(view) => {
                    if let Some(input) = config.input.get(widget.index) {
                        self.animating |=
                            view.draw(config, input, text, state, size, tools, &mut ops);
                    }
                    None
                }
            };
            self.clickable.extend(clickable);
        }
        self.ops = ops.len();
        ops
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

fn background(config: &Config, index: usize, size: Size, tools: &mut Tools, ops: &mut Vec<Op>) {
    let Some(background) = config.background.get(index) else {
        return;
    };
    ops.push(Op::fill(size.rect(), background.color));
    let bitmap = match background.path.as_deref() {
        Some(SCREENSHOT) => tools.desktop.cloned(),
        Some(path) => tools.images.get(path),
        None => None,
    };
    let Some(bitmap) = bitmap else { return };
    match background.blur {
        Some(blur) if blur.passes > 0 => ops.push(Op::Blurred { bitmap, blur }),
        _ => {
            let (width, height) = bitmap.size();
            ops.push(Op::Image {
                bitmap,
                rect: size.rect().cover(width, height),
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

fn shape(config: &Config, index: usize, size: Size, ops: &mut Vec<Op>) -> Option<(Rect, Action)> {
    let shape = config.shape.get(index)?;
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
    ops.push(Op::Box {
        rect,
        radius,
        color: shape.color,
        border: shape.border * size.scale,
        border_color: shape.border_color,
    });
    shape.on_click.map(|action| (rect, action))
}

fn image(
    config: &Config,
    index: usize,
    state: &State,
    size: Size,
    tools: &mut Tools,
    ops: &mut Vec<Op>,
) -> Option<(Rect, Action)> {
    let image = config.image.get(index)?;
    // Only the login name: the others come from files that users can change, and may lead out of the folder
    let bitmap = tools
        .images
        .get(&image.path.replace("{user}", &state.variables.user))?;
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
    image.on_click.map(|action| (rect.grow(border), action))
}

/// The last text that was drawn, most frames show the same.
#[derive(Default)]
struct Cached(Option<Drawn>);

struct Drawn {
    text: String,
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
            d.text == text
                && d.scale.to_bits() == scale.to_bits()
                && d.room.to_bits() == room.to_bits()
        };
        if !self.0.as_ref().is_some_and(same) {
            self.0 = None;
        }
        let new = || Drawn {
            text: text.into(),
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

#[allow(clippy::too_many_arguments)]
fn label(
    config: &Config,
    label: &Label,
    index: usize,
    cached: &mut Cached,
    text: &mut String,
    state: &State,
    size: Size,
    tools: &mut Tools,
    ops: &mut Vec<Op>,
) -> Option<(Rect, Action)> {
    let text = if label.command.is_empty() {
        template::expand(text, &label.text, &state.variables, &state.time);
        text.as_str()
    } else {
        state.commands.get(index)?
    };
    if text.trim().is_empty() {
        return None;
    }
    let scale = size.scale;
    let style = || Style {
        family: label.font.as_ref().unwrap_or(&config.general.font),
        weight: label.weight,
        size: label.size * scale,
        color: label.color,
        align: label.align,
        shadow: label.shadow.map(|s| text::Shadow {
            size: s.size * scale,
            color: s.color,
            x: s.x * scale,
            y: s.y * scale,
        }),
    };
    let text = cached.get(text, scale, f32::MAX, || tools.fonts.draw(text, &style()));
    let rect = place(label.at, text.width, text.height, size);
    ops.push(text_op(text, rect, 1.0, None));
    label
        .on_click
        .map(|action| (rect.grow(8.0 * scale), action))
}

/// A value on its way to another one.
#[derive(Debug, Clone)]
struct Tween<T> {
    from: T,
    to: T,
    start: Option<Instant>,
}

trait Mix: Copy + PartialEq {
    fn mix(&self, other: &Self, t: f32) -> Self;
}

impl Mix for f32 {
    fn mix(&self, other: &Self, t: f32) -> Self {
        self + (other - self) * t
    }
}

impl Mix for Gradient {
    fn mix(&self, other: &Self, t: f32) -> Self {
        Gradient::mix(self, other, t)
    }
}

impl<T: Mix> Tween<T> {
    fn new(value: T) -> Self {
        Self {
            from: value,
            to: value,
            start: None,
        }
    }

    /// Starts from where it is now when there is a new target. The second value says whether it is still moving.
    fn to(&mut self, target: T, animation: Animation, now: Instant) -> (T, bool) {
        if self.to != target {
            self.from = self.value(animation, now).0;
            self.to = target;
            self.start = Some(now);
        }
        let (value, moving) = self.value(animation, now);
        if !moving {
            self.start = None;
        }
        (value, moving)
    }

    fn value(&self, animation: Animation, now: Instant) -> (T, bool) {
        let Some(start) = self.start else {
            return (self.to, false);
        };
        let progress = progress(animation, now.saturating_duration_since(start));
        if progress >= 1.0 {
            (self.to, false)
        } else {
            (
                self.from.mix(&self.to, ease(animation.curve, progress)),
                true,
            )
        }
    }
}

/// How much of the time of an animation is over, from 0 to 1.
#[must_use]
pub fn progress(animation: Animation, elapsed: Duration) -> f32 {
    if animation.ms == 0 {
        return 1.0;
    }
    (elapsed.as_secs_f32() * 1000.0 / animation.ms as f32).min(1.0)
}

/// How far an animation is at a time: y at x of the cubic Bézier curve from (0, 0) to (1, 1).
#[must_use]
pub fn ease([x1, y1, x2, y2]: [f32; 4], x: f32) -> f32 {
    let at = |a: f32, b: f32, t: f32| {
        let u = 1.0 - t;
        3.0 * u * u * t * a + 3.0 * u * t * t * b + t * t * t
    };
    let (mut low, mut high) = (0.0, 1.0);
    for _ in 0..16 {
        let middle = f32::midpoint(low, high);
        if at(x1, x2, middle) < x {
            low = middle;
        } else {
            high = middle;
        }
    }
    at(y1, y2, f32::midpoint(low, high))
}

/// The first picture is of how things are, not of the way there: a display can appear when half of a password is typed.
#[derive(Default)]
struct InputView {
    dots: Option<Tween<f32>>,
    border: Option<Tween<Gradient>>,
    text: Cached,
}

impl InputView {
    /// Returns whether it is still moving.
    fn draw(
        &mut self,
        config: &Config,
        input: &Input,
        text: &mut String,
        state: &State,
        size: Size,
        tools: &mut Tools,
        ops: &mut Vec<Op>,
    ) -> bool {
        let scale = size.scale;
        let field = &state.field;
        if field.hidden {
            (self.dots, self.border) = (None, None);
            return false;
        }
        let rect = place(
            input.at,
            input.width.resolve(size.width as f32, scale),
            input.height.resolve(size.height as f32, scale),
            size,
        );
        let radius = input.radius.resolve(rect.width, rect.height, scale);
        let border = input.border * scale;

        let animations = &config.animation;
        let target = border_color(input, field);
        let border_tween = self.border.get_or_insert_with(|| Tween::new(target));
        let (border_color, coloring) = border_tween.to(target, animations.colors, tools.now);
        if let Some(shadow) = input.shadow {
            ops.push(shadow_op(shadow, rect, radius, scale));
        }
        ops.push(Op::Box {
            rect,
            radius,
            color: input.color,
            border,
            border_color,
        });

        let inside = rect.grow(-border);
        // Round corners take room away from the text
        let room = (inside.width - radius.max(inside.height * 0.4)).max(1.0);
        let hidden =
            input.hide_length || (field.status == Status::Checking && !input.check_text.is_empty());
        let shown = field.shown.as_deref().filter(|shown| !shown.is_empty());
        let typed = match shown {
            None if !hidden => field.typed,
            _ => 0,
        };
        let dots = self.dots.get_or_insert_with(|| Tween::new(typed as f32));
        let (dots, typing) = dots.to(typed as f32, animations.dots, tools.now);
        draw_dots(input, inside, room, dots, ops);

        let quiet = input.hide_length && field.typed > 0 && field.status != Status::Checking;
        let template = if quiet { "" } else { field_text(input, state) };
        template::expand(text, template, &state.variables, &state.time);
        if let Some(shown) = shown {
            shown.clone_into(text);
        }
        let opacity = if shown.is_some() || *text == input.check_text {
            1.0
        } else {
            1.0 - dots.min(1.0)
        };
        if opacity > 0.0 && !text.trim().is_empty() {
            self.draw_text(
                config, input, text, inside, room, opacity, scale, tools, ops,
            );
        }
        coloring || typing
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_text(
        &mut self,
        config: &Config,
        input: &Input,
        text: &str,
        inside: Rect,
        room: f32,
        opacity: f32,
        scale: f32,
        tools: &mut Tools,
        ops: &mut Vec<Op>,
    ) {
        let drawn = self.text.get(text, scale, room, || {
            let mut style = Style {
                family: input.font.as_ref().unwrap_or(&config.general.font),
                weight: input.weight,
                size: input.font_size * scale,
                color: input.text_color,
                align: crate::config::Align::Center,
                shadow: None,
            };
            // PAM's messages can be long. In one line, and smaller if that helps
            let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
            let drawn = tools.fonts.draw(&line, &style);
            if drawn.width <= room {
                return drawn;
            }
            style.size *= (room / drawn.width).max(0.6);
            tools.fonts.draw(&line, &style)
        });
        let x = inside.x + (inside.width - drawn.width.min(room)) / 2.0;
        let y = inside.y + (inside.height - drawn.height) / 2.0;
        let rect = Rect::new(x, y, drawn.width, drawn.height).round();
        let clip = (drawn.width > room).then(|| Rect::new(x, inside.y, room, inside.height));
        ops.push(text_op(drawn, rect, opacity, clip));
    }
}

fn field_text<'a>(input: &'a Input, state: &'a State) -> &'a str {
    match state.field.status {
        Status::Checking => &input.check_text,
        Status::Failed => &input.fail_text,
        Status::Switch => &input.switch_text,
        Status::Ready if !state.variables.prompt.is_empty() => "{prompt}",
        Status::Ready => &input.placeholder,
    }
}

fn border_color(input: &Input, field: &Field) -> Gradient {
    match field.status {
        Status::Checking => input.check_color,
        Status::Failed => input.fail_color,
        _ if input.hide_length && field.typed > 0 => {
            // Says that a key arrived, but not which or how many
            const COLORS: [Color; 5] = [
                Color::new(139, 233, 253, 255),
                Color::new(80, 250, 123, 255),
                Color::new(255, 121, 198, 255),
                Color::new(241, 250, 140, 255),
                Color::new(189, 147, 249, 255),
            ];
            let color = COLORS.get(field.strokes % COLORS.len());
            Gradient::solid(color.copied().unwrap_or(COLORS[0]))
        }
        _ => match &input.caps_color {
            Some(caps) if field.caps_lock => *caps,
            _ => input.border_color,
        },
    }
}

/// `dots` has a fraction while one appears or disappears.
fn draw_dots(input: &Input, inside: Rect, room: f32, dots: f32, ops: &mut Vec<Op>) {
    let diameter = (inside.height * input.dot_size).round().max(1.0);
    let step = (diameter * (1.0 + input.dot_spacing)).max(1.0);
    // The longest passwords stop growing at the edge
    let most = ((room + step - diameter) / step).floor().max(1.0);
    let dots = dots.min(most);
    if dots <= 0.0 {
        return;
    }
    let width = dots * step - (step - diameter);
    let left = inside.x + (inside.width - width) / 2.0;
    let y = inside.y + ((inside.height - diameter) / 2.0).round();
    let color = input.text_color;
    for i in 0..dots.ceil() as usize {
        let part = (dots - i as f32).min(1.0);
        let size = diameter * part;
        let (x, y) = (left + i as f32 * step, y + (diameter - size) / 2.0);
        ops.push(Op::Box {
            rect: Rect::new(x, y, size, size),
            radius: size / 2.0,
            color: color.fade(part),
            border: 0.0,
            border_color: Gradient::solid(color),
        });
    }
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
            progress: None,
            time: LocalTime::utc(Duration::from_secs(1_798_275_907)),
        }
    }

    const SIZE: Size = Size {
        width: 1000,
        height: 500,
        scale: 1.0,
    };

    struct Stage {
        scene: Scene,
        state: State,
        fonts: Fonts,
        images: Images,
        now: Instant,
    }

    impl Stage {
        fn new(config: &str) -> Self {
            let config = Rc::new(Config::parse(config, Path::new("test")).unwrap());
            let output = OutputName {
                name: "DP-1".into(),
                description: "Dell U2720Q".into(),
            };
            Self {
                scene: Scene::new(&config, Mode::Lock, &output),
                state: state(),
                fonts: Fonts::new(greetlock_fontconfig::find),
                images: Images::for_tests(),
                now: Instant::now(),
            }
        }

        fn draw(&mut self, after: u64) -> Vec<Op> {
            self.now += Duration::from_millis(after);
            let mut tools = Tools {
                fonts: &mut self.fonts,
                images: &mut self.images,
                desktop: None,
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
        let ops = Stage::new("").draw(0);
        let Some(Op::Box { rect, color, .. }) = ops.first() else {
            panic!("nothing drawn");
        };
        assert_eq!((*rect, color.a), (SIZE.rect(), 1.0));
    }

    #[test]
    fn the_first_picture_does_not_move() {
        let mut stage = Stage::new("[[input]]");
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
                Stage::new(&format!("[[shape]]\nwidth = 100\nheight = 50\nat = {at}")).draw(0);
            assert_eq!(boxes(&ops), [Rect::new(x, y, 100.0, 50.0)], "{at}");
        }
    }

    #[test]
    fn widgets_are_for_outputs_and_modes() {
        let count = |keys: &str| boxes(&Stage::new(&format!("[[shape]]\n{keys}")).draw(0)).len();
        assert_eq!(count("output = \"DP-1\""), 1);
        assert_eq!(count("output = \"Dell\""), 1);
        assert_eq!(count("output = \"DP\""), 0);
        assert_eq!(count("output = \"\""), 0);
        assert_eq!(count("mode = \"lock\""), 1);
        assert_eq!(count("mode = \"greeter\""), 0);
    }

    #[test]
    fn dots_appear_one_by_one_and_stay_inside() {
        let mut stage =
            Stage::new("[animation]\ndots = { ms = 100 }\n[[input]]\nplaceholder = \"\"");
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
    fn hidden_length_shows_no_dots() {
        let mut stage = Stage::new("[[input]]\nhide_length = true\nplaceholder = \"\"");
        stage.state.field.typed = 3;
        stage.draw(0);
        assert_eq!(boxes(&stage.draw(1000)).len(), 1);
    }

    #[test]
    fn the_last_widget_gets_the_click() {
        let stage =
            "[[shape]]\non_click = \"reboot\"\n[[shape]]\non_click = \"suspend\"\nwidth = 10";
        let mut stage = Stage::new(stage);
        stage.draw(0);
        assert_eq!(stage.scene.action_at(500.0, 250.0), Some(Action::Suspend));
        assert_eq!(stage.scene.action_at(530.0, 250.0), Some(Action::Reboot));
        assert_eq!(stage.scene.action_at(5.0, 5.0), None);
    }

    #[test]
    fn a_clock_does_not_move() {
        let mut stage = Stage::new("[[label]]\ntext = \"{time:%H:%M:%S}\"\nfont = \"sans-serif\"");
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

    #[test]
    fn eases() {
        let linear = [0.0, 0.0, 1.0, 1.0];
        assert!((ease(linear, 0.25) - 0.25).abs() < 0.01);
        let smooth = [0.25, 0.1, 0.25, 1.0];
        assert!(ease(smooth, 0.0) < 0.001 && ease(smooth, 1.0) > 0.999);
        assert!(ease(smooth, 0.5) > 0.7);
    }
}
