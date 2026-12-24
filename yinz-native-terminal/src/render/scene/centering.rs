//! How far the text of buttons beside a notch moves so that it is in the middle of them.
//!
//! The session lays titles out in whole rows, so one line in a button of two rows is in the upper
//! one. The window also stretches the first and last row to the edges of the notch's band. Only
//! the window knows where the middle is in pixels.
use crate::emulation::terminal::TerminalState;
use crate::render::scene::bevel::is_arrow;
use crate::render::scene::glyphs::is_invisible;
use crate::render::scene::{RowPlace, WHOLE_GRID};
use crate::text::font::TextSpan;
use std::ops::{Range, RangeInclusive};
use yinz_types::structured_render::{WireCell, WireColor, ATTR_REVERSE};

/// How far down the text of each cell moves, for the rows that have a [`RowPlace::slot`].
#[derive(Debug, Default)]
pub(super) struct Centering {
    first: usize,
    cols: usize,
    moves: Vec<i32>,
    /// What [`faces_in`] says of these rows.
    faces: Vec<Vec<(usize, usize)>>,
}

struct Button {
    rows: RangeInclusive<usize>,
    cols: Range<usize>,
    pane: Option<PanePart>,
}

/// What [`faces_in`] finds in the part of a pane that is in its rows.
struct Colors {
    pane: PanePart,
    has_buttons: bool,
    /// The colors beside the buttons, each as a cell that has it, and how many cells do.
    beside: Vec<(WireCell, usize)>,
}

/// A pane's content or its frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct PanePart {
    index: usize,
    pub(super) content: bool,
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
            .map(|button| (button.rows.clone(), button.pane))
            .collect();
        buttons.retain(|button| {
            !tallest.iter().any(|(rows, pane)| {
                *pane == button.pane
                    && *rows != button.rows
                    && rows.contains(button.rows.start())
                    && rows.contains(button.rows.end())
            })
        });

        let mut centering = Self {
            first,
            cols: size.cols,
            moves: vec![0; rows.len() * size.cols],
            faces: faces_in(state, first..first + rows.len()),
        };
        for button in &buttons {
            let face = state.screen().cell(*button.rows.start(), button.cols.start);
            centering.center(state, &rows, text, &button.rows, &button.cols, Some(face));
        }

        // Text beside the buttons, such as the session's name, stays in line with theirs.
        let mut strips: Vec<_> = buttons
            .iter()
            .filter_map(|button| Some((button.rows.clone(), button.pane?)))
            .collect();
        strips.sort_by_key(|(rows, pane)| (*rows.start(), *rows.end(), *pane));
        strips.dedup();
        let beside = |(strip, pane): &(RangeInclusive<usize>, PanePart), col: usize| {
            pane_at(state, *strip.start(), col) == Some(*pane)
                && !buttons
                    .iter()
                    .any(|button| button.rows == *strip && button.cols.contains(&col))
        };
        // A lower button keeps its row, and so does the text next to it. The text also must not run
        // into a pane that covers a row below it.
        let stays = |rows: &RangeInclusive<usize>, cols: &Range<usize>, pane| {
            rows.clone().any(|row| {
                cols.clone().any(|col| {
                    state.screen().cell(row, col).button().is_some()
                        || pane_at(state, row, col) != Some(pane)
                })
            })
        };
        for strip in &strips {
            let (rows_of_strip, pane) = strip;
            for cols in runs(size.cols, |col| beside(strip, col)) {
                if !stays(rows_of_strip, &cols, *pane) {
                    centering.center(state, &rows, text, rows_of_strip, &cols, None);
                }
            }
        }

        // Two lines can span the groups and the tabs below them, such as the names. They are laid out
        // around the middle of both, so they do not follow the titles of either.
        for lower in &strips {
            let (below, pane) = lower;
            let upper = strips
                .iter()
                .find(|(above, other)| other == pane && above.end() + 1 == *below.start());
            let Some(upper) = upper else {
                continue;
            };
            let both = *upper.0.start()..=*below.end();
            for cols in runs(size.cols, |col| beside(upper, col) && beside(lower, col)) {
                let spans = below
                    .clone()
                    .any(|row| cols.clone().any(|col| has_glyph(state, row, col)));
                if !spans {
                    continue;
                }
                centering.stay(&both, &cols);
                if !stays(&both, &cols, *pane) {
                    centering.center(state, &rows, text, &both, &cols, None);
                }
            }
        }
        centering
    }

    /// Leaves the text of these cells in its rows.
    fn stay(&mut self, rows: &RangeInclusive<usize>, cols: &Range<usize>) {
        for row in rows.clone() {
            let start = (row - self.first) * self.cols;
            self.moves[start + cols.start..start + cols.end].fill(0);
        }
    }

    /// Moves the lines in these cells to the middle of the rows, as far as nothing of their letters
    /// is cut off: the window shows each row only in its [`RowPlace::slot`]. On a button, what is
    /// not in the color of its `face` is a part of a line too.
    fn center(
        &mut self,
        state: &TerminalState,
        places: &[&RowPlace],
        text: TextSpan,
        rows: &RangeInclusive<usize>,
        cols: &Range<usize>,
        face: Option<WireCell>,
    ) {
        let cell = |row, col| state.screen().cell(row, col);
        let shows = |row, col| {
            has_glyph(state, row, col)
                || face.is_some_and(|face| !same_background(cell(row, col), face))
        };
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
        // The borders in a single row, as of an entry in a stack, go on in the rows beside it, which
        // move differently.
        let single = rows.start() == rows.end();
        for row in rows.clone() {
            for col in cols.clone() {
                let border =
                    single && matches!(cell(row, col).character(), '\u{2500}'..='\u{257f}');
                if !border && !is_end(state, row, col) {
                    self.moves[(row - self.first) * self.cols + col] = down;
                }
            }
        }
    }

    /// The cells with the colors around the text of a row, as from [`faces_in`].
    pub(super) fn faces(&self, state: &TerminalState, row: usize) -> Vec<(usize, usize)> {
        let known = row
            .checked_sub(self.first)
            .and_then(|row| self.faces.get(row));
        known.cloned().unwrap_or_else(|| faces_of(state, row))
    }

    pub(super) fn at(&self, row: usize, col: usize) -> i32 {
        row.checked_sub(self.first)
            .filter(|_| col < self.cols)
            .and_then(|row| self.moves.get(row * self.cols + col))
            .copied()
            .unwrap_or(0)
    }

    /// Whether a row has cells that move into another one, which is `below` it by this much.
    pub(super) fn reaches(&self, row: usize, below: i32, height: u32) -> bool {
        (0..self.cols).any(|col| {
            let down = self.at(row, col);
            down != 0 && (down - below).unsigned_abs() < height
        })
    }

    /// The row whose text shows at `y` in the column of a cell, which is not always the cell's own
    /// row if the text moves. Beyond the lines that move with it, it is the nearest of them. `y` is
    /// measured as in the places.
    pub(super) fn text_row(
        &self,
        places: &[RowPlace],
        (row, col): (usize, usize),
        y: i32,
    ) -> usize {
        let down = self.at(row, col);
        if down == 0 {
            return row;
        }
        let y = y - down;
        places
            .iter()
            .filter(|place| self.at(place.row, col) == down)
            .filter_map(|place| Some((place.row, place.slot.as_ref()?)))
            .min_by_key(|(_, slot)| (slot.start - y).max(y - slot.end + 1).max(0))
            .map_or(row, |(row, _)| row)
    }
}

/// The longest ranges of columns that are all `inside`.
fn runs(cols: usize, inside: impl Fn(usize) -> bool) -> Vec<Range<usize>> {
    let mut runs: Vec<Range<usize>> = Vec::new();
    for col in (0..cols).filter(|col| inside(*col)) {
        match runs.last_mut() {
            Some(run) if run.end == col => run.end += 1,
            _ => runs.push(col..col + 1),
        }
    }
    runs
}

/// The topmost pane at a cell. Until the session says where its panes are, the whole grid is the
/// content of one.
pub(super) fn pane_at(state: &TerminalState, row: usize, col: usize) -> Option<PanePart> {
    let panes = &state.geometry().panes;
    if panes.is_empty() {
        return Some(PanePart {
            index: WHOLE_GRID,
            content: true,
        });
    }
    let (x, y) = (u16::try_from(col).ok()?, u16::try_from(row).ok()?);
    let index = panes.iter().rposition(|pane| pane.contains(x, y))?;
    Some(PanePart {
        index,
        content: panes[index].content_contains(x, y),
    })
}

/// The buttons that start in these rows. One ends above the first row in which it does not go on in
/// all its columns: a pane covers a part of it there, and its text must not run into that pane.
fn buttons(state: &TerminalState, rows: Range<usize>) -> Vec<Button> {
    let cols = state.size().cols;
    let mark = |row, col| state.screen().cell(row, col).button();
    let mut buttons = Vec::new();
    for row in rows.clone() {
        let mut col = 0;
        while col < cols {
            let start = col;
            let (button, pane) = (mark(row, start), pane_at(state, row, start));
            col = (start + 1..cols)
                .find(|col| mark(row, *col) != button || pane_at(state, row, *col) != pane)
                .unwrap_or(cols);
            if button.is_none_or(|button| button.joined) {
                continue;
            }
            let cols = start..col;
            let last = (row + 1..rows.end)
                .take_while(|row| {
                    let mut marks = cols.clone().map(|col| mark(*row, col));
                    marks.all(|mark| mark.is_some_and(|mark| mark.joined))
                })
                .last()
                .unwrap_or(row);
            buttons.push(Button {
                rows: row..=last,
                cols,
                pane,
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

/// For each cell of a row, the first cell of the button it is part of, which has the color of the
/// button's face. Other cells are their own.
pub(super) fn faces_of(state: &TerminalState, row: usize) -> Vec<(usize, usize)> {
    let mark = |row, col| state.screen().cell(row, col).button();
    let cols = state.size().cols;
    let mut faces: Vec<(usize, usize)> = Vec::with_capacity(cols);
    for col in 0..cols {
        let mut top = row;
        while top > 0
            && mark(top, col).is_some_and(|mark| mark.joined)
            && mark(top - 1, col).is_some()
        {
            top -= 1;
        }
        let button = mark(top, col);
        let left = match faces.last() {
            _ if button.is_none() => col,
            // The window asks for every frame, so this must not walk back through a wide button
            // from each of its cells.
            Some((above, left)) if *above == top && mark(top, col - 1) == button => *left,
            _ => (0..col)
                .rev()
                .take_while(|left| mark(top, *left) == button)
                .last()
                .unwrap_or(col),
        };
        faces.push((top, left));
    }
    faces
}

/// [`faces_of`] rows that centre their text. Beside the buttons, a line can have a part in a color of
/// its own, such as the name of a layout. That part is only as high as its row and moves with the
/// line, so its face is a cell above or below it that has the color of the bar. A color in all rows of
/// a column is the bar's there. So is that of a row with nothing in the bar's color beside its buttons,
/// such as a second line of a plugin.
pub(super) fn faces_in(state: &TerminalState, rows: Range<usize>) -> Vec<Vec<(usize, usize)>> {
    let mut faces: Vec<_> = rows.clone().map(|row| faces_of(state, row)).collect();
    if rows.len() < 2 {
        return faces;
    }
    let cell = |row, col| state.screen().cell(row, col);
    let mut panes: Vec<Colors> = Vec::new();
    let mut plain = Vec::new();
    for row in rows.clone() {
        for col in 0..state.size().cols {
            let Some(pane) = pane_at(state, row, col) else {
                continue;
            };
            let index = panes.iter().position(|colors| colors.pane == pane);
            let index = index.unwrap_or_else(|| {
                panes.push(Colors {
                    pane,
                    has_buttons: false,
                    beside: Vec::new(),
                });
                panes.len() - 1
            });
            let colors = &mut panes[index];
            let cell = cell(row, col);
            if cell.button().is_some() {
                colors.has_buttons = true;
                continue;
            }
            plain.push((row, col, index));
            match colors
                .beside
                .iter_mut()
                .find(|(other, _)| same_background(*other, cell))
            {
                Some((_, count)) => *count += 1,
                None => colors.beside.push((cell, 1)),
            }
        }
    }
    // Of colors that are equally common, the first.
    let bars: Vec<_> = panes
        .iter()
        .map(|colors| {
            let most = colors.beside.iter().rev().max_by_key(|(_, count)| *count);
            most.filter(|_| colors.has_buttons).map(|(cell, _)| *cell)
        })
        .collect();
    let mut in_bar_color = vec![vec![false; panes.len()]; rows.len()];
    for (row, col, index) in &plain {
        if bars[*index].is_some_and(|bar| same_background(cell(*row, *col), bar)) {
            in_bar_color[*row - rows.start][*index] = true;
        }
    }
    for (row, col, index) in plain {
        let Some(bar) = bars[index].filter(|bar| !same_background(cell(row, col), *bar)) else {
            continue;
        };
        if !in_bar_color[row - rows.start][index] {
            continue;
        }
        let around = rows.clone().find(|other| {
            let other_cell = cell(*other, col);
            other_cell.button().is_none()
                && same_background(other_cell, bar)
                && pane_at(state, *other, col) == Some(panes[index].pane)
        });
        if let Some(around) = around {
            faces[row - rows.start][col] = (around, col);
        }
    }
    faces
}

pub(super) fn same_background(cell: WireCell, other: WireCell) -> bool {
    let color = |cell: WireCell| {
        let reversed = cell.has(ATTR_REVERSE);
        let color = if reversed { cell.fg } else { cell.bg };
        // The default color of text and that of its background have the same value.
        let text = reversed && WireColor::unpack(color) == WireColor::Default;
        (color, text)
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
