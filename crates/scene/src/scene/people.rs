//! The pictures of the users, and the row of all of them.

use std::rc::Rc;

use greetlock_render::text::{Style, Text};
use greetlock_render::{Bitmap, Op, Pixels, Rect};

use super::motion::Tween;
use super::{Cached, Click, Frame, Person, icon_op, place, shadow_op, text_op, text_shadow};
use crate::config::{Action, Align, Avatar, Color, Gradient, Icon, Stage, Users};
use crate::images::Portrait;

/// Behind the letters of who has no picture, from the top to the bottom.
const COLORS: [[Color; 2]; 7] = [
    [Color::new(150, 170, 255, 255), Color::new(84, 92, 222, 255)],
    [
        Color::new(214, 160, 255, 255),
        Color::new(142, 78, 214, 255),
    ],
    [
        Color::new(255, 166, 176, 255),
        Color::new(226, 84, 120, 255),
    ],
    [
        Color::new(140, 224, 190, 255),
        Color::new(38, 146, 122, 255),
    ],
    [
        Color::new(140, 208, 255, 255),
        Color::new(46, 124, 214, 255),
    ],
    [
        Color::new(255, 204, 142, 255),
        Color::new(228, 126, 62, 255),
    ],
    [
        Color::new(184, 192, 210, 255),
        Color::new(108, 118, 146, 255),
    ],
];

/// What there is for who has no picture.
#[derive(Default)]
pub struct Letters {
    text: Cached,
    behind: Option<Rc<Bitmap>>,
}

impl Letters {
    /// Always the same for a user.
    fn behind(&mut self, user: &str, size: u32) -> Rc<Bitmap> {
        let sum = user.bytes().fold(7_usize, |sum, byte| {
            sum.wrapping_mul(31).wrapping_add(byte.into())
        });
        self.behind.take_if(|drawn| drawn.width() != size);
        let new = || {
            let colors = COLORS.get(sum % COLORS.len()).copied();
            let gradient = Gradient::new(colors.unwrap_or(COLORS[0]), 90.0);
            Rc::new(Bitmap::from(Pixels::gradient((size, size), &gradient, &[])))
        };
        self.behind.get_or_insert_with(new).clone()
    }
}

/// Of the first and the last name.
fn initials(name: &str) -> String {
    let mut names = name.split_whitespace();
    let names = [names.next(), names.next_back()];
    let letters = names.into_iter().flatten().filter_map(|n| n.chars().next());
    letters.flat_map(char::to_uppercase).collect()
}

/// In a circle.
fn portrait(person: &Person, rect: Rect, font: &str, letters: &mut Letters, frame: &mut Frame) {
    let radius = rect.width / 2.0;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let size = rect.width as u32;
    let picture = frame.tools.images.portrait(&person.pictures, size);
    if let Portrait::Ready(bitmap) = picture {
        return frame.ops.push(picture_op(bitmap, rect, radius));
    }
    let behind = letters.behind(&person.user, size);
    frame.ops.push(picture_op(behind, rect, radius));
    // They would be there for a moment only
    if matches!(picture, Portrait::Loading) {
        return;
    }
    let text = initials(&person.name);
    let style = Style {
        family: font,
        weight: 600,
        size: rect.width * 0.38,
        color: Color::new(255, 255, 255, 255),
        align: Align::Center,
        shadow: None,
    };
    let fonts = &mut *frame.tools.fonts;
    let text = letters
        .text
        .get(&text, rect.width, f32::MAX, || fonts.draw(&text, &style));
    let at = centered(text, rect);
    frame.ops.push(text_op(text, at, 1.0, None));
}

fn picture_op(bitmap: Rc<Bitmap>, rect: Rect, radius: f32) -> Op {
    Op::Image {
        bitmap,
        rect,
        radius,
        opacity: 1.0,
        clip: None,
    }
}

fn centered(text: &Text, rect: Rect) -> Rect {
    Rect::new(
        rect.x + (rect.width - text.width) / 2.0,
        rect.y + (rect.height - text.height) / 2.0,
        text.width,
        text.height,
    )
    .round()
}

pub fn avatar(avatar: &Avatar, letters: &mut Letters, frame: &mut Frame) -> Option<Click> {
    let person = frame.state.people.get(frame.state.selected)?;
    let scale = frame.size.scale;
    let size = (avatar.size * scale).round();
    let rect = place(avatar.at, size, size, frame.size);
    let border = avatar.border * scale;
    let around = rect.grow(border);
    if let Some(shadow) = avatar.shadow {
        let shadow = shadow_op(shadow, around, around.width / 2.0, scale);
        frame.ops.push(shadow);
    }
    if border > 0.0 {
        frame.ops.push(Op::Box {
            rect: around,
            radius: around.width / 2.0,
            color: Color::new(0, 0, 0, 0),
            // One more, or the background shows through between the two
            border: border + 1.0,
            border_color: avatar.border_color,
        });
    }
    let font = avatar.font.as_ref().unwrap_or(&frame.config.general.font);
    portrait(person, rect, font, letters, frame);
    avatar.on_click.map(|action| Click(around, action))
}

/// Everybody side by side. When it is known who logs in, they come to the middle, and the others go.
#[derive(Default)]
pub struct Row {
    /// The first one that is shown
    first: usize,
    /// The same, on the way there
    sliding: Option<Tween<f32>>,
    /// Whether all are in the middle: 1, or side by side: 0
    together: Option<Tween<f32>>,
    faces: Vec<Face>,
}

#[derive(Default)]
struct Face {
    letters: Letters,
    name: Cached,
    /// As much of the name as there is room for next to others
    short: Cached,
    selected: Option<Tween<f32>>,
}

/// How a `Row` is laid out.
struct Columns {
    /// The middle of all of them, and of the pictures
    middle: (f32, f32),
    step: f32,
    size: f32,
    /// How many are shown
    count: usize,
    top: f32,
    height: f32,
}

impl Columns {
    fn new(users: &Users, frame: &Frame) -> Self {
        let scale = frame.size.scale;
        let (size, step) = ((users.size * scale).round(), users.step * scale);
        #[allow(clippy::cast_precision_loss)]
        let whole = frame.size.width as f32;
        // With room for the arrows
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let most = ((whole - 2.0 * size) / step) as usize;
        let count = users.columns.min(most).max(1).min(frame.state.people.len());
        let height = size + (users.font_size * scale * 1.9).round();
        #[allow(clippy::cast_precision_loss)]
        let all = place(users.at, step * count as f32, height, frame.size);
        Self {
            middle: (all.x + all.width / 2.0, all.y + size / 2.0),
            step,
            size,
            count,
            top: all.y,
            height,
        }
    }
}

impl Row {
    /// Returns whether it is still moving.
    #[allow(clippy::cast_precision_loss)]
    pub fn draw(&mut self, users: &Users, clicks: &mut Vec<Click>, frame: &mut Frame) -> bool {
        let state = frame.state;
        let (people, now) = (state.people.len(), frame.tools.now);
        self.faces.resize_with(people, Face::default);
        if people == 0 {
            return false;
        }
        let columns = Columns::new(users, frame);
        let last = people - columns.count;
        // The selected one is always among them
        self.first = self
            .first
            .min(state.selected)
            .max((state.selected + 1).saturating_sub(columns.count))
            .min(last);
        let animations = &frame.config.animation;
        let first = self.first as f32;
        let sliding = self.sliding.get_or_insert_with(|| Tween::new(first));
        let (first, slides) = sliding.to(first, animations.stages, now);
        let choosing = state.stage == Stage::Choosing;
        let target = if choosing { 0.0 } else { 1.0 };
        let together = self.together.get_or_insert_with(|| Tween::new(target));
        let (together, gathers) = together.to(target, animations.stages, now);
        let apart = 1.0 - together;

        let mut moving = slides || gathers;
        let others = (0..people).filter(|i| *i != state.selected);
        // Whoever is selected comes last, in front of those who go
        for index in others.chain([state.selected]) {
            let (Some(person), Some(face)) = (state.people.get(index), self.faces.get_mut(index))
            else {
                continue;
            };
            let selected = index == state.selected;
            let target = if selected { 1.0 } else { 0.0 };
            let mark = face.selected.get_or_insert_with(|| Tween::new(target));
            let (mark, marks) = mark.to(target, animations.colors, now);
            moving |= marks;
            // How far it is from those that are shown
            let place = index as f32 - first;
            let outside = (-place).max(place - (columns.count - 1) as f32).max(0.0);
            let shown = (1.0 - outside * 2.0).max(0.0);
            let opacity = if selected {
                shown.max(together)
            } else {
                // Gone before they are in the middle
                shown * (1.0 - together * 2.0).max(0.0)
            };
            if opacity <= 0.0 {
                continue;
            }
            let from_middle = (place - (columns.count - 1) as f32 / 2.0) * columns.step * apart;
            let x = (columns.middle.0 + from_middle).round();
            let click = if choosing {
                let left = x - columns.step / 2.0;
                let rect = Rect::new(left, columns.top, columns.step, columns.height);
                (outside <= 0.0).then_some(Click(rect, Action::User(index)))
            } else {
                let left = x - columns.size / 2.0;
                let rect = Rect::new(left, columns.top, columns.size, columns.height);
                (selected && people > 1).then_some(Click(rect, Action::ChooseUser))
            };
            let hovered = click
                .as_ref()
                .is_some_and(|click| frame.is_under_pointer(click.0));
            let look = Look {
                x,
                apart,
                selected: mark * apart,
                hovered,
            };
            let before = frame.ops.len();
            draw_face(users, person, face, &columns, &look, frame);
            if opacity < 1.0 {
                for op in frame.ops.iter_mut().skip(before) {
                    *op = op.clone().faded(opacity);
                }
            }
            clicks.extend(click);
        }
        // To those that aren't shown
        let shown = columns.count;
        for (icon, side, more, look) in [
            (
                Icon::Previous,
                -1.0,
                first,
                self.first.saturating_sub(shown),
            ),
            (
                Icon::Next,
                1.0,
                last as f32 - first,
                (self.first + 2 * shown - 1).min(people - 1),
            ),
        ] {
            let opacity = more.min(1.0) * apart;
            if opacity > 0.0 {
                let click = Click(columns.arrow(side), Action::Look(look));
                draw_arrow(users, icon, click.0, opacity, frame);
                if choosing && more >= 1.0 {
                    clicks.push(click);
                }
            }
        }
        moving
    }
}

impl Columns {
    /// Next to the first one: -1, or the last one: 1.
    #[allow(clippy::cast_precision_loss)]
    fn arrow(&self, side: f32) -> Rect {
        let size = (self.size * 0.5).round();
        let x = self.middle.0 + side * (self.step * self.count as f32 + size) / 2.0;
        Rect::new(x - size / 2.0, self.middle.1 - size / 2.0, size, size).round()
    }
}

fn draw_arrow(users: &Users, icon: Icon, rect: Rect, opacity: f32, frame: &mut Frame) {
    let strong = if frame.is_under_pointer(rect) {
        1.0
    } else {
        0.55
    };
    let color = users.hover_color.fade(opacity * strong);
    frame.ops.push(Op::Box {
        rect,
        radius: rect.width / 2.0,
        color,
        border: 0.0,
        border_color: Gradient::solid(color),
    });
    let icon = icon_op(icon, rect.grow(-rect.width * 0.22), users.color, frame);
    frame.ops.push(icon.faded(opacity));
}

struct Look {
    /// Its middle
    x: f32,
    /// How far they are apart, from 0 to 1
    apart: f32,
    selected: f32,
    hovered: bool,
}

fn draw_face(
    users: &Users,
    person: &Person,
    face: &mut Face,
    columns: &Columns,
    look: &Look,
    frame: &mut Frame,
) {
    let scale = frame.size.scale;
    let font = users.font.as_ref().unwrap_or(&frame.config.general.font);
    let size = columns.size;
    let picture = Rect::new((look.x - size / 2.0).round(), columns.top, size, size);
    if let Some(shadow) = users.shadow {
        let shadow = shadow_op(shadow, picture, size / 2.0, scale);
        frame.ops.push(shadow);
    }
    portrait(person, picture, font, &mut face.letters, frame);
    let hovered = if look.hovered {
        users.hover_color
    } else {
        users.hover_color.fade(0.0)
    };
    let ring = hovered.mix(users.selected_color, look.selected);
    if ring.a > 0.0 {
        let (gap, border) = ((3.0 * scale).round(), 2.5 * scale);
        let around = picture.grow(gap + border);
        frame.ops.push(Op::Box {
            rect: around,
            radius: around.width / 2.0,
            color: Color::new(0, 0, 0, 0),
            border,
            border_color: Gradient::solid(ring),
        });
    }
    if person.present && look.apart > 0.0 {
        let size = (size * 0.3).round();
        let at = Rect::new(
            picture.x + picture.width - size,
            picture.y + picture.height - size,
            size,
            size,
        )
        .round();
        let color = users.mark_color.fade(look.apart);
        frame.ops.push(Op::Box {
            rect: at,
            radius: size / 2.0,
            color,
            border: 0.0,
            border_color: Gradient::solid(color),
        });
        let white = Color::new(255, 255, 255, 255);
        let check = icon_op(Icon::Check, at.grow(-size * 0.16), white, frame);
        frame.ops.push(check.faded(look.apart));
    }

    let style = Style {
        family: font,
        weight: users.weight,
        size: users.font_size * scale,
        color: users.color,
        align: Align::Center,
        shadow: text_shadow(users.shadow, scale),
    };
    let room = columns.step - users.font_size * scale * 0.8;
    let fonts = &mut *frame.tools.fonts;
    let bottom = columns.top + columns.height;
    let ops = &mut *frame.ops;
    let mut write = |text: &Text, opacity: f32| {
        let (left, top) = (look.x - text.width / 2.0, bottom - text.height);
        let rect = Rect::new(left, top, text.width, text.height).round();
        ops.push(text_op(text, rect, opacity, None));
    };
    let name = face.name.get(&person.name, scale, f32::MAX, || {
        fonts.draw(&person.name, &style)
    });
    if name.width <= room {
        return write(name, 1.0);
    }
    if look.apart < 1.0 {
        write(name, 1.0 - look.apart);
    }
    if look.apart > 0.0 {
        let short = face.short.get(&person.name, scale, room, || {
            shortened(&person.name, room, |text| fonts.draw(text, &style))
        });
        write(short, look.apart);
    }
}

/// As much of the beginning as fits.
fn shortened(text: &str, room: f32, mut draw: impl FnMut(&str) -> Text) -> Text {
    let ends: Vec<usize> = text.char_indices().map(|(at, _)| at).collect();
    let mut best = draw("…");
    let (mut fits, mut too_long) = (0, ends.len());
    while too_long - fits > 1 {
        let middle = usize::midpoint(fits, too_long);
        let begin = ends.get(middle).and_then(|end| text.get(..*end));
        let drawn = draw(&format!("{}…", begin.unwrap_or_default().trim_end()));
        if drawn.width <= room {
            (fits, best) = (middle, drawn);
        } else {
            too_long = middle;
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letters() {
        for (name, letters) in [
            ("Alice Liddell", "AL"),
            ("bob", "B"),
            ("Ana Maria de Souza", "AS"),
            ("élodie", "É"),
            ("", ""),
        ] {
            assert_eq!(initials(name), letters);
        }
    }
}
