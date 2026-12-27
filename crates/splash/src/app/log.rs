//! The journal in place of the splash, for as long as somebody wants to see it.

use std::collections::HashMap;

use greetlock_render::style::{Align, Color, Gradient};
use greetlock_render::text::{Fonts, Style, Text};
use greetlock_render::{Op, Rect};
use greetlock_scene::scene::{Size, State, Status};
use zeroize::Zeroizing;

use crate::journal::Journal;

const SIZE: f32 = 14.0;
const LINE: f32 = 19.0;
const EDGE: f32 = 16.0;
const TEXT: Color = Color::new(200, 200, 200, 255);
const LOUD: Color = Color::new(255, 255, 255, 255);

/// With room for all of it from the start: a text that grows leaves copies behind.
fn asked(prompt: &str, typed: &str) -> Zeroizing<String> {
    let parts = [prompt, ": ", typed];
    let length = parts.iter().map(|part| part.len()).sum();
    let mut text = Zeroizing::new(String::with_capacity(length));
    for part in parts {
        text.push_str(part);
    }
    text
}

/// The lines as they were drawn: a new one moves the others, but doesn't change them.
#[derive(Default)]
pub struct Lines {
    /// By the text and the scale, with the last picture that they were in
    drawn: HashMap<(String, u32), (Text, u64)>,
    pictures: u64,
}

impl Lines {
    /// Each display may show other ones. What wasn't on this many pictures is gone from all of them.
    const PICTURES: u64 = 16;

    fn get(&mut self, text: &str, scale: f32, draw: impl FnOnce() -> Text) -> Text {
        let new = || (draw(), 0);
        let key = (text.to_owned(), scale.to_bits());
        let (text, last) = self.drawn.entry(key).or_insert_with(new);
        *last = self.pictures;
        text.clone()
    }

    fn next_picture(&mut self) {
        let now = self.pictures;
        self.drawn
            .retain(|_, (_, last)| *last + Self::PICTURES > now);
        self.pictures += 1;
    }
}

pub fn draw(
    journal: &Journal,
    state: &State,
    size: Size,
    fonts: &mut Fonts,
    known: &mut Lines,
) -> Vec<Op> {
    known.next_picture();
    let scale = size.scale;
    #[allow(clippy::cast_precision_loss)]
    let (width, height) = (size.width as f32, size.height as f32);
    let screen = Rect::new(0.0, 0.0, width, height);
    let mut ops = vec![Op::fill(screen, Color::new(0, 0, 0, 255))];
    let mut write = |text: &str, y: f32, color: Color, private: bool, keep: bool| {
        if text.trim().is_empty() {
            return;
        }
        let style = Style {
            family: "monospace",
            weight: 400,
            size: SIZE * scale,
            color,
            align: Align::Left,
            shadow: None,
        };
        let drawn = if private {
            fonts.draw_private(text, &style)
        } else if keep {
            known.get(text, scale, || fonts.draw(text, &style))
        } else {
            fonts.draw(text, &style)
        };
        let (w, h) = drawn.bitmap.size();
        ops.push(Op::Image {
            bitmap: drawn.bitmap,
            rect: Rect::new(EDGE * scale - drawn.margin, y - drawn.margin, w, h).round(),
            radius: 0.0,
            opacity: 1.0,
            clip: None,
        });
    };

    // The last line is for the question, whether there is one or not
    let bottom = height - (EDGE + LINE) * scale;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let count = ((bottom / (LINE * scale)) - 1.0).max(0.0) as usize;
    let lines: Vec<&str> = journal.last(count).collect();
    let mut y = bottom;
    for line in lines.iter().rev() {
        y -= LINE * scale;
        write(line, y, TEXT, false, true);
    }
    let field = &state.field;
    let (dots, prompt) = ("•".repeat(field.typed), &state.variables.prompt);
    let typed = field.shown.as_deref().unwrap_or(&dots);
    let question = match field.status {
        _ if field.hidden => "Escape: back",
        Status::Failed => &state.variables.error,
        Status::Checking => "…",
        _ => &asked(prompt, typed),
    };
    let private = field.shown.is_some();
    write(question, bottom + LINE * scale / 2.0, LOUD, private, false);
    let above = Rect::new(0.0, bottom, width, scale.max(1.0)).round();
    ops.push(Op::Box {
        rect: above,
        radius: 0.0,
        color: Color::new(80, 80, 80, 255),
        border: 0.0,
        border_color: Gradient::solid(TEXT),
    });
    ops
}
