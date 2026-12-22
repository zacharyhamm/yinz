//! The light and dark edges that make the server's marked cells look like buttons.
use crate::emulation::color::{Paints, Srgb};
use crate::emulation::screen_buffer::TermSize;
use crate::emulation::terminal::TerminalState;
use crate::render::scene::centering::face_of;
use crate::render::scene::{paint_of, row_span, Margins, Rect, RowContext, RowScene};
use crate::text::font::CellMetrics;
use std::ops::Range;
use yinz_types::structured_render::WireColor;

use super::RowCell;

/// Where a row is that the window places itself, and the space its colours cover. That can be more
/// than the row's cells, or less if the row shows only a part of them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RowPlace {
    pub row: usize,
    /// The y of the top of the row's cells, which can be above what shows of them.
    pub cell: i32,
    pub span: Range<i32>,
    /// The pixels before the first cell.
    pub left: u32,
    /// The pixels after the last cell, or how much of that cell is cut off, as a negative number.
    pub right: i32,
    /// The pixels that show the row's own cells, if the text of its buttons is centred in them.
    pub slot: Option<Range<i32>>,
}

/// Centres the text of the buttons in rows that [`row_places`] placed with this pitch and crop.
pub fn centred(mut places: Vec<RowPlace>, (pitch, crop): (u32, u32)) -> Vec<RowPlace> {
    for place in &mut places {
        let top = place.cell + crop as i32;
        place.slot = Some(top..top + pitch as i32);
    }
    places
}

/// The places of rows drawn `pitch` apart from `first_row`, each without the `crop` pixels at the
/// top of its cells. `span` is what they fill together, as in [`super::band_rects`].
pub fn row_places(
    rows: Range<usize>,
    first_row: i32,
    (pitch, crop): (u32, u32),
    span: Range<i32>,
    (left, right): (u32, i32),
) -> Vec<RowPlace> {
    rows.clone()
        .map(|row| RowPlace {
            row,
            cell: first_row + (row - rows.start) as i32 * pitch as i32 - crop as i32,
            span: row_span(&rows, row, first_row, pitch as i32, &span),
            left,
            right,
            slot: None,
        })
        .collect()
}

/// The places of a whole grid's rows from `first` on whose colours continue into `margins`, as in
/// [`super::padding_rects`]. The rows above `first` are placed elsewhere.
pub fn margin_places(
    size: TermSize,
    first: usize,
    metrics: CellMetrics,
    margins: Margins,
) -> Vec<RowPlace> {
    let y = |row: usize| (row as u32 * metrics.height) as i32;
    let top = if first == 0 { margins.top as i32 } else { 0 };
    let mut places = row_places(
        first..size.rows,
        y(first),
        (metrics.height, 0),
        y(first) - top..y(size.rows) + margins.bottom as i32,
        (margins.left, margins.right as i32),
    );
    places.retain(|place| {
        (place.left, place.right) != (0, 0) || place.span != (y(place.row)..y(place.row + 1))
    });
    places
}

/// The light and dark shade of a face, by the rules of Tk's 3D borders. Very dark and very light
/// faces get two lighter or two darker shades, so that both edges stand out from them.
pub(super) fn shades(face: Srgb) -> (Srgb, Srgb) {
    let [r, g, b] = face.map(u32::from);
    // Half of red, all of green and 0.28 of blue, squared, against 5% of white.
    let very_dark = r * r * 50 + g * g * 100 + b * b * 28 < 255 * 255 * 5;
    let dark = |c: u32| {
        if very_dark {
            (255 + 3 * c) / 4
        } else {
            c * 60 / 100
        }
    };
    let light = |c: u32| {
        if g * 100 > 255 * 95 {
            c * 90 / 100
        } else {
            (c * 14 / 10).min(255).max(u32::midpoint(255, c))
        }
    };
    (
        [r, g, b].map(|c| light(c) as u8),
        [r, g, b].map(|c| dark(c) as u8),
    )
}

/// Whether a cell shows an arrow. A tab that joins the group above it hides its first arrow in its
/// own colour, which leaves that side without an end.
pub(super) fn is_arrow(state: &TerminalState, row: usize, col: usize) -> bool {
    let cell = state.screen().cell(row, col);
    let hidden = cell.fg == cell.bg && WireColor::unpack(cell.fg) != WireColor::Default;
    matches!(cell.character(), '\u{e0b0}'..='\u{e0b3}') && !hidden
}

/// Whether a row has any cell of a button.
pub(crate) fn has_buttons(state: &TerminalState, row: usize) -> bool {
    (0..state.size().cols).any(|col| state.screen().cell(row, col).button().is_some())
}

/// Adds the edges of the buttons in one row, whose colours cover `span` and go `left` and `right`
/// of its cells. `face` is the colour of a column's cell, or `None` if it is not drawn.
fn push_edges(
    out: &mut Vec<Rect>,
    state: &TerminalState,
    metrics: CellMetrics,
    row: usize,
    span: Range<i32>,
    (left, right): (u32, i32),
    face: impl Fn(usize) -> Option<Srgb>,
) {
    let size = state.size();
    let height = (span.end - span.start).max(0) as u32;
    let stroke = metrics.stroke.min(height / 4).min(metrics.width / 4).max(1);
    if height <= 2 * stroke {
        return;
    }
    let button = |row: usize, col: Option<usize>| {
        let col = col.filter(|col| *col < size.cols && row < size.rows)?;
        state.screen().cell(row, col).button()
    };
    // The rects of the line along the top and along the bottom, to continue in the next column.
    let mut lines: [Option<usize>; 2] = [None, None];
    for col in 0..size.cols {
        let Some((mark, face)) = button(row, Some(col)).zip(face(col)) else {
            continue;
        };
        let (light, dark) = shades(face);
        let (upper, lower) = if mark.pressed {
            (dark, light)
        } else {
            (light, dark)
        };
        let from = match col {
            0 => -(left as i32),
            _ => (col as u32 * metrics.width) as i32,
        };
        let mut to = ((col as u32 + 1) * metrics.width) as i32;
        if col + 1 == size.cols {
            to += right;
        }
        let ends_below = !button(row + 1, Some(col)).is_some_and(|below| below.joined);
        let sides = [
            (!mark.joined, span.start, upper),
            (ends_below, span.end - stroke as i32, lower),
        ];
        for (line, (shown, y, color)) in lines.iter_mut().zip(sides) {
            if !shown {
                continue;
            }
            if let Some(rect) = line.and_then(|index| out.get_mut(index))
                && rect.color == color
                && rect.x + rect.width as i32 == from
            {
                rect.width = (to - rect.x) as u32;
                continue;
            }
            *line = Some(out.len());
            out.push(Rect {
                x: from,
                y,
                width: (to - from) as u32,
                height: stroke,
                color,
            });
        }
        // An arrow already ends the button on its side. One on the face of the next button is that
        // button's.
        let next = button(row, Some(col + 1));
        let starts = button(row, col.checked_sub(1)) != Some(mark) && !is_arrow(state, row, col);
        let ends = next != Some(mark)
            && !(next.is_none() && col + 1 < size.cols && is_arrow(state, row, col + 1));
        for (shown, x, color) in [(starts, from, upper), (ends, to - stroke as i32, lower)] {
            if shown {
                out.push(Rect {
                    x,
                    y: span.start,
                    width: stroke,
                    height,
                    color,
                });
            }
        }
    }
}

/// Adds the edges of a scene row's buttons, over the backgrounds of its cells. The parts outside
/// the cells are left to [`placed_edges`]: below a notch band, the row would show them again at
/// its place in the grid.
pub(super) fn push_row_edges(
    out: &mut RowScene,
    context: &RowContext<'_>,
    cells: &[RowCell],
    row: usize,
) {
    if !context.button_edges {
        return;
    }
    let places = context.places;
    let origin = (row as u32 * context.metrics.height) as i32;
    let (span, around) = match places.iter().find(|place| place.row == row) {
        Some(place) => (
            place.span.start - place.cell..place.span.end - place.cell,
            (place.left, place.right),
        ),
        None => (0..context.metrics.height as i32, (0, 0)),
    };
    let mut edges = Vec::new();
    push_edges(
        &mut edges,
        context.state,
        context.metrics,
        row,
        origin + span.start..origin + span.end,
        around,
        |col| (!cells[col].held).then_some(cells[col].paint.background),
    );
    let width = (context.size.cols as u32 * context.metrics.width) as i32;
    let bottom = origin + context.metrics.height as i32;
    out.rects.extend(edges.into_iter().filter_map(|rect| {
        let x = rect.x.max(0);
        let y = rect.y.max(origin);
        let right = (rect.x + rect.width as i32).min(width);
        let end = (rect.y + rect.height as i32).min(bottom);
        (x < right && y < end).then_some(Rect {
            x,
            y,
            width: (right - x) as u32,
            height: (end - y) as u32,
            ..rect
        })
    }));
}

/// The edges of the buttons in placed rows, for the space around the rows. The rows draw the parts
/// over their own cells themselves.
pub fn placed_edges(
    state: &TerminalState,
    paints: &Paints,
    metrics: CellMetrics,
    places: &[RowPlace],
) -> Vec<Rect> {
    let mut rects = Vec::new();
    for place in places.iter().filter(|place| place.row < state.size().rows) {
        push_edges(
            &mut rects,
            state,
            metrics,
            place.row,
            place.span.clone(),
            (place.left, place.right),
            |col| {
                // What a centred title has in another colour moves with it.
                let (row, col) = match place.slot {
                    Some(_) => face_of(state, place.row, col),
                    None => (place.row, col),
                };
                let cell = state.screen().cell(row, col);
                let occupancy = state.occupancy(row, col);
                Some(paint_of(cell, occupancy, paints, None).background)
            },
        );
    }
    rects
}

#[cfg(test)]
#[path = "unit/bevel.rs"]
mod tests;
