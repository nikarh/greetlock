//! The journal in place of the splash, for as long as somebody wants to see it.

use greetlock_render::style::{Align, Color, Gradient};
use greetlock_render::text::{Fonts, Style};
use greetlock_render::{Op, Rect};
use greetlock_scene::scene::{Size, State};

use crate::journal::Journal;

const SIZE: f32 = 14.0;
const LINE: f32 = 19.0;
const EDGE: f32 = 16.0;
const TEXT: Color = Color::new(200, 200, 200, 255);
const LOUD: Color = Color::new(255, 255, 255, 255);

pub fn draw(journal: &Journal, state: &State, size: Size, fonts: &mut Fonts) -> Vec<Op> {
    let scale = size.scale;
    #[allow(clippy::cast_precision_loss)]
    let (width, height) = (size.width as f32, size.height as f32);
    let screen = Rect::new(0.0, 0.0, width, height);
    let mut ops = vec![Op::fill(screen, Color::new(0, 0, 0, 255))];
    let mut write = |text: &str, y: f32, color: Color| {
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
        let drawn = fonts.draw(text, &style);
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
        write(line, y, TEXT);
    }
    let field = &state.field;
    let question = if field.hidden {
        "Escape: back".to_owned()
    } else {
        let typed = match &field.shown {
            Some(shown) => shown.clone(),
            None => "•".repeat(field.typed),
        };
        let wrong = &state.variables.error;
        match field.status {
            greetlock_scene::scene::Status::Failed => wrong.clone(),
            greetlock_scene::scene::Status::Checking => "…".into(),
            _ => format!("{}: {typed}", state.variables.prompt),
        }
    };
    write(&question, bottom + LINE * scale / 2.0, LOUD);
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
