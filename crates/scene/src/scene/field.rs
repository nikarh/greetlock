//! The field for the password.

use std::time::{Duration, Instant};

use greetlock_render::text::Style;
use greetlock_render::{Op, Rect};

use super::motion::{Steps, Tween, ease, progress};
use super::{Cached, Click, Field, Frame, State, Status, icon_op, place, shadow_op, text_op};
use crate::config::{Action, Align, Animation, Color, Gradient, Icon, Input};
use crate::template;

/// How long the cursor is there, and then not.
const BLINK: Duration = Duration::from_millis(530);
/// It stays there on the battery after that many of both without a key.
const BLINKS: u32 = 10;
/// How long each sign is there of the line that turns while an answer is checked.
const TURN: Duration = Duration::from_millis(120);

/// The first picture is of how things are, not of the way there: a display can appear when half of a password is typed.
#[derive(Default)]
pub struct InputView {
    dots: Option<Steps>,
    border: Option<Tween<Gradient>>,
    text: Cached,
    /// What is written for each typed character
    signs: Cached,
    /// How many failures there were, and since when it shakes about the last one
    failures: Option<usize>,
    shaken: Option<Instant>,
    /// Since when it is checked
    checking: Option<Instant>,
    /// What had been typed when the cursor began to blink, and when that was
    typed: Option<((usize, usize), Instant)>,
    /// When the cursor comes or goes next
    pub blink: Option<Instant>,
    /// As wide and high as the cursor
    cell: Cached,
    /// What is in its place while an answer is checked
    turning: Cached,
}

/// Where things go in the field.
struct Inside {
    all: Rect,
    /// For the text and the dots
    room: Rect,
    /// At the right end
    end: Rect,
    caps: Rect,
}

impl Inside {
    fn new(input: &Input, all: Rect, radius: f32) -> Self {
        // Round corners take room away from the text
        let edge = radius.max(all.height * 0.4) / 2.0;
        let submit = if input.submit { all.height } else { edge };
        let caps = if input.caps_icon {
            all.height * 0.6
        } else {
            0.0
        };
        let right = submit + caps;
        let left = match input.align {
            // Stays in the middle
            Align::Center => right,
            Align::Left | Align::Right => edge * 1.4,
        };
        let square =
            |x: f32, size: f32| Rect::new(x, all.y + (all.height - size) / 2.0, size, size);
        let (button, icon) = (all.height * 0.72, all.height * 0.44);
        Self {
            all,
            room: Rect {
                x: all.x + left,
                width: (all.width - left - right).max(1.0),
                ..all
            },
            end: square(
                all.x + all.width - f32::midpoint(all.height, button),
                button,
            ),
            caps: square(
                all.x + all.width - submit - caps + (caps - icon) / 2.0,
                icon,
            ),
        }
    }

    /// For something as wide as this.
    fn start(&self, input: &Input, width: f32) -> f32 {
        let free = self.room.width - width;
        self.room.x
            + match input.align {
                Align::Left => 0.0,
                Align::Center => free / 2.0,
                Align::Right => free,
            }
    }
}

impl InputView {
    /// It is gone from the screen, and how it comes back is how things are then.
    pub fn forget(&mut self) {
        (self.dots, self.border) = (None, None);
        (self.failures, self.shaken, self.checking) = (None, None, None);
        (self.typed, self.blink) = (None, None);
    }

    pub fn forget_text(&mut self) {
        self.text = Cached::default();
        self.signs = Cached::default();
    }

    /// Returns whether it is still moving.
    pub fn draw(&mut self, input: &Input, clicks: &mut Vec<Click>, frame: &mut Frame) -> bool {
        let (scale, now) = (frame.size.scale, frame.tools.now);
        let field = &frame.state.field;
        if field.hidden {
            self.forget();
            return false;
        }
        #[allow(clippy::cast_precision_loss)]
        let (width, height) = (frame.size.width as f32, frame.size.height as f32);
        let rect = place(
            input.at,
            input.width.resolve(width, scale),
            input.height.resolve(height, scale),
            frame.size,
        );
        let animations = &frame.config.animation;
        let (aside, shaking) = self.shake(field, animations.shake, now);
        let rect = rect.moved((aside * input.shake * scale).round(), 0.0);
        let radius = input.radius.resolve(rect.width, rect.height, scale);
        let border = input.border * scale;

        let target = border_color(input, field);
        let border_tween = self.border.get_or_insert_with(|| Tween::new(target));
        let (border_color, coloring) = border_tween.to(target, animations.colors, now);
        if let Some(shadow) = input.shadow {
            frame.ops.push(shadow_op(shadow, rect, radius, scale));
        }
        frame.ops.push(Op::Box {
            rect,
            radius,
            color: input.color,
            border,
            border_color,
        });

        let inside = Inside::new(input, rect.grow(-border), radius);
        let hidden =
            input.hide_length || (field.status == Status::Checking && !input.check_text.is_empty());
        let shown = field.shown.as_deref().filter(|shown| !shown.is_empty());
        let typed = match shown {
            None if !hidden => field.typed,
            _ => 0,
        };
        #[allow(clippy::cast_precision_loss)]
        let typed = typed as f32;
        let dots = self.dots.get_or_insert_with(|| Steps::new(typed));
        let (dots, typing) = dots.to(typed, animations.dots, now);
        let mut end = match input.dot {
            Some(sign) => self.draw_signs(input, &inside, sign, dots, frame),
            None => draw_dots(input, &inside, dots, frame.ops),
        };

        let quiet = input.hide_length && field.typed > 0 && field.status != Status::Checking;
        let template = if quiet {
            ""
        } else {
            field_text(input, frame.state)
        };
        let (variables, time) = (&frame.state.variables, &frame.state.time);
        template::expand(frame.text, template, variables, time);
        let opacity = if shown.is_some() || *frame.text == input.check_text {
            1.0
        } else {
            1.0 - dots.min(1.0)
        };
        let empty = shown.unwrap_or(frame.text).trim().is_empty();
        if opacity > 0.0 && !empty {
            let after = self.draw_text(input, &inside, shown, opacity, frame);
            end = end.or(Some(after));
        }
        if input.cursor {
            let end = end.unwrap_or_else(|| inside.start(input, 0.0));
            if field.status == Status::Checking {
                self.draw_turning(input, &inside, end, frame);
            } else {
                self.draw_cursor(input, &inside, end, frame);
            }
        }
        let turning = self.draw_end(input, &inside, dots, clicks, frame);
        coloring || typing || shaking || turning
    }

    /// How far it is to the side, from -1 to 1.
    fn shake(&mut self, field: &Field, animation: Animation, now: Instant) -> (f32, bool) {
        const TIMES: f32 = 3.0;
        if self
            .failures
            .replace(field.failures)
            .is_some_and(|before| before != field.failures)
        {
            self.shaken = Some(now);
        }
        let Some(start) = self.shaken else {
            return (0.0, false);
        };
        let done = progress(animation, now.saturating_duration_since(start));
        if done >= 1.0 {
            self.shaken = None;
            return (0.0, false);
        }
        let done = ease(animation.curve, done);
        let angle = done * TIMES * 2.0 * std::f32::consts::PI;
        (angle.sin() * (1.0 - done), true)
    }

    /// What is at the right end. Returns whether that is moving.
    fn draw_end(
        &mut self,
        input: &Input,
        inside: &Inside,
        dots: f32,
        clicks: &mut Vec<Click>,
        frame: &mut Frame,
    ) -> bool {
        let field = &frame.state.field;
        let checking = field.status == Status::Checking;
        // Without a button that turns, or a cursor that does, it is where that icon would be
        let place = match (input.submit, input.cursor) {
            (true, _) => Some(inside.end),
            (false, false) => Some(inside.caps),
            (false, true) => None,
        };
        if input.caps_icon && field.caps_lock && !(checking && place == Some(inside.caps)) {
            let icon = icon_op(Icon::CapsLock, inside.caps, input.text_color, frame);
            frame.ops.push(icon);
        }
        if checking && let Some(place) = place {
            let elapsed = self.checked_for(frame.tools.now);
            turn(place, elapsed.as_secs_f32(), input.text_color, frame.ops);
            return true;
        }
        if !checking {
            self.checking = None;
        }
        if !input.submit {
            return false;
        }
        let submits = field.typed > 0 || field.status == Status::Switch;
        let opacity = if field.status == Status::Switch {
            1.0
        } else {
            dots.min(1.0)
        };
        if opacity > 0.0 {
            let under = frame.is_under_pointer(inside.end);
            let behind = input
                .text_color
                .fade(if under { 0.45 } else { 0.25 } * opacity);
            frame.ops.push(Op::Box {
                rect: inside.end,
                radius: inside.end.width / 2.0,
                color: behind,
                border: 0.0,
                border_color: Gradient::solid(behind),
            });
            let middle = inside.end.grow(-inside.end.width * 0.22);
            let icon = icon_op(Icon::Submit, middle, input.text_color, frame);
            frame.ops.push(icon.faded(opacity));
        }
        if submits {
            clicks.push(Click(inside.end, Action::Submit));
        }
        false
    }

    /// What was typed, or else the text in the frame. Returns where it ends.
    fn draw_text(
        &mut self,
        input: &Input,
        inside: &Inside,
        shown: Option<&str>,
        opacity: f32,
        frame: &mut Frame,
    ) -> f32 {
        let (scale, room) = (frame.size.scale, inside.room.width);
        let font = input.font.as_ref().unwrap_or(&frame.config.general.font);
        let (text, fonts) = (shown.unwrap_or(frame.text), &mut *frame.tools.fonts);
        let drawn = self.text.get(text, scale, room, || {
            let mut style = Style {
                family: font,
                weight: input.weight,
                size: input.font_size * scale,
                color: input.text_color,
                align: Align::Center,
                shadow: None,
            };
            let mut draw = |style: &Style| match shown {
                Some(typed) => fonts.draw_private(typed, style),
                None => fonts.draw(
                    &text.split_whitespace().collect::<Vec<_>>().join(" "),
                    style,
                ),
            };
            // PAM's messages can be long. In one line, and smaller if that helps
            let drawn = draw(&style);
            if drawn.width <= room {
                return drawn;
            }
            style.size *= (room / drawn.width).max(0.6);
            draw(&style)
        });
        let x = inside.start(input, drawn.width.min(room));
        let y = inside.all.y + (inside.all.height - drawn.height) / 2.0;
        let rect = Rect::new(x, y, drawn.width, drawn.height).round();
        let clip = (drawn.width > room).then_some(Rect { x, ..inside.room });
        frame.ops.push(text_op(drawn, rect, opacity, clip));
        rect.x + rect.width
    }

    /// Whether the cursor is there now. A key makes it stay for a moment.
    fn blinks(&mut self, frame: &Frame) -> bool {
        let (now, field) = (frame.tools.now, &frame.state.field);
        let typed = (field.strokes, field.typed);
        let since = match self.typed {
            Some((before, since)) if before == typed => since,
            _ => now,
        };
        self.typed = Some((typed, since));
        let passed = now.saturating_duration_since(since);
        self.blink = None;
        if frame.state.motion.on_battery && passed >= BLINK * BLINKS * 2 {
            return true;
        }
        let times = u32::try_from(passed.as_millis() / BLINK.as_millis()).unwrap_or(0);
        self.blink = Some(since + BLINK * (times + 1));
        times.is_multiple_of(2)
    }

    fn checked_for(&mut self, now: Instant) -> Duration {
        now.saturating_duration_since(*self.checking.get_or_insert(now))
    }

    /// In the place of the cursor, as nothing can be typed: a line that turns, as programs in a terminal have it.
    fn draw_turning(&mut self, input: &Input, places: &Inside, end: f32, frame: &mut Frame) {
        let now = frame.tools.now;
        let turns = self.checked_for(now).as_millis() / TURN.as_millis();
        let turns = u32::try_from(turns).unwrap_or(0);
        self.blink = self.checking.map(|since| since + TURN * (turns + 1));
        let sign = match turns % 4 {
            0 => "|",
            1 => "/",
            2 => "-",
            _ => "\\",
        };
        let scale = frame.size.scale;
        let style = Style {
            family: input.font.as_ref().unwrap_or(&frame.config.general.font),
            weight: input.weight,
            size: input.font_size * scale,
            color: input.text_color,
            align: Align::Left,
            shadow: None,
        };
        let fonts = &mut *frame.tools.fonts;
        let drawn = self
            .turning
            .get(sign, scale, f32::MAX, || fonts.draw(sign, &style));
        let last = places.room.x + places.room.width - drawn.width;
        let y = places.all.y + (places.all.height - drawn.height) / 2.0;
        let rect = Rect::new(end.min(last), y, drawn.width, drawn.height).round();
        frame.ops.push(text_op(drawn, rect, 1.0, None));
    }

    /// As large as a character of a terminal, after what is there.
    fn draw_cursor(&mut self, input: &Input, places: &Inside, end: f32, frame: &mut Frame) {
        if !self.blinks(frame) {
            return;
        }
        let scale = frame.size.scale;
        let style = Style {
            family: input.font.as_ref().unwrap_or(&frame.config.general.font),
            weight: input.weight,
            size: input.font_size * scale,
            color: input.text_color,
            align: Align::Left,
            shadow: None,
        };
        let fonts = &mut *frame.tools.fonts;
        let cell = self
            .cell
            .get("0", scale, f32::MAX, || fonts.draw("0", &style));
        let last = places.room.x + places.room.width - cell.width;
        let y = places.all.y + (places.all.height - cell.height) / 2.0;
        let rect = Rect::new(end.min(last), y, cell.width, cell.height).round();
        frame.ops.push(Op::fill(rect, input.text_color));
    }
}

impl InputView {
    /// As a terminal does it: the same character for each that was typed, as wide as the font has it.
    /// Returns where they end, if there are any.
    #[allow(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss
    )]
    fn draw_signs(
        &mut self,
        input: &Input,
        places: &Inside,
        sign: char,
        dots: f32,
        frame: &mut Frame,
    ) -> Option<f32> {
        let (scale, room) = (frame.size.scale, places.room.width);
        let size = input.font_size * scale;
        let style = Style {
            family: input.font.as_ref().unwrap_or(&frame.config.general.font),
            weight: input.weight,
            size,
            color: input.text_color,
            align: Align::Left,
            shadow: None,
        };
        let fonts = &mut *frame.tools.fonts;
        // One by one: fonts for code have shapes of their own for several in a row, such as ***
        let one = self
            .signs
            .get(sign.encode_utf8(&mut [0; 4]), scale, room, || {
                fonts.draw(sign.encode_utf8(&mut [0; 4]), &style)
            });
        // The longest passwords stop growing at the edge
        let most = (room / one.width.max(1.0)).floor().max(1.0);
        let dots = dots.min(most);
        if dots <= 0.0 {
            return None;
        }
        // On whole pixels, so that they keep their distances while they move
        let x = places.start(input, dots * one.width).round();
        let y = places.all.y + (places.all.height - one.height) / 2.0;
        for i in 0..dots.ceil() as usize {
            // The last one appears while the cursor makes room for it
            let part = (dots - i as f32).min(1.0);
            let rect = Rect::new(x + i as f32 * one.width, y, one.width, one.height).round();
            frame.ops.push(text_op(one, rect, part, None));
        }
        Some(x + dots * one.width)
    }
}

/// Dots in a circle, one brighter than the other, that go around once in a second.
fn turn(rect: Rect, seconds: f32, color: Color, ops: &mut Vec<Op>) {
    const DOTS: u8 = 8;
    let size = (rect.width * 0.13).max(1.0);
    let radius = rect.width * 0.32;
    let (x, y) = (rect.x + rect.width / 2.0, rect.y + rect.height / 2.0);
    for i in 0..DOTS {
        let turn = f32::from(i) / f32::from(DOTS);
        let (sin, cos) = (turn * 2.0 * std::f32::consts::PI).sin_cos();
        let bright = 1.0 - (seconds - turn).rem_euclid(1.0);
        let color = color.fade(0.2 + 0.8 * bright);
        ops.push(Op::Box {
            rect: Rect::new(
                x + cos * radius - size / 2.0,
                y + sin * radius - size / 2.0,
                size,
                size,
            ),
            radius: size / 2.0,
            color,
            border: 0.0,
            border_color: Gradient::solid(color),
        });
    }
}

fn field_text<'a>(input: &'a Input, state: &'a State) -> &'a str {
    match state.field.status {
        Status::Checking => &input.check_text,
        Status::Failed => &input.fail_text,
        Status::Switch => &input.switch_text,
        Status::Ready if !state.variables.prompt.is_empty() => &input.prompt_text,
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

/// `dots` has a fraction while one appears or disappears. Returns where they end, if there are any.
#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
fn draw_dots(input: &Input, places: &Inside, dots: f32, ops: &mut Vec<Op>) -> Option<f32> {
    let (inside, room) = (places.all, places.room.width);
    let diameter = (inside.height * input.dot_size).round().max(1.0);
    let step = (diameter * (1.0 + input.dot_spacing)).max(1.0);
    // The longest passwords stop growing at the edge
    let most = ((room + step - diameter) / step).floor().max(1.0);
    let dots = dots.min(most);
    if dots <= 0.0 {
        return None;
    }
    let width = dots * step - (step - diameter);
    let left = places.start(input, width);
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
    Some(left + dots * step)
}
