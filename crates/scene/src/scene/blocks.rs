//! Large digits out of the cells of a terminal, for `blocks` of a label. They are drawn, not written: in many fonts the
//! blocks have gaps between them, or aren't there.

use greetlock_render::{Op, Rect};

use crate::config::Color;

/// From the top, with the left cell as the highest bit.
const ROWS: usize = 5;
/// Of a monospace font, in comparison with the size of the text
const CELL: f32 = 0.6;
/// The line height that all texts have
const LINE: f32 = 1.25;

/// How many cells it is wide, and which are filled.
fn sign(c: char) -> Option<(usize, [u8; ROWS])> {
    Some(match c {
        '0' => (3, [0b111, 0b101, 0b101, 0b101, 0b111]),
        '1' => (3, [0b010, 0b110, 0b010, 0b010, 0b111]),
        '2' => (3, [0b111, 0b001, 0b111, 0b100, 0b111]),
        '3' => (3, [0b111, 0b001, 0b111, 0b001, 0b111]),
        '4' => (3, [0b101, 0b101, 0b111, 0b001, 0b001]),
        '5' => (3, [0b111, 0b100, 0b111, 0b001, 0b111]),
        '6' => (3, [0b111, 0b100, 0b111, 0b101, 0b111]),
        '7' => (3, [0b111, 0b001, 0b001, 0b001, 0b001]),
        '8' => (3, [0b111, 0b101, 0b111, 0b101, 0b111]),
        '9' => (3, [0b111, 0b101, 0b111, 0b001, 0b111]),
        ':' => (1, [0, 1, 0, 1, 0]),
        '.' => (1, [0, 0, 0, 0, 1]),
        '-' => (3, [0, 0, 0b111, 0, 0]),
        ' ' => (1, [0; ROWS]),
        _ => return None,
    })
}

/// How large it is with a text of this size: five lines, and two characters for each cell of a digit.
pub fn size(text: &str, size: f32) -> (f32, f32) {
    let cells: usize = text.chars().filter_map(sign).map(|(w, _)| w + 1).sum();
    let cells = cells.saturating_sub(1);
    (cells as f32 * 2.0 * CELL * size, ROWS as f32 * LINE * size)
}

/// Draws what there are blocks for, from the top left corner of `place`.
pub fn draw(text: &str, size: f32, color: Color, place: Rect, ops: &mut Vec<Op>) {
    let x = |column: usize| (place.x + column as f32 * 2.0 * CELL * size).round();
    let y = |row: usize| (place.y + row as f32 * LINE * size).round();
    let mut left = 0;
    for (width, rows) in text.chars().filter_map(sign) {
        for (row, cells) in rows.into_iter().enumerate() {
            let is_filled = |column: usize| cells >> (width - 1 - column) & 1 == 1;
            let mut column = 0;
            while column < width {
                let from = column;
                while column < width && is_filled(column) {
                    column += 1;
                }
                if column > from {
                    // In one piece, so there is no edge between cells
                    let (start, end) = (x(left + from), x(left + column));
                    let rect = Rect::new(start, y(row), end - start, y(row + 1) - y(row));
                    ops.push(Op::fill(rect, color));
                }
                column += 1;
            }
        }
        left += width + 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_clock() {
        let color = Color::new(255, 255, 255, 255);
        let place = Rect::new(10.0, 20.0, 0.0, 0.0);
        let rects = |text: &str| {
            let mut ops = Vec::new();
            draw(text, 20.0, color, place, &mut ops);
            let rect = |op: &Op| match op {
                Op::Box { rect, .. } => *rect,
                _ => panic!("no box"),
            };
            ops.iter().map(rect).collect::<Vec<_>>()
        };
        // Four digits, a colon and what is between them
        let (width, height) = size("10:05", 20.0);
        assert!((width - 17.0 * 24.0).abs() < 0.01 && (height - 125.0).abs() < 0.01);
        assert!(size("", 20.0).0.abs() < 0.01);
        assert_eq!(
            rects("7")[..2],
            [
                Rect::new(10.0, 20.0, 72.0, 25.0),
                Rect::new(58.0, 45.0, 24.0, 25.0),
            ]
        );
        assert_eq!(rects(":").len(), 2);
        assert_eq!(rects("x"), []);
        let right = rects("10:05")
            .iter()
            .map(|r| r.x + r.width)
            .fold(0.0, f32::max);
        assert!((right - 10.0 - 17.0 * 24.0).abs() < 0.01, "{right}");
    }
}
