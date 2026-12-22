//! The cells a native client shows, so that a repaint can leave out the ones it already has.
use super::*;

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

/// The client's cells after every frame sent so far, kept by the rules it applies them with.
/// A link is compared by its id, which names an entry of the client's table. Every frame brings
/// that table up to date, also for the cells it leaves out.
#[derive(Default)]
pub(super) struct ShownCells {
    cols: usize,
    /// Row-major over the client's terminal. The clusters are in `clusters`, because their ids
    /// mean something only within one frame.
    cells: Vec<WireCell>,
    clusters: HashMap<usize, String>,
}

impl ShownCells {
    /// Start over for a client whose display is cleared.
    pub(super) fn reset(&mut self, size: Size) {
        self.cols = size.cols;
        self.cells.clear();
        self.cells.resize(size.cols * size.rows, UNKNOWN);
        self.clusters.clear();
    }

    pub(super) fn forget_all(&mut self) {
        self.cells.fill(UNKNOWN);
        self.clusters.clear();
    }

    /// Stop relying on the cells of `rect`, which something other than cells was drawn over.
    /// Only writing them again removes it.
    pub(super) fn forget(&mut self, rect: CellRect) {
        let end = (rect.x + rect.cols).min(self.cols);
        for row in rect.y..rect.y + rect.rows {
            if let Some(cells) = self
                .cells
                .get_mut(row * self.cols + rect.x.min(end)..row * self.cols + end)
            {
                cells.fill(UNKNOWN);
            }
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
    }

    /// Record a row the client is sent. `clusters` has the texts its cells refer to.
    pub(super) fn write(&mut self, row: &EncodedRow, clusters: &ClusterRecord) {
        let start = row.y * self.cols + row.x;
        for (at, cell) in (start..).zip(&row.cells) {
            let Some(shown) = self.cells.get_mut(at) else {
                return;
            };
            *shown = *cell;
            if let Some(text) = cell.cluster_id().and_then(|id| clusters.get(id)) {
                shown.ch = CLUSTER_CH_BASE;
                self.clusters.insert(at, text.to_owned());
            } else if !self.clusters.is_empty() {
                self.clusters.remove(&at);
            }
        }
    }

    fn shows(&self, at: usize, cell: &WireCell, clusters: &ClusterRecord) -> bool {
        let Some(shown) = self.cells.get(at) else {
            return false;
        };
        match cell.cluster_id() {
            Some(id) => {
                *shown
                    == WireCell {
                        ch: CLUSTER_CH_BASE,
                        ..*cell
                    }
                    && self.clusters.get(&at).map(String::as_str) == clusters.get(id)
            },
            None => shown == cell,
        }
    }
}

/// For each cell of a repaint, the row that writes it last: the only one the client will see.
pub(super) struct LastWriters {
    cols: usize,
    rows: Vec<usize>,
}

impl LastWriters {
    pub(super) fn new(rows: &[EncodedRow], size: Size) -> Self {
        let mut last = vec![usize::MAX; size.cols * size.rows];
        for (index, row) in rows.iter().enumerate() {
            let start = row.y * size.cols + row.x;
            if let Some(cells) = last.get_mut(start..start + row.cells.len()) {
                cells.fill(index);
            }
        }
        Self {
            cols: size.cols,
            rows: last,
        }
    }

    /// Whether the client needs row `index` to end up with the whole repaint. Ask in order, and
    /// write each needed row to `shown` before the next: leaving a row out is then safe, since
    /// each of its cells is shown already or written by a later row.
    pub(super) fn needs(
        &self,
        index: usize,
        row: &EncodedRow,
        shown: &ShownCells,
        clusters: &ClusterRecord,
    ) -> bool {
        let start = row.y * self.cols + row.x;
        (start..)
            .zip(&row.cells)
            .any(|(at, cell)| self.rows.get(at) == Some(&index) && !shown.shows(at, cell, clusters))
    }
}
