//! Recognizes the empty composers of Claude and Codex by the cells around the cursor.
//!
//! The server has a recognizer of its own for guarded prompts, which reads whole screens. This one
//! only decides whether the window may draw a typed letter before its echo.

use std::ops::Range;

use yinz_types::structured_render::ATTR_DIM;

use crate::emulation::screen_buffer::{Occupancy, ScreenBuffer};

const CLAUDE: char = '❯';
const CODEX: char = '›';
const RULE: char = '─';
/// Where the text of a composer starts, counted from the pane's first column.
pub const TEXT_COLUMN: usize = 2;

/// The pane content around the cursor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaneRow {
    /// The columns of the cursor's row that show the pane's content. Empty if the cursor is on no
    /// pane's content.
    pub columns: Range<usize>,
    /// The row above the cursor is the same pane's content in all these columns, and not a
    /// border, a title or another pane.
    pub row_above: bool,
    /// The server's number for the pane on this connection, if the frame has one.
    pub pane: Option<u64>,
}

/// Whether the cursor stands in an empty composer: behind the prompt and a blank, with nothing
/// but blanks and a dim placeholder from there on. Shell prompts use Claude's `❯` too, so that
/// one also needs the full-width rule that Claude draws above it.
pub fn is_empty(screen: &ScreenBuffer, row: &PaneRow) -> bool {
    let columns = row.columns.start..row.columns.end.min(screen.size().cols);
    let (line, column) = screen.cursor_position();
    if line >= screen.size().rows
        || !columns.contains(&column)
        || column != columns.start + TEXT_COLUMN
    {
        return false;
    }
    let single = |line, column| {
        (screen.occupancy(line, column) == Occupancy::Single
            && screen.cluster_at(line, column).is_none())
        .then(|| screen.cell(line, column).character())
    };
    let is_blank = |column| matches!(single(line, column), Some(' ' | '\u{a0}'));
    let prompted = match single(line, columns.start) {
        Some(CODEX) => true,
        Some(CLAUDE) => {
            row.row_above
                && line > 0
                && columns
                    .clone()
                    .all(|column| single(line - 1, column) == Some(RULE))
        },
        _ => false,
    };
    prompted
        && is_blank(columns.start + 1)
        && (column..columns.end)
            .all(|column| is_blank(column) || screen.cell(line, column).attrs & ATTR_DIM != 0)
}

#[cfg(test)]
#[path = "unit/composer_tests.rs"]
mod tests;
