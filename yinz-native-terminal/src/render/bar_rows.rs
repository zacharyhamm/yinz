//! Where the window draws the rows of a bar, or of a pane title, with cells of its own.
//!
//! The bar is laid out in rows of the frame, which are usually higher than its own. The window centres
//! the bar's rows in that height. Beside a notch it spaces them by their own height, not by that
//! of the frame's rows, whose edges would cut through the bar's letters.
use crate::emulation::screen_buffer::TermSize;
use crate::render::renderer::Band;
use crate::render::scene::{
    band_rects, centred, cut_out, row_places, HeldOut, Margins, PixelRect, Rect, RowPlace,
    Transparency,
};
use crate::text::font::{CellMetrics, TextSpan};
use std::ops::Range;
use yinz_types::structured_render::CellDensity;

/// What decides where a bar's rows go in one window.
pub(crate) struct BarPlace<'a> {
    pub held: &'a HeldOut,
    /// The bar's own number of rows.
    pub rows: usize,
    /// The bar's own cell.
    pub own: CellMetrics,
    /// The rows of the bar's cell that its letters use.
    pub text: TextSpan,
    pub frame: FrameGrid,
}

/// The grid shared by scaled panes, bars, their hit targets and cached tab previews.
#[derive(Clone, Copy)]
pub(crate) struct FrameGrid {
    pub normal: CellMetrics,
    pub grid: TermSize,
    pub window_width: u32,
    /// The frame's origin in the window. Its rows in `band` have their own.
    pub origin: (i32, i32),
    pub band: Option<Band>,
    /// How far the cells' colours continue past the grid.
    pub margins: Margins,
    /// Part of the bottom margin available to centre the last row's text.
    pub bottom_extra: u32,
}

/// Bar rows drawn `pitch` apart: those in the notch band, or those outside it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BarPart {
    /// The frame's rows this part replaces.
    base: Range<usize>,
    /// The bar's own rows in it.
    pub rows: Range<usize>,
    /// The window's y at which the first of them shows.
    pub first: i32,
    pub pitch: u32,
    /// How much is cut off the top of each row, as in [`Band`].
    pub crop: u32,
    /// The window's pixels this part paints, with the padding that continues its colours.
    pub span: Range<i32>,
    /// Whether it is beside a notch, where buttons can take several rows.
    in_band: bool,
    pub regions: Vec<PixelRect>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BarRows {
    /// The window's x of the bar's first cell.
    pub left: i32,
    /// The window's x where the frame's columns under the bar end. A pane title's last cell can go
    /// past it.
    right: i32,
    /// The height of the bar's cells.
    pub cell: u32,
    pub parts: Vec<BarPart>,
}

impl FrameGrid {
    /// A scaled pane owns the fill beside its visible edges. Apply this to the
    /// pieces left after cutting out any panes in front of it, too.
    pub(crate) fn extend_pane(&self, region: &mut PixelRect) {
        if region.left == 0 {
            region.left -= self.margins.left as i32;
        }
        if region.right == (self.grid.cols as u32 * self.normal.width) as i32 {
            region.right += self.margins.right as i32;
        }
        if region.top == 0 && self.band.is_none() {
            region.top -= self.margins.top as i32;
        }
        if region.bottom == (self.grid.rows as u32 * self.normal.height) as i32 {
            region.bottom += self.margins.bottom as i32;
        }
    }

    /// Pixels around the surface's own whole cells, including partial cells
    /// inside the pane on its right and bottom.
    pub(crate) fn pane_margins(
        &self,
        mut area: PixelRect,
        size: TermSize,
        cell: CellMetrics,
    ) -> Margins {
        let (x, y) = (area.left, area.top);
        self.extend_pane(&mut area);
        let left_over = |length: i32, cells: usize, pixels: u32| {
            (length.max(0) as u32).saturating_sub(cells as u32 * pixels)
        };
        Margins {
            left: (x - area.left) as u32,
            top: (y - area.top) as u32,
            right: left_over(area.right - x, size.cols, cell.width),
            bottom: left_over(area.bottom - y, size.rows, cell.height),
        }
    }

    /// The window's y where the frame's row `row` starts, or where the rows above it end if
    /// `below` is false. The two differ at the edges of the band and of the grid.
    fn edge(&self, row: usize, below: bool) -> i32 {
        let whole = self.origin.1 + (row as u32 * self.normal.height) as i32;
        match self.band {
            Some(_) if below && row == 0 => 0,
            Some(band) if row < band.rows as usize => {
                band.origin.1 + (row as u32 * band.pitch) as i32
            },
            Some(band) if row == band.rows as usize => band.height as i32,
            None if below && row == 0 => whole - self.margins.top as i32,
            _ if !below && row == self.grid.rows => whole + self.margins.bottom as i32,
            _ => whole,
        }
    }

    fn column(&self, col: usize) -> i32 {
        self.origin.0 + (col as u32 * self.normal.width) as i32
    }

    /// The pixels painted by this part of the bar. A notch band always spans the window.
    pub(crate) fn region(&self, cols: Range<usize>, rows: Range<usize>) -> PixelRect {
        let band = self
            .band
            .is_some_and(|band| rows.start < band.rows as usize);
        PixelRect {
            left: match cols.start {
                0 if band => 0,
                0 => self.origin.0 - self.margins.left as i32,
                col => self.column(col),
            },
            right: match cols.end {
                col if col != self.grid.cols => self.column(col),
                _ if band => self.window_width as i32,
                col => self.column(col) + self.margins.right as i32,
            },
            top: self.edge(rows.start, true),
            bottom: self.edge(rows.end, false),
        }
    }
}

impl BarPlace<'_> {
    fn part(&self, base: Range<usize>, rows: Range<usize>) -> Option<BarPart> {
        if base.is_empty() || rows.is_empty() {
            return None;
        }
        let frame = self.frame;
        let in_band = frame.band.filter(|band| base.end <= band.rows as usize);
        let span = frame.edge(base.start, true)..frame.edge(base.end, false);
        // Rows share the whole band only if the bar has all of it. A bar
        // along the bottom shares the spare height, excluding configured padding.
        let (top, bottom) = match in_band {
            Some(band) if base == (0..band.rows as usize) => (0, band.height as i32),
            Some(band) => (
                band.origin.1 + (base.start as u32 * band.pitch) as i32,
                band.origin.1 + (base.end as u32 * band.pitch) as i32,
            ),
            None => {
                let y = |row: usize| frame.origin.1 + (row as u32 * frame.normal.height) as i32;
                let extra = if base.end == frame.grid.rows {
                    frame.bottom_extra
                } else {
                    0
                };
                (y(base.start), y(base.end) + extra as i32)
            },
        };
        let (count, cell) = (rows.len() as u32, self.own.height.max(1));
        let height = (bottom - top).max(0) as u32;
        let pitch = cell.min(height / count).max(1);
        let above = pitch.saturating_sub(self.text.height) / 2;
        let regions = self
            .held
            .regions(CellMetrics {
                width: 1,
                height: 1,
                ..frame.normal
            })
            .into_iter()
            .filter_map(|cells| {
                let start = base.start.max(cells.top as usize);
                let end = base.end.min(cells.bottom as usize);
                (start < end)
                    .then(|| frame.region(cells.left as usize..cells.right as usize, start..end))
            })
            .filter(|region| !region.is_empty())
            .collect();
        Some(BarPart {
            base,
            rows,
            first: top + (height.saturating_sub(count * pitch) / 2) as i32,
            pitch,
            crop: self.text.top.saturating_sub(above).min(cell - pitch),
            span,
            in_band: in_band.is_some(),
            regions,
        })
    }

    pub(crate) fn rows(&self) -> BarRows {
        let content = self.held.content;
        let end = content.y + content.rows;
        let band = self.frame.band.map_or(0, |band| band.rows as usize);
        let edge = band.clamp(content.y, end);
        let size = |metrics: CellMetrics| (metrics.width as u16, metrics.height as u16);
        let inside = CellDensity {
            normal: size(self.frame.normal),
            cell: size(self.own),
        }
        .band_split(content.rows as u16, (edge - content.y) as u16)
        .map(|(inside, _)| usize::from(inside))
        // The server hears of a band after the window has it. Until then a row may not fit.
        .unwrap_or_else(|| self.rows * (edge - content.y) / content.rows.max(1))
        .min(self.rows);
        // With nothing of the pane below the band, every row is in it.
        let inside = if edge == end { self.rows } else { inside };
        let mut parts: Vec<_> = self.part(content.y..edge, 0..inside).into_iter().collect();
        // Outside a notch each group or tab row has its own frame row. Centring
        // them together puts all spare pixels above the groups and below the tabs.
        if end - edge == self.rows - inside && self.own.height < self.frame.normal.height {
            parts.extend(
                (edge..end)
                    .zip(inside..self.rows)
                    .filter_map(|(base, row)| self.part(base..base + 1, row..row + 1)),
            );
        } else {
            parts.extend(self.part(edge..end, inside..self.rows));
        }
        BarRows {
            left: self.frame.column(content.x),
            right: self.frame.column(content.x + content.cols),
            cell: self.own.height.max(1),
            parts,
        }
    }
}

impl BarRows {
    /// Only the painted extension past the frame belongs to the last whole bar
    /// column. The last frame pixel itself can fall beyond the bar's cells.
    pub(crate) fn pointer_x(&self, (x, y): (f64, f64), cols: usize, own: CellMetrics) -> f64 {
        if x >= f64::from(self.right)
            && self
                .parts
                .iter()
                .flat_map(|part| &part.regions)
                .any(|region| {
                    x < f64::from(region.right)
                        && y >= f64::from(region.top)
                        && y < f64::from(region.bottom)
                })
        {
            return f64::from(self.left) + cols as f64 * f64::from(own.width) - 1.0;
        }
        x
    }

    /// The bar's pixel row that shows at the window's `y`, over the frame's row `base`. The rows
    /// at the edges take the space beside them.
    pub(crate) fn pixel(&self, y: f64, base: usize) -> Option<f64> {
        let part = self.parts.iter().find(|part| part.base.contains(&base))?;
        let pitch = f64::from(part.pitch);
        let y = y - f64::from(part.first);
        let row = (y / pitch).floor().clamp(0.0, (part.rows.len() - 1) as f64);
        let within = (y - row * pitch).clamp(0.0, pitch - 1.0);
        Some((part.rows.start as f64 + row) * f64::from(self.cell) + within + f64::from(part.crop))
    }

    /// The colours under and around the rows, from the window's top and the bar's first cell.
    pub(crate) fn fill(
        &self,
        state: &crate::emulation::terminal::TerminalState,
        paints: &crate::emulation::color::Paints,
        own: CellMetrics,
        transparency: Transparency,
        window_width: u32,
    ) -> Vec<Rect> {
        let left = self.left.max(0) as u32;
        let cells = state.size().cols as u32 * own.width;
        self.parts
            .iter()
            .flat_map(|part| {
                band_rects(
                    state,
                    paints,
                    own,
                    transparency,
                    part.rows.clone(),
                    part.first,
                    part.pitch,
                    part.span.clone(),
                    (left, window_width.saturating_sub(left + cells)),
                    part.in_band,
                )
            })
            .collect()
    }

    /// Where the rows are, from the window's top and the bar's first cell. Their colours reach as
    /// far as the bar shows them.
    pub(crate) fn places(&self, cols: usize, compact: CellMetrics) -> Vec<RowPlace> {
        let end = self.left + (cols as u32 * compact.width) as i32;
        self.parts
            .iter()
            .flat_map(|part| {
                let left = part.regions.iter().map(|region| region.left).min();
                let right = part.regions.iter().map(|region| region.right).max();
                let right = right.map_or(self.right, |right| right.max(self.right));
                let places = row_places(
                    part.rows.clone(),
                    part.first,
                    (part.pitch, part.crop),
                    part.span.clone(),
                    (
                        (self.left - left.unwrap_or(self.left)).max(0) as u32,
                        (right - end).max(1 - compact.width as i32),
                    ),
                );
                if part.in_band {
                    centred(places, (part.pitch, part.crop), self.cell)
                } else {
                    places
                }
            })
            .collect()
    }

    /// Takes what the bar paints itself out of `rects`, which are relative to `origin`.
    pub(crate) fn cut_out_of(&self, rects: &mut Vec<Rect>, origin: (i32, i32)) {
        for region in self.parts.iter().flat_map(|part| &part.regions) {
            let cut = PixelRect {
                left: region.left - origin.0,
                right: region.right - origin.0,
                top: region.top - origin.1,
                bottom: region.bottom - origin.1,
            };
            cut_out(rects, &cut);
        }
    }
}

#[cfg(test)]
#[path = "unit/bar_rows.rs"]
mod tests;
