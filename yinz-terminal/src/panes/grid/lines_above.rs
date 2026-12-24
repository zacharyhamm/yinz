use std::collections::VecDeque;
use std::ops::Deref;

use super::Row;
use crate::panes::scrollback;

/// The most cells one row of the scrollback holds. Scrolling into a line wraps all of it again, so
/// this limits what a scroll can cost.
pub(super) const MAX_LINE_CELLS: usize = 32 * 1024;

/// How many cells the scrollback holds for each line that `scroll_buffer_size` allows.
const CELLS_PER_LINE: usize = 512;

/// The scrollback: one row for each line of output, not wrapped to the width of the pane.
///
/// It counts its cells, because the number of lines says little about memory when a program prints
/// long ones. Reading goes through `Deref`; every change to the rows has to keep the count.
#[derive(Default)]
pub struct LinesAbove {
    rows: VecDeque<Row>,
    cells: usize,
}

impl LinesAbove {
    /// Whether the oldest row has to go before a row of `cells` cells is added.
    #[inline]
    pub(super) fn is_full_for(&self, cells: usize) -> bool {
        let max_rows = scrollback::limit();
        let max_cells = max_rows.saturating_mul(CELLS_PER_LINE).max(MAX_LINE_CELLS);
        self.rows.len() >= max_rows || self.cells + cells > max_cells
    }

    #[inline]
    pub(super) fn push_back(&mut self, row: Row) {
        self.cells += row.columns.len();
        self.rows.push_back(row);
    }

    #[inline]
    pub(super) fn pop_front(&mut self) -> Option<Row> {
        let row = self.rows.pop_front()?;
        self.cells -= row.columns.len();
        Some(row)
    }

    #[inline]
    pub(super) fn pop_back(&mut self) -> Option<Row> {
        let row = self.rows.pop_back()?;
        self.cells -= row.columns.len();
        Some(row)
    }

    /// Takes the last line, which is several rows if its start is not marked as one.
    pub(super) fn pop_last_line(&mut self) -> Vec<Row> {
        let mut rows = Vec::with_capacity(1);
        while let Some(row) = self.pop_back() {
            let is_start = row.is_canonical;
            rows.push(row);
            if is_start {
                break;
            }
        }
        rows.reverse();
        rows
    }

    /// Whether the last line would become too long if `row`, which wraps from it, joined it.
    pub(super) fn last_line_is_full_for(&self, row: &Row) -> bool {
        self.rows
            .back()
            .is_some_and(|line| line.columns.len() + row.columns.len() > MAX_LINE_CELLS)
    }

    /// Releases the spare capacity of the last line, which nothing will be added to.
    pub(super) fn close_last_line(&mut self) {
        if let Some(line) = self.rows.back_mut() {
            line.columns.shrink_to_fit();
        }
    }

    pub(super) fn clear(&mut self) {
        self.rows.clear();
        self.cells = 0;
    }

    /// The width of every row, which each row remembers.
    pub(super) fn widths(&mut self) -> impl Iterator<Item = usize> + '_ {
        self.rows.iter_mut().map(Row::width_cached)
    }
}

impl From<VecDeque<Row>> for LinesAbove {
    fn from(rows: VecDeque<Row>) -> Self {
        let cells = rows.iter().map(|row| row.columns.len()).sum();
        LinesAbove { rows, cells }
    }
}

impl Deref for LinesAbove {
    type Target = VecDeque<Row>;
    fn deref(&self) -> &Self::Target {
        &self.rows
    }
}

impl<'a> IntoIterator for &'a LinesAbove {
    type Item = &'a Row;
    type IntoIter = std::collections::vec_deque::Iter<'a, Row>;
    fn into_iter(self) -> Self::IntoIter {
        self.rows.iter()
    }
}
