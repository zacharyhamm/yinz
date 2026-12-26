//! Where the window draws the rows of a bar, or of a pane title, with cells of its own.
//!
//! The bar is laid out in rows of the frame, which are usually higher than its own. The window centres
//! the bar's rows in that height. Beside a notch it spaces them by their own height, not by that
//! of the frame's rows, whose edges would cut through the bar's letters.
use crate::render::renderer::Band;
use crate::render::scene::{
    band_rects, centred, cut_out, row_places, HeldOut, PixelRect, Rect, RowPlace, Transparency,
};
use crate::text::font::{CellMetrics, TextSpan};
use std::ops::Range;
use yinz_types::structured_render::CellDensity;

/// What decides where a bar's rows go in one window.
pub(crate) struct BarPlace<'a> {
    pub held: &'a HeldOut,
    /// The bar's own number of rows.
    pub rows: usize,
    pub normal: CellMetrics,
    /// The bar's own cell.
    pub own: CellMetrics,
    /// The rows of the bar's cell that its letters use.
    pub text: TextSpan,
    /// The frame's columns and rows.
    pub grid: (usize, usize),
    pub window: (u32, u32),
    /// The frame's origin in the window. Its rows in `band` have their own.
    pub origin: (i32, i32),
    pub band: Option<Band>,
    /// Whether the window's padding continues the colours beside it.
    pub extend: bool,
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

impl BarPlace<'_> {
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
            None if self.extend && below && row == 0 => 0,
            _ if self.extend && !below && row == self.grid.1 => self.window.1 as i32,
            _ => whole,
        }
    }

    fn part(&self, base: Range<usize>, rows: Range<usize>) -> Option<BarPart> {
        if base.is_empty() || rows.is_empty() {
            return None;
        }
        let in_band = self.band.filter(|band| base.end <= band.rows as usize);
        let span = self.edge(base.start, true)..self.edge(base.end, false);
        // Rows share the whole band only if the bar has all of it, and never the padding.
        let (top, bottom) = match in_band {
            Some(band) if base == (0..band.rows as usize) => (0, band.height as i32),
            Some(band) => (
                band.origin.1 + (base.start as u32 * band.pitch) as i32,
                band.origin.1 + (base.end as u32 * band.pitch) as i32,
            ),
            None => (
                self.origin.1 + (base.start as u32 * self.normal.height) as i32,
                self.origin.1 + (base.end as u32 * self.normal.height) as i32,
            ),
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
                ..self.normal
            })
            .into_iter()
            .filter_map(|cells| {
                let start = base.start.max(cells.top as usize);
                let end = base.end.min(cells.bottom as usize);
                let column = |col: i32| self.origin.0 + col * self.normal.width as i32;
                let extend = self.extend || in_band.is_some();
                (start < end).then(|| PixelRect {
                    left: match cells.left {
                        0 if extend => 0,
                        col => column(col),
                    },
                    right: match cells.right {
                        col if extend && col as usize == self.grid.0 => self.window.0 as i32,
                        col => column(col),
                    },
                    top: self.edge(start, true),
                    bottom: self.edge(end, false),
                })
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
        let band = self.band.map_or(0, |band| band.rows as usize);
        let edge = band.clamp(content.y, end);
        let size = |metrics: CellMetrics| (metrics.width as u16, metrics.height as u16);
        let inside = CellDensity {
            normal: size(self.normal),
            cell: size(self.own),
        }
        .band_split(content.rows as u16, (edge - content.y) as u16)
        .map(|(inside, _)| usize::from(inside))
        // The server hears of a band after the window has it. Until then a row may not fit.
        .unwrap_or_else(|| self.rows * (edge - content.y) / content.rows.max(1))
        .min(self.rows);
        // With nothing of the pane below the band, every row is in it.
        let inside = if edge == end { self.rows } else { inside };
        let column = |col: usize| self.origin.0 + (col as u32 * self.normal.width) as i32;
        let mut parts: Vec<_> = self.part(content.y..edge, 0..inside).into_iter().collect();
        // Outside a notch each group or tab row has its own frame row. Centring
        // them together puts all spare pixels above the groups and below the tabs.
        if end - edge == self.rows - inside && self.own.height < self.normal.height {
            parts.extend(
                (edge..end)
                    .zip(inside..self.rows)
                    .filter_map(|(base, row)| self.part(base..base + 1, row..row + 1)),
            );
        } else {
            parts.extend(self.part(edge..end, inside..self.rows));
        }
        BarRows {
            left: column(content.x),
            right: column(content.x + content.cols),
            cell: self.own.height.max(1),
            parts,
        }
    }
}

impl BarRows {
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
