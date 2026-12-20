use crate::emulation::color::{Paints, Srgb};
use crate::emulation::terminal::TerminalState;
use crate::render::scene::paint_of;
use crate::render::scene::shows_window_background;
use crate::render::scene::Rect;
use crate::render::scene::Transparency;
use crate::text::font::CellMetrics;
use yinz_types::structured_render::ATTR_REVERSE;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Margins {
    pub left: u32,
    pub top: u32,
    pub right: u32,
    pub bottom: u32,
}

/// The colour that continues the cell at `row`, `col` into the padding, or
/// `None` where the window background already shows the same thing.
fn edge_fill(
    state: &TerminalState,
    paints: &Paints,
    transparency: Transparency,
    row: usize,
    col: usize,
) -> Option<Srgb> {
    let cell = state.screen().cell(row, col);
    let paint = paint_of(cell, state.occupancy(row, col), paints, None);
    let explicit = cell.has(ATTR_REVERSE) || !shows_window_background(cell, paints);
    let fills = if transparency.see_through_background() {
        explicit
    } else {
        paint.background != paints.background
    };
    fills.then_some(paint.background)
}

/// Fills notch mode's band with the colours of its `rows` top rows, column by column,
/// whatever the padding colour mode. The band spans from the window top, `margins.top`
/// above the grid origin, down to the bottom of its last row's slot at that origin; `left`
/// and `right` extend it to the window edges. The renderer draws the rows themselves centred
/// in the band, over this fill: the first one's colours reach up to the window top and the
/// last one's down to the band's bottom.
pub fn band_rects(
    state: &TerminalState,
    paints: &Paints,
    metrics: CellMetrics,
    transparency: Transparency,
    margins: Margins,
    rows: usize,
) -> Vec<Rect> {
    let size = state.size();
    let rows = rows.min(size.rows);
    if rows == 0 || size.cols == 0 || metrics.height == 0 {
        return Vec::new();
    }
    let (width, top) = (metrics.width as i32, margins.top as i32);
    let mut rects: Vec<Rect> = Vec::new();
    let last_col = size.cols - 1;
    for row in 0..rows {
        // From the window top, where the renderer centres the rows.
        let row_top = margins.top / 2 + row as u32 * metrics.height;
        let y = if row == 0 { 0 } else { row_top };
        let bottom = if row + 1 == rows {
            margins.top + rows as u32 * metrics.height
        } else {
            row_top + metrics.height
        };
        let mut push = |col: usize, x: i32, w: u32| {
            let Some(color) = edge_fill(state, paints, transparency, row, col) else {
                return;
            };
            if w == 0 {
                return;
            }
            let y = y as i32 - top;
            if let Some(previous) = rects.last_mut()
                && previous.color == color
                && previous.y == y
                && previous.x + previous.width as i32 == x
            {
                previous.width += w;
                return;
            }
            rects.push(Rect {
                x,
                y,
                width: w,
                height: bottom.saturating_sub((y + top) as u32),
                color,
            });
        };
        push(0, -(margins.left as i32), margins.left);
        for col in 0..size.cols {
            push(col, col as i32 * width, metrics.width);
        }
        push(last_col, width * size.cols as i32, margins.right);
    }
    rects
}

/// Cuts padding `rects` to what lies below the band, whose bottom is `band_bottom` pixels
/// under the grid origin. Inside the band the rows are drawn apart from their slots at that
/// origin, so padding there would show one row's colour beside or above the next.
pub fn clip_below_band(rects: &mut Vec<Rect>, band_bottom: u32) {
    rects.retain_mut(|rect| {
        let bottom = rect.y + rect.height as i32;
        rect.y = rect.y.max(band_bottom as i32);
        rect.height = (bottom - rect.y).max(0) as u32;
        rect.height > 0
    });
}

/// Paints the window padding around the grid. A caller must pass margins
/// relative to the drawn grid, not the configured padding: `left`/`top` are the
/// grid origin (including any `padding_balance` offset) and `right`/`bottom` are
/// the window pixels left after the grid.
pub fn padding_rects(
    state: &TerminalState,
    paints: &Paints,
    metrics: CellMetrics,
    transparency: Transparency,
    margins: Margins,
) -> Vec<Rect> {
    let size = state.size();
    let mut rects: Vec<Rect> = Vec::new();
    if size.rows == 0 || size.cols == 0 {
        return rects;
    }
    let edge = |row: usize, col: usize| edge_fill(state, paints, transparency, row, col);
    let (width, height) = (metrics.width as i32, metrics.height as i32);
    let (grid_width, grid_height) = (width * size.cols as i32, height * size.rows as i32);
    let (left, top) = (margins.left as i32, margins.top as i32);
    let (last_row, last_col) = (size.rows - 1, size.cols - 1);

    let mut push = |color: Option<Srgb>, x: i32, y: i32, w: u32, h: u32| {
        let Some(color) = color else {
            return;
        };
        if w == 0 || h == 0 {
            return;
        }
        if let Some(previous) = rects.last_mut() {
            if previous.color == color
                && previous.x == x
                && previous.width == w
                && previous.y + previous.height as i32 == y
            {
                previous.height += h;
                return;
            }
            if previous.color == color
                && previous.y == y
                && previous.height == h
                && previous.x + previous.width as i32 == x
            {
                previous.width += w;
                return;
            }
        }
        rects.push(Rect {
            x,
            y,
            width: w,
            height: h,
            color,
        });
    };

    for row in 0..size.rows {
        let y = row as i32 * height;
        push(edge(row, 0), -left, y, margins.left, metrics.height);
    }
    for row in 0..size.rows {
        let y = row as i32 * height;
        push(
            edge(row, last_col),
            grid_width,
            y,
            margins.right,
            metrics.height,
        );
    }
    push(edge(0, 0), -left, -top, margins.left, margins.top);
    for col in 0..size.cols {
        push(
            edge(0, col),
            col as i32 * width,
            -top,
            metrics.width,
            margins.top,
        );
    }
    push(
        edge(0, last_col),
        grid_width,
        -top,
        margins.right,
        margins.top,
    );
    push(
        edge(last_row, 0),
        -left,
        grid_height,
        margins.left,
        margins.bottom,
    );
    for col in 0..size.cols {
        push(
            edge(last_row, col),
            col as i32 * width,
            grid_height,
            metrics.width,
            margins.bottom,
        );
    }
    push(
        edge(last_row, last_col),
        grid_width,
        grid_height,
        margins.right,
        margins.bottom,
    );
    rects
}
