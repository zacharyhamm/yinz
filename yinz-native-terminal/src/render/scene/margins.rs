use crate::emulation::color::{Contrast, Paints, Srgb};
use crate::emulation::pane_surface::HORIZONTAL_LINE;
use crate::emulation::screen_buffer::Occupancy;
use crate::emulation::terminal::TerminalState;
use crate::render::scene::centering::faces_in;
use crate::render::scene::paint_of;
use crate::render::scene::shows_window_background;
use crate::render::scene::PixelRect;
use crate::render::scene::Rect;
use crate::render::scene::Transparency;
use crate::text::font::CellMetrics;
use std::ops::Range;
use yinz_types::structured_render::{WireCell, ATTR_REVERSE};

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

/// What one of the rows drawn `pitch` apart from `first_row` fills. The first one continues up to
/// the start of `span` and the last one down to its end.
pub(super) fn row_span(
    rows: &Range<usize>,
    row: usize,
    first_row: i32,
    pitch: i32,
    span: &Range<i32>,
) -> Range<i32> {
    let slot = (row - rows.start) as i32;
    let top = if slot == 0 {
        span.start
    } else {
        first_row + slot * pitch
    };
    let bottom = if row + 1 == rows.end {
        span.end
    } else {
        first_row + (slot + 1) * pitch
    };
    top..bottom
}

/// Fills notch mode's band with its rows' colours, column by column, whatever
/// the padding colour mode. `span` is the band's top and bottom relative to the
/// grid origin, which can be above the window when the band's rows are closer
/// together than cells; `left` and `right` extend it to the window edges. The
/// renderer draws the rows `rows` themselves over this fill, `pitch` apart from
/// `first_row` relative to the origin. The first one's colours continue up to
/// the top of the band and the last one's down to its bottom. If the rows' text is
/// `centred`, buttons continue in the colour of their face, because what they have in
/// another one moves. So do the lines beside them in the bar's colour.
#[expect(
    clippy::too_many_arguments,
    reason = "one caller passes a frame's geometry"
)]
pub fn band_rects(
    state: &TerminalState,
    paints: &Paints,
    metrics: CellMetrics,
    transparency: Transparency,
    rows: Range<usize>,
    first_row: i32,
    pitch: u32,
    span: Range<i32>,
    (left, right): (u32, u32),
    centred: bool,
) -> Vec<Rect> {
    let size = state.size();
    let rows = rows.start..rows.end.min(size.rows);
    if rows.is_empty() || size.cols == 0 {
        return Vec::new();
    }
    let (width, pitch) = (metrics.width as i32, pitch as i32);
    let mut rects: Vec<Rect> = Vec::new();
    let mut push = |row: usize, (from_row, from_col): (usize, usize), x: i32, w: u32| {
        let Some(color) = edge_fill(state, paints, transparency, from_row, from_col) else {
            return;
        };
        let Range {
            start: y,
            end: bottom,
        } = row_span(&rows, row, first_row, pitch, &span);
        let height = (bottom - y).max(0) as u32;
        if w == 0 || height == 0 {
            return;
        }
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
            height,
            color,
        });
    };
    let last_col = size.cols - 1;
    let faces = centred.then(|| faces_in(state, rows.clone()));
    for row in rows.clone() {
        let faces = faces.as_ref().map(|faces| &faces[row - rows.start]);
        let from = |col: usize| faces.map_or((row, col), |faces| faces[col]);
        push(row, from(0), -(left as i32), left);
        for col in 0..size.cols {
            push(row, from(col), col as i32 * width, metrics.width);
        }
        push(row, from(last_col), width * size.cols as i32, right);
    }
    rects
}

/// The border lines of a pane title, as thick as the frame's and where the frame has them. `own` is
/// the title's cell. `top` is where the frame's row starts, and the vertical lines fill `span`.
pub fn title_lines(
    lines: &[(usize, WireCell)],
    paints: &Paints,
    contrast: &Contrast,
    normal: CellMetrics,
    own: CellMetrics,
    top: i32,
    span: Range<i32>,
) -> Vec<Rect> {
    let stroke = normal.stroke.max(1);
    let centred = |extent: u32| (extent as i32 - stroke as i32) / 2;
    lines
        .iter()
        .map(|(column, cell)| {
            let color = paint_of(*cell, Occupancy::Single, paints, Some(contrast)).foreground;
            let x = *column as i32 * own.width as i32;
            if cell.ch == HORIZONTAL_LINE {
                Rect {
                    x,
                    y: top + centred(normal.height),
                    width: own.width,
                    height: stroke,
                    color,
                }
            } else {
                Rect {
                    x: x + centred(own.width),
                    y: span.start,
                    width: stroke,
                    height: (span.end - span.start).max(0) as u32,
                    color,
                }
            }
        })
        .collect()
}

/// Cuts off what the rects cover above `top`.
pub fn keep_below(rects: &mut Vec<Rect>, top: i32) {
    rects.retain_mut(|rect| {
        let bottom = rect.y + rect.height as i32;
        rect.y = rect.y.max(top);
        rect.height = (bottom - rect.y).max(0) as u32;
        rect.height > 0
    });
}

/// Takes `cut` out of the rects.
pub(crate) fn cut_out(rects: &mut Vec<Rect>, cut: &PixelRect) {
    let mut pieces = Vec::new();
    *rects = rects
        .iter()
        .flat_map(|rect| {
            pieces.clear();
            PixelRect {
                left: rect.x,
                top: rect.y,
                right: rect.x + rect.width as i32,
                bottom: rect.y + rect.height as i32,
            }
            .subtract(cut, &mut pieces);
            pieces
                .drain(..)
                .map(|piece| Rect {
                    x: piece.left,
                    y: piece.top,
                    width: (piece.right - piece.left) as u32,
                    height: (piece.bottom - piece.top) as u32,
                    color: rect.color,
                })
                .collect::<Vec<_>>()
        })
        .collect();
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
