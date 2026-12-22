//! How far the text of buttons beside a notch moves so that it is in the middle of them.
//!
//! The session lays titles out in whole rows, so one line in a button of two rows is in the upper
//! one. The window also stretches the first and last row to the edges of the notch's band. Only
//! the window knows where the middle is in pixels.
use crate::emulation::terminal::TerminalState;
use crate::render::scene::bevel::is_arrow;
use crate::render::scene::glyphs::is_invisible;
use crate::render::scene::runs::region_of;
use crate::render::scene::RowPlace;
use crate::text::font::TextSpan;
use std::ops::{Range, RangeInclusive};

/// How far down the text of each cell moves, for the rows that have a [`RowPlace::slot`].
#[derive(Debug, Default)]
pub(super) struct Centering {
    first: usize,
    cols: usize,
    moves: Vec<i32>,
}

struct Button {
    rows: RangeInclusive<usize>,
    cols: Range<usize>,
    region: Option<usize>,
}

impl Centering {
    pub(super) fn of(state: &TerminalState, places: &[RowPlace], text: TextSpan) -> Self {
        let size = state.size();
        let mut rows: Vec<_> = places
            .iter()
            .filter(|place| place.slot.is_some() && place.row < size.rows)
            .collect();
        rows.sort_by_key(|place| place.row);
        rows.dedup_by_key(|place| place.row);
        let Some(first) = rows.first().map(|place| place.row) else {
            return Self::default();
        };
        let count = rows
            .iter()
            .enumerate()
            .take_while(|(index, place)| place.row == first + index)
            .count();
        rows.truncate(count);

        let mut buttons = buttons(state, first..first + rows.len());
        // The others are lower than the buttons beside them, such as the name of a layout.
        let tallest: Vec<_> = buttons
            .iter()
            .map(|button| (button.rows.clone(), button.region))
            .collect();
        buttons.retain(|button| {
            !tallest.iter().any(|(rows, region)| {
                *region == button.region
                    && *rows != button.rows
                    && rows.contains(button.rows.start())
                    && rows.contains(button.rows.end())
            })
        });

        let mut centering = Self {
            first,
            cols: size.cols,
            moves: vec![0; rows.len() * size.cols],
        };
        for button in &buttons {
            let face = state.screen().cell(*button.rows.start(), button.cols.start);
            let shows = |row, col| {
                has_glyph(state, row, col) || !same_background(state.screen().cell(row, col), face)
            };
            centering.center(&rows, text, &button.rows, &button.cols, shows);
        }

        // Text beside the buttons, such as the session's name, stays in line with theirs.
        let mut strips: Vec<_> = buttons
            .iter()
            .filter_map(|button| Some((button.rows.clone(), button.region?)))
            .collect();
        strips.sort_by_key(|(rows, region)| (*rows.start(), *rows.end(), *region));
        strips.dedup();
        for (strip, region) in strips {
            let beside = |col: usize| {
                region_of(state.geometry(), *strip.start(), col) == Some(region)
                    && !buttons
                        .iter()
                        .any(|button| button.rows == strip && button.cols.contains(&col))
            };
            let mut col = 0;
            while col < size.cols {
                let end = (col..size.cols)
                    .find(|col| !beside(*col))
                    .unwrap_or(size.cols);
                let cols = col..end;
                let lower_button = strip.clone().any(|row| {
                    cols.clone()
                        .any(|col| state.screen().cell(row, col).button().is_some())
                });
                if !lower_button {
                    centering.center(&rows, text, &strip, &cols, |row, col| {
                        has_glyph(state, row, col)
                    });
                }
                col = end + 1;
            }
        }
        for (index, place) in rows.iter().enumerate() {
            for col in (0..size.cols).filter(|col| is_end(state, place.row, *col)) {
                centering.moves[index * size.cols + col] = 0;
            }
        }
        centering
    }

    /// Moves the lines in these cells to the middle of the rows, as far as nothing of their letters
    /// is cut off: the window shows each row only in its slot.
    fn center(
        &mut self,
        places: &[&RowPlace],
        text: TextSpan,
        rows: &RangeInclusive<usize>,
        cols: &Range<usize>,
        shows: impl Fn(usize, usize) -> bool,
    ) {
        let mut lines = rows
            .clone()
            .filter(|row| cols.clone().any(|col| shows(*row, col)));
        let Some(first) = lines.next() else {
            return;
        };
        let last = lines.next_back().unwrap_or(first);
        let place = |row: usize| places.get(row - self.first);
        let (Some(top), Some(bottom), Some(first), Some(last)) = (
            place(*rows.start()),
            place(*rows.end()),
            place(first),
            place(last),
        ) else {
            return;
        };
        let (Some(top_slot), Some(bottom_slot)) = (&top.slot, &bottom.slot) else {
            return;
        };
        let letters = first.cell + text.top as i32..last.cell + (text.top + text.height) as i32;
        let (least, most) = (
            top_slot.start - letters.start,
            bottom_slot.end - letters.end,
        );
        if least > most {
            return;
        }
        let above = letters.start - top.span.start;
        let below = bottom.span.end - letters.end;
        // Half a pixel is not worth a move.
        let down = ((below - above) / 2).clamp(least, most);
        for row in rows.clone() {
            let start = (row - self.first) * self.cols;
            self.moves[start + cols.start..start + cols.end].fill(down);
        }
    }

    pub(super) fn at(&self, row: usize, col: usize) -> i32 {
        row.checked_sub(self.first)
            .filter(|_| col < self.cols)
            .and_then(|row| self.moves.get(row * self.cols + col))
            .copied()
            .unwrap_or(0)
    }

    pub(super) fn moves_row(&self, row: usize) -> bool {
        (0..self.cols).any(|col| self.at(row, col) != 0)
    }
}

/// The buttons that start in these rows.
fn buttons(state: &TerminalState, rows: Range<usize>) -> Vec<Button> {
    let cols = state.size().cols;
    let mark = |row, col| state.screen().cell(row, col).button();
    let mut buttons = Vec::new();
    for row in rows.clone() {
        let mut col = 0;
        while col < cols {
            let start = col;
            let button = mark(row, start);
            col = (start + 1..cols)
                .find(|col| mark(row, *col) != button)
                .unwrap_or(cols);
            if button.is_none_or(|button| button.joined) {
                continue;
            }
            let last = (row + 1..rows.end)
                .take_while(|row| mark(*row, start).is_some_and(|below| below.joined))
                .last()
                .unwrap_or(row);
            buttons.push(Button {
                rows: row..=last,
                cols: start..col,
                region: region_of(state.geometry(), row, start),
            });
        }
    }
    buttons
}

/// Whether a cell shows the arrow a button starts or ends with. It is as high as its row and would
/// be cut off at one end if it moved.
fn is_end(state: &TerminalState, row: usize, col: usize) -> bool {
    let mark = |col| state.screen().cell(row, col).button();
    let before = col.checked_sub(1).and_then(mark);
    is_arrow(state, row, col) && mark(col) != before
}

/// The first cell of the button a cell is part of, which has the color of the button's face. Other
/// cells are their own.
pub(super) fn face_of(state: &TerminalState, row: usize, col: usize) -> (usize, usize) {
    let mark = |row, col| state.screen().cell(row, col).button();
    if mark(row, col).is_none() {
        return (row, col);
    }
    let mut top = row;
    while top > 0 && mark(top, col).is_some_and(|mark| mark.joined) && mark(top - 1, col).is_some()
    {
        top -= 1;
    }
    let button = mark(top, col);
    let mut left = col;
    while left > 0 && mark(top, left - 1) == button {
        left -= 1;
    }
    (top, left)
}

pub(super) fn same_background(
    cell: yinz_types::structured_render::WireCell,
    other: yinz_types::structured_render::WireCell,
) -> bool {
    use yinz_types::structured_render::ATTR_REVERSE;
    let color = |cell: yinz_types::structured_render::WireCell| {
        if cell.has(ATTR_REVERSE) {
            cell.fg
        } else {
            cell.bg
        }
    };
    color(cell) == color(other)
}

fn has_glyph(state: &TerminalState, row: usize, col: usize) -> bool {
    let cell = state.screen().cell(row, col);
    cell.cluster_id().is_some()
        || state.screen().cluster_at(row, col).is_some()
        || !is_invisible(cell.character())
}

#[cfg(test)]
#[path = "unit/centering.rs"]
mod tests;
