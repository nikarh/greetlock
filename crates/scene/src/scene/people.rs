//! The pictures of the users, and the list of them.

use std::rc::Rc;

use greetlock_render::text::{Style, Text};
use greetlock_render::{Bitmap, Op, Rect};

use super::{Cached, Click, Frame, Person, icon_op, place, shadow_op, text_op, text_shadow};
use crate::config::{Action, Align, Avatar, Color, Gradient, Icon, Users};
use crate::images::Portrait;

/// Behind the letter of who has no picture.
const COLORS: [Color; 6] = [
    Color::new(94, 92, 230, 255),
    Color::new(191, 90, 242, 255),
    Color::new(255, 100, 130, 255),
    Color::new(48, 158, 120, 255),
    Color::new(64, 130, 220, 255),
    Color::new(172, 142, 104, 255),
];

fn color(user: &str) -> Color {
    let sum = user.bytes().fold(7_usize, |sum, byte| {
        sum.wrapping_mul(31).wrapping_add(byte.into())
    });
    COLORS.get(sum % COLORS.len()).copied().unwrap_or(COLORS[0])
}

/// In a circle.
fn portrait(person: &Person, rect: Rect, font: &str, letter: &mut Cached, frame: &mut Frame) {
    let radius = rect.width / 2.0;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let size = rect.width as u32;
    let picture = frame.tools.images.portrait(&person.pictures, size);
    if let Portrait::Ready(bitmap) = picture {
        return frame.ops.push(picture_op(bitmap, rect, radius));
    }
    frame.ops.push(Op::Box {
        rect,
        radius,
        color: color(&person.user),
        border: 0.0,
        border_color: Gradient::solid(color(&person.user)),
    });
    // It would be there for a moment only
    if matches!(picture, Portrait::Loading) {
        return;
    }
    let text: String = person
        .name
        .chars()
        .take(1)
        .flat_map(char::to_uppercase)
        .collect();
    let style = Style {
        family: font,
        weight: 600,
        size: rect.width * 0.45,
        color: Color::new(255, 255, 255, 255),
        align: Align::Center,
        shadow: None,
    };
    let fonts = &mut *frame.tools.fonts;
    let text = letter.get(&text, rect.width, f32::MAX, || fonts.draw(&text, &style));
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

pub fn avatar(avatar: &Avatar, letter: &mut Cached, frame: &mut Frame) -> Option<Click> {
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
    portrait(person, rect, font, letter, frame);
    avatar.on_click.map(|action| Click(around, action))
}

#[derive(Default)]
pub struct List {
    /// The first one that is shown
    first: usize,
    rows: Vec<Row>,
}

#[derive(Default)]
struct Row {
    letter: Cached,
    name: Cached,
}

impl List {
    pub fn draw(&mut self, users: &Users, clicks: &mut Vec<Click>, frame: &mut Frame) {
        let (state, scale) = (frame.state, frame.size.scale);
        let count = state.people.len();
        let shown = users.rows.clamp(1, count.max(1));
        // The selected one is always among them
        self.first = self
            .first
            .min(state.selected)
            .max((state.selected + 1).saturating_sub(shown))
            .min(count - shown.min(count));
        self.rows.resize_with(count, Row::default);

        #[allow(clippy::cast_precision_loss)]
        let whole = frame.size.width as f32;
        let height = (users.row_height * scale).round();
        #[allow(clippy::cast_precision_loss)]
        let all = place(
            users.at,
            users.width.resolve(whole, scale),
            height * shown as f32,
            frame.size,
        );
        let people = state.people.iter().zip(&mut self.rows).enumerate();
        let mut y = all.y;
        for (index, (person, row)) in people.skip(self.first).take(shown) {
            // A bit of room between two that are marked
            let place = Rect::new(all.x, y, all.width, height);
            let inside = Rect::new(all.x, y + scale, all.width, height - 2.0 * scale);
            y += height;
            let behind = if index == state.selected {
                users.selected_color
            } else if frame.is_under_pointer(place) {
                users.hover_color
            } else {
                Color::new(0, 0, 0, 0)
            };
            if behind.a > 0.0 {
                frame.ops.push(Op::Box {
                    rect: inside,
                    radius: users.radius.resolve(inside.width, inside.height, scale),
                    color: behind,
                    border: 0.0,
                    border_color: Gradient::solid(behind),
                });
            }
            draw_row(users, person, row, place, frame);
            clicks.push(Click(place, Action::User(index)));
        }
    }
}

fn draw_row(users: &Users, person: &Person, row: &mut Row, place: Rect, frame: &mut Frame) {
    let scale = frame.size.scale;
    let font = users.font.as_ref().unwrap_or(&frame.config.general.font);
    let size = (users.size * scale).round();
    let edge = ((place.height - size) / 2.0).round();
    let picture = Rect::new(place.x + edge, place.y + edge, size, size);
    portrait(person, picture, font, &mut row.letter, frame);
    if person.present {
        let size = (users.size * scale * 0.34).round();
        let at = Rect::new(
            picture.x + picture.width - size * 0.92,
            picture.y + picture.height - size * 0.92,
            size,
            size,
        )
        .round();
        frame.ops.push(Op::Box {
            rect: at,
            radius: size / 2.0,
            color: users.mark_color,
            border: 0.0,
            border_color: Gradient::solid(users.mark_color),
        });
        let white = Color::new(255, 255, 255, 255);
        let check = icon_op(Icon::Check, at.grow(-size * 0.12), white, frame);
        frame.ops.push(check);
    }
    let left = picture.x + size + (users.font_size * scale * 0.7).round();
    let room = (place.x + place.width - left - edge).max(1.0);
    let style = Style {
        family: font,
        weight: users.weight,
        size: users.font_size * scale,
        color: users.color,
        align: Align::Left,
        shadow: text_shadow(users.shadow, scale),
    };
    let fonts = &mut *frame.tools.fonts;
    let name = row.name.get(&person.name, scale, room, || {
        fonts.draw(&person.name, &style)
    });
    let y = place.y + (place.height - name.height) / 2.0;
    let rect = Rect::new(left, y, name.width, name.height).round();
    let clip = (name.width > room).then(|| Rect::new(left, place.y, room, place.height));
    frame.ops.push(text_op(name, rect, 1.0, clip));
}
