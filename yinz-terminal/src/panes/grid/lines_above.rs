use std::collections::VecDeque;
use std::ops::Deref;

use super::Row;

/// The most cells one row of the scrollback holds. Scrolling into a line wraps all of it again, so
/// this limits what a scroll can cost.
pub(super) const MAX_LINE_CELLS: usize = 32 * 1024;

/// How many cells the scrollback holds for each line that `scroll_buffer_size` allows, unless the
/// pane is wider. Erasing the rest of a line fills its row to the edge of the pane.
const CELLS_PER_LINE: usize = 512;

/// The scrollback: one row for each line of output, not wrapped to the width of the pane.
///
/// It counts its cells, because the number of lines says little about memory when a program prints
/// long ones. Reading goes through `Deref`; every change to the rows has to keep the count.
#[derive(Clone)]
pub struct LinesAbove {
    rows: VecDeque<Row>,
    cells: usize,
    /// How many lines went from its top, oldest first or all at once. A line that is several rows
    /// goes with the last one.
    lines_gone: usize,
    /// How many rows it holds.
    max_rows: usize,
    /// How many cells it holds for each of them.
    cells_per_line: usize,
    /// How many cells it holds in all, which follows from the two above.
    max_cells: usize,
}

impl LinesAbove {
    pub(super) fn new(max_rows: usize) -> Self {
        let mut lines_above = LinesAbove {
            rows: VecDeque::new(),
            cells: 0,
            lines_gone: 0,
            max_rows,
            cells_per_line: 0,
            max_cells: 0,
        };
        lines_above.fit_width(CELLS_PER_LINE);
        lines_above
    }

    /// Takes all rows out and leaves the limits as they are.
    pub(super) fn take(&mut self) -> Self {
        let mut empty = self.with_rows(VecDeque::new());
        empty.lines_gone += self.lines();
        std::mem::replace(self, empty)
    }

    /// The scrollback of a pane `columns` wide that a server handed over, with these limits.
    ///
    /// Servers before the limits on cells hand over any number of them, even in one row. Such a row
    /// is split as it would have been here. If there is still too much, the oldest rows go now
    /// rather than with the next scroll, which would not expect rows to go.
    pub(super) fn restore(&self, rows: VecDeque<Row>, columns: usize) -> Self {
        let mut restored = self.with_rows(VecDeque::with_capacity(rows.len()));
        restored.fit_width(columns);
        for mut row in rows {
            if row.columns.len() <= MAX_LINE_CELLS {
                restored.push_back(row);
                continue;
            }
            let mut parts = row.split_to_rows_of_length(columns).into_iter().peekable();
            let mut is_first = true;
            while parts.peek().is_some() {
                let parts = parts.by_ref().take((MAX_LINE_CELLS / columns).max(1));
                let mut part = Row::from_rows(parts.collect());
                if !is_first {
                    part.is_canonical = true;
                    part.continues_line = true;
                }
                is_first = false;
                restored.push_back(part);
            }
        }
        while restored.rows.len() > restored.max_rows.max(1) || restored.cells > restored.max_cells
        {
            restored.pop_front();
        }
        restored
    }

    /// The same limits for other rows.
    pub(super) fn with_rows(&self, rows: VecDeque<Row>) -> Self {
        LinesAbove {
            cells: rows.iter().map(|row| row.columns.len()).sum(),
            rows,
            lines_gone: self.lines_gone,
            max_rows: self.max_rows,
            cells_per_line: self.cells_per_line,
            max_cells: self.max_cells,
        }
    }

    /// Makes room for as many full rows of a pane that is `columns` wide. That lasts when the pane
    /// becomes narrower, because the rows from before keep their cells.
    #[inline]
    pub(super) fn fit_width(&mut self, columns: usize) {
        if columns > self.cells_per_line {
            self.cells_per_line = columns;
            self.max_cells = self.max_rows.saturating_mul(columns).max(MAX_LINE_CELLS);
        }
    }

    pub(super) fn cells_per_line(&self) -> usize {
        self.cells_per_line
    }

    /// Whether the oldest row has to go before a row of `cells` cells is added.
    #[inline]
    pub(super) fn is_full_for(&self, cells: usize) -> bool {
        self.rows.len() >= self.max_rows || self.cells + cells > self.max_cells
    }

    #[inline]
    pub(super) fn push_back(&mut self, row: Row) {
        // Only the newest row can still grow when the next wrapped segment scrolls up.
        // Avoid a realloc for small savings on short lines.
        if let Some(previous) = self.rows.back_mut()
            && previous.columns.capacity() - previous.columns.len() >= 16
        {
            previous.columns.shrink_to_fit();
        }
        self.cells += row.columns.len();
        self.rows.push_back(row);
    }

    #[inline]
    pub(super) fn pop_front(&mut self) -> Option<Row> {
        let row = self.rows.pop_front()?;
        self.cells -= row.columns.len();
        if self.rows.front().is_none_or(Row::starts_line) {
            self.lines_gone += 1;
        }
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

    fn lines(&self) -> usize {
        self.rows.iter().filter(|row| row.starts_line()).count()
    }

    /// Select logical lines before formatting them. Zero requests the entire history.
    pub(super) fn tail(&self, limit: Option<usize>) -> impl ExactSizeIterator<Item = &Row> {
        let start = match limit {
            Some(n) if n > 0 && n < self.rows.len() => self
                .rows
                .iter()
                .enumerate()
                .rev()
                .filter(|(_, row)| row.starts_line())
                .nth(n - 1)
                .map_or(0, |(i, _)| i),
            _ => 0,
        };
        self.rows.range(start..)
    }

    pub(super) fn lines_gone(&self) -> usize {
        self.lines_gone
    }

    pub(super) fn clear(&mut self) {
        self.take();
    }

    /// The width of every row, which each row remembers.
    pub(super) fn widths(&mut self) -> impl Iterator<Item = usize> + '_ {
        self.rows.iter_mut().map(Row::width_cached)
    }
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
impl Drop for LinesAbove {
    fn drop(&mut self) {
        // At least 8 MiB of cells. Trimming every small pane would disrupt allocator reuse.
        if self.cells >= 512 * 1024 {
            self.rows = VecDeque::new();
            yinz_runtime::shared::heap_trim::request();
        }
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
