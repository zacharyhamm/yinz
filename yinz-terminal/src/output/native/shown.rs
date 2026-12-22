//! The cells a native client shows, so that a repaint can leave out the ones it already has.
use super::*;
use std::cmp::Reverse;
use std::hash::{DefaultHasher, Hash, Hasher};

/// Equal to no cell a frame carries: what the client shows here is not known.
const UNKNOWN: WireCell = WireCell {
    ch: u32::MAX,
    ..WireCell::BLANK
};

/// A chunk's cells as a frame carries them, from column `x` of row `y` of the client's terminal.
pub(super) struct EncodedRow {
    pub(super) x: usize,
    pub(super) y: usize,
    pub(super) cells: Vec<WireCell>,
}

/// The part of a Sixel drawn over one cell, in the server's cell size. It starts at the cell's
/// top left corner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SixelPatch {
    /// The image's pixels, as `SixelImageStore::revision` names them.
    revision: Option<u64>,
    drawn_size: Option<SizeInPixels>,
    cell: SizeInPixels,
    x: usize,
    y: usize,
    width: usize,
    height: usize,
}

/// The client's cells after every frame sent so far, kept by the rules it applies them with.
/// A link is compared by its id, which names an entry of the client's table. Every frame brings
/// that table up to date, also for the cells it leaves out.
#[derive(Clone, Default)]
pub(super) struct ShownCells {
    cols: usize,
    /// Row-major over the client's terminal. The clusters are in `clusters`, because their ids
    /// mean something only within one frame.
    cells: Vec<WireCell>,
    clusters: HashMap<usize, String>,
    /// The Sixels over the cells, in the order they were drawn. One that is hidden there by a
    /// later one is left out. Writing or moving a cell erases what is over it.
    sixels: HashMap<usize, Vec<SixelPatch>>,
}

impl ShownCells {
    /// Start over for a client whose display is cleared.
    pub(super) fn reset(&mut self, size: Size) {
        self.cols = size.cols;
        self.cells.clear();
        self.cells.resize(size.cols * size.rows, UNKNOWN);
        self.clusters.clear();
        self.sixels.clear();
    }

    pub(super) fn forget_all(&mut self) {
        self.cells.fill(UNKNOWN);
        self.clusters.clear();
        self.sixels.clear();
    }

    /// Stop relying on anything if a Sixel is shown. For a change after which the client may
    /// have dropped or uncovered parts of one.
    pub(super) fn forget_with_sixels(&mut self) {
        if !self.sixels.is_empty() {
            self.forget_all();
        }
    }

    /// The part of `rect` inside the client's terminal, as ranges of cells, one for each row.
    fn spans(&self, rect: CellRect) -> impl Iterator<Item = std::ops::Range<usize>> + use<> {
        let cols = self.cols;
        let rows = self.cells.len().checked_div(cols).unwrap_or(0);
        let (start, end) = (rect.x.min(cols), (rect.x + rect.cols).min(cols));
        (rect.y.min(rows)..(rect.y + rect.rows).min(rows))
            .map(move |row| row * cols + start..row * cols + end)
    }

    fn forget(&mut self, rect: CellRect) {
        for span in self.spans(rect) {
            for at in span.clone() {
                self.sixels.remove(&at);
            }
            self.cells[span].fill(UNKNOWN);
        }
    }

    pub(super) fn shift(&mut self, shift: &ShiftEntry) {
        let cols = self.cols;
        let rows = self.cells.len().checked_div(cols).unwrap_or(0);
        if !shift.fits(cols, rows) {
            return;
        }
        shift.apply(&mut self.cells, cols, rows);
        if !self.clusters.is_empty() {
            self.clusters = std::mem::take(&mut self.clusters)
                .into_iter()
                .filter_map(|(at, text)| {
                    let at = shift.moved_position(at, cols).unwrap_or(Some(at))?;
                    Some((at, text))
                })
                .collect();
        }
        if !self.sixels.is_empty() {
            self.sixels
                .retain(|at, _| shift.moved_position(*at, cols).is_none());
        }
    }

    /// Record a row the client is sent. `clusters` has the texts its cells refer to.
    pub(super) fn write(&mut self, row: &EncodedRow, clusters: &ClusterRecord) {
        let start = row.y * self.cols + row.x;
        for (at, cell) in (start..).zip(&row.cells) {
            let Some(shown) = self.cells.get_mut(at) else {
                return;
            };
            *shown = *cell;
            if !self.sixels.is_empty() {
                self.sixels.remove(&at);
            }
            if let Some(text) = cell.cluster_id().and_then(|id| clusters.get(id)) {
                shown.ch = CLUSTER_CH_BASE;
                self.clusters.insert(at, text.to_owned());
            } else if !self.clusters.is_empty() {
                self.clusters.remove(&at);
            }
        }
    }

    /// Record a Sixel drawn after the frame's rows. `chunk` is moved by the offset.
    pub(super) fn draw_sixel(
        &mut self,
        chunk: &SixelImageChunk,
        revision: Option<u64>,
        cell: SizeInPixels,
        (dx, dy): (usize, usize),
    ) {
        let rect = sixel_cells(chunk, cell, (dx, dy));
        for (row, span) in self.spans(rect).enumerate() {
            for (col, at) in span.enumerate() {
                let (x, y) = (col * cell.width, row * cell.height);
                let patch = SixelPatch {
                    revision,
                    drawn_size: chunk.drawn_size,
                    cell,
                    x: chunk.sixel_image_pixel_x + x,
                    y: chunk.sixel_image_pixel_y + y,
                    width: cell.width.min(chunk.sixel_image_pixel_width - x),
                    height: cell.height.min(chunk.sixel_image_pixel_height - y),
                };
                let drawn = self.sixels.entry(at).or_default();
                // The client cuts older Sixels by the new one's whole rectangle, and keeps what
                // reaches beyond it.
                drawn.retain(|old| old.width > patch.width || old.height > patch.height);
                drawn.push(patch);
            }
        }
    }

    fn same_cell(&self, other: &Self, at: usize) -> bool {
        self.cells.get(at) == other.cells.get(at)
            && (self
                .cells
                .get(at)
                .is_none_or(|cell| cell.ch != CLUSTER_CH_BASE)
                || self.clusters.get(&at) == other.clusters.get(&at))
    }

    fn has_sixels(&self, rect: CellRect) -> bool {
        !self.sixels.is_empty()
            && self
                .spans(rect)
                .flatten()
                .any(|at| self.sixels.contains_key(&at))
    }

    /// For each row of `rect`, a number that equal rows share.
    fn row_hashes(&self, rect: CellRect) -> Vec<u64> {
        self.spans(rect)
            .map(|span| {
                let mut hasher = DefaultHasher::new();
                for at in span {
                    let cell = self.cells[at];
                    cell.hash(&mut hasher);
                    if cell.ch == CLUSTER_CH_BASE {
                        self.clusters.get(&at).hash(&mut hasher);
                    }
                }
                hasher.finish()
            })
            .collect()
    }
}

/// The cells of the client's terminal that a chunk covers in the server's cell size.
fn sixel_cells(chunk: &SixelImageChunk, cell: SizeInPixels, (dx, dy): (usize, usize)) -> CellRect {
    CellRect {
        x: chunk.cell_x + dx,
        y: chunk.cell_y + dy,
        cols: chunk.sixel_image_pixel_width.div_ceil(cell.width),
        rows: chunk.sixel_image_pixel_height.div_ceil(cell.height),
    }
}

/// A repaint composed whole, of which the client is sent what it does not show yet.
pub(super) struct Repaint {
    /// What the client shows after the whole repaint.
    target: ShownCells,
    /// For each cell, the row that writes it last: the only one the client will see.
    last_writers: Vec<usize>,
}

impl Repaint {
    pub(super) fn new(rows: &[EncodedRow], clusters: &ClusterRecord, size: Size) -> Self {
        let mut target = ShownCells::default();
        target.reset(size);
        let mut last_writers = vec![usize::MAX; size.cols * size.rows];
        for (index, row) in rows.iter().enumerate() {
            target.write(row, clusters);
            let start = row.y * size.cols + row.x;
            if let Some(cells) = last_writers.get_mut(start..start + row.cells.len()) {
                cells.fill(index);
            }
        }
        Self {
            target,
            last_writers,
        }
    }

    /// Add a Sixel the repaint draws, as `ShownCells::draw_sixel` does.
    pub(super) fn draw_sixel(
        &mut self,
        chunk: &SixelImageChunk,
        revision: Option<u64>,
        cell: SizeInPixels,
        offset: (usize, usize),
    ) {
        self.target.draw_sixel(chunk, revision, cell, offset);
    }

    /// Have the whole pane at `rect` sent if its Sixels changed. The client draws them in its
    /// own cell size, so an old one can reach beyond the cells known to be under it. Only
    /// writing all of the pane's cells surely removes it.
    pub(super) fn forget_changed_sixels(&self, shown: &mut ShownCells, rect: CellRect) {
        if shown.sixels.is_empty() && self.target.sixels.is_empty() {
            return;
        }
        if self
            .target
            .spans(rect)
            .flatten()
            .any(|at| shown.sixels.get(&at) != self.target.sixels.get(&at))
        {
            shown.forget(rect);
        }
    }

    /// The row shift that lets the client keep the most rows of the pane at `rect`, if it saves
    /// any. The output scrolled while frames were withheld, and nothing says by how much, so
    /// this looks for the rows the client shows further down.
    pub(super) fn find_shift(
        &self,
        rows: &[EncodedRow],
        shown: &ShownCells,
        rect: CellRect,
    ) -> Option<ShiftEntry> {
        let covered = |at| self.last_writers[at] != usize::MAX;
        // The repaint has to write every moved cell that it does not find in place.
        if !self.target.spans(rect).flatten().all(covered)
            || shown.has_sixels(rect)
            || self.target.has_sixels(rect)
        {
            return None;
        }
        let (has, wants) = (shown.row_hashes(rect), self.target.row_hashes(rect));
        let kept = |lines: usize| {
            let moved = has.iter().skip(lines);
            moved
                .zip(&wants)
                .filter(|(has, wants)| has == wants)
                .count()
        };
        let in_place = kept(0);
        if in_place == wants.len() {
            return None;
        }
        let (kept, Reverse(lines)) = (1..wants.len())
            .map(|lines| (kept(lines), Reverse(lines)))
            .max()?;
        if kept <= in_place {
            return None;
        }
        let shift = ShiftEntry {
            x: rect.x.try_into().ok()?,
            y: rect.y.try_into().ok()?,
            cols: rect.cols.min(shown.cols - rect.x).try_into().ok()?,
            rows: wants.len().try_into().ok()?,
            lines: lines.try_into().ok()?,
        };
        // What is drawn over the pane moves too, and has to be sent again.
        let mut moved = shown.clone();
        moved.shift(&shift);
        (self.cells_needed(rows, &moved) < self.cells_needed(rows, shown)).then_some(shift)
    }

    fn cells_needed(&self, rows: &[EncodedRow], shown: &ShownCells) -> usize {
        rows.iter()
            .enumerate()
            .filter(|(index, row)| self.needs(*index, row, shown))
            .map(|(_, row)| row.cells.len())
            .sum()
    }

    /// Whether the client needs row `index` to end up with the whole repaint. Ask in order, and
    /// write each needed row to `shown` before the next: leaving a row out is then safe, since
    /// each of its cells is shown already or written by a later row.
    pub(super) fn needs(&self, index: usize, row: &EncodedRow, shown: &ShownCells) -> bool {
        let start = row.y * self.target.cols + row.x;
        (start..start + row.cells.len()).any(|at| {
            self.last_writers.get(at) == Some(&index) && !shown.same_cell(&self.target, at)
        })
    }

    /// The parts of a Sixel that the client does not show, as whole rows of cells. Ask after the
    /// repaint's rows are written, in paint order, and draw each part to `shown`.
    pub(super) fn missing_sixel_rows(
        &self,
        shown: &ShownCells,
        chunk: &SixelImageChunk,
        cell: SizeInPixels,
        offset: (usize, usize),
    ) -> Vec<SixelImageChunk> {
        let missing: Vec<usize> = self
            .target
            .spans(sixel_cells(chunk, cell, offset))
            .enumerate()
            .filter(|(_, span)| {
                span.clone()
                    .any(|at| shown.sixels.get(&at) != self.target.sixels.get(&at))
            })
            .map(|(row, _)| row)
            .collect();
        missing
            .chunk_by(|row, next| row + 1 == *next)
            .map(|rows| {
                let skipped = rows[0] * cell.height;
                SixelImageChunk {
                    cell_y: chunk.cell_y + rows[0],
                    sixel_image_pixel_y: chunk.sixel_image_pixel_y + skipped,
                    sixel_image_pixel_height: (rows.len() * cell.height)
                        .min(chunk.sixel_image_pixel_height - skipped),
                    ..*chunk
                }
            })
            .collect()
    }
}
