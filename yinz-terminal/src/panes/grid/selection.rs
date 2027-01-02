//! Text selection and shell-command navigation.

use super::{Grid, Osc133MarkerKind, Row};
use crate::panes::terminal_character::TerminalCharacter;
use crate::panes::Selection;
use std::collections::vec_deque;
use std::ops::{Range, RangeInclusive};
use yinz_types::geometry::Direction;
use yinz_types::position::Position;

/// A stored row, as [`Grid::row_at`] counts them, and a column in it. Unlike in a [`Position`],
/// the column can be past the edge of the pane: outside of the viewport a row holds a whole
/// logical line, or the rest of one.
type StoredPosition = (isize, usize);

/// Joins selected cells into logical lines.
#[derive(Default)]
struct SelectedText {
    /// Each logical line, with the end of its last explicit character.
    lines: Vec<(String, usize)>,
}

impl SelectedText {
    /// Adds the cells of a row whose columns are in `selected`.
    fn push_cells<'a>(
        &mut self,
        cells: impl Iterator<Item = &'a TerminalCharacter>,
        selected: Range<usize>,
        starts_line: bool,
    ) {
        if starts_line || self.lines.is_empty() {
            self.lines.push((String::new(), 0));
        }
        let Some((line, explicit_end)) = self.lines.last_mut() else {
            return;
        };
        let mut column = 0;
        for cell in cells {
            if column >= selected.end {
                break;
            }
            if selected.contains(&column) {
                cell.push_text_to(line);
                if !cell.is_implicit_blank() {
                    *explicit_end = line.len();
                }
            }
            column += cell.width();
        }
    }

    /// Trims padding only here, after joining wrapped rows, to preserve interior gaps.
    fn finish(self) -> Option<String> {
        let lines: Vec<_> = self
            .lines
            .into_iter()
            .map(|(mut line, end)| {
                line.truncate(end);
                line
            })
            .collect();
        (!lines.is_empty()).then(|| lines.join("\n"))
    }
}

/// How many lines of a dump `rows` are.
fn lines_in<'a>(rows: impl Iterator<Item = &'a Row>) -> usize {
    // The first row begins the first line even if the start of its own line is gone.
    1 + rows.skip(1).filter(|row| row.starts_line()).count()
}

impl Grid {
    pub fn start_selection(&mut self, start: &Position) {
        let old_selection = self.selection;
        self.finished_selection_text = None;
        // a mouse selection takes over from a keyboard one, cursor included
        self.text_selection_active = false;
        self.click.record_click(*start);

        if self.click.is_double_click() {
            let Some((start_position, end_position)) = self.word_around_position(start) else {
                // no-op
                return;
            };
            self.selection
                .set_start_and_end_positions(start_position, end_position);
            for i in std::cmp::min(start_position.line.get(), end_position.line.get())
                ..=std::cmp::max(start_position.line.get(), end_position.line.get())
            {
                self.output_buffer.update_line(i as usize);
            }
            self.mark_for_rerender();
            return;
        } else if self.click.is_triple_click() {
            let Some((start_position, end_position)) = self
                .osc133_command_selection
                .then(|| self.osc133_command_around_position(start))
                .flatten()
                .or_else(|| self.canonical_line_around_position(start))
            else {
                // no-op
                return;
            };
            self.selection
                .set_start_and_end_positions(start_position, end_position);
            let current_selection = self.selection;
            self.update_selected_lines(&old_selection, &current_selection);
            self.mark_for_rerender();
            return;
        }

        self.selection.start(*start);
        self.update_selected_lines(&old_selection, &self.selection.clone());
        self.mark_for_rerender();
    }
    pub fn start_text_selection(&mut self, start: Position) {
        let old_selection = self.selection;
        self.copied_text_selection = None;
        self.finished_selection_text = None;
        self.text_selection_active = true;
        self.selection.start(start);
        self.update_selected_lines(&old_selection, &self.selection.clone());
        self.mark_for_rerender();
    }
    pub fn move_text_selection(&mut self, direction: Direction) {
        if !self.selection.is_active() || self.height == 0 || self.width == 0 {
            return;
        }
        let mut end = self.selection.end;
        match direction {
            Direction::Left => end.change_column(end.column.get().saturating_sub(1)),
            Direction::Right => end.change_column((end.column.get() + 1).min(self.width)),
            Direction::Up if end.line.get() > 0 => end.change_line(end.line.get() - 1),
            Direction::Down if end.line.get() < self.height.saturating_sub(1) as isize => {
                end.change_line(end.line.get() + 1);
            },
            Direction::Up => {
                self.scroll_up_one_line();
                return;
            },
            Direction::Down => {
                self.scroll_down_one_line();
                return;
            },
        }
        let old_selection = self.selection;
        self.selection.to(end);
        self.update_selected_lines(&old_selection, &self.selection.clone());
        self.mark_for_rerender();
    }
    pub fn swap_text_selection_ends(&mut self) {
        if !self.selection.is_active() {
            return;
        }
        self.selection.swap_ends();
        self.mark_for_rerender();
    }
    pub fn remember_copied_text_selection(&mut self) {
        let mut copied_text_selection = self.selection;
        copied_text_selection.finalize();
        self.copied_text_selection = Some(copied_text_selection);
    }
    pub fn finish_text_selection(&mut self) {
        let old_selection = self.selection;
        self.text_selection_active = false;
        if let Some(copied_text_selection) = self.copied_text_selection.take() {
            self.selection = copied_text_selection;
            self.keep_selected_text();
        } else if self.selection.is_active() {
            self.reset_selection();
            return;
        }
        self.update_selected_lines(&old_selection, &self.selection.clone());
        self.mark_for_rerender();
    }
    pub fn update_selection(&mut self, to: &Position) {
        let old_selection = self.selection;
        if &old_selection.end != to {
            self.finished_selection_text = None;
            if self.click.is_double_click() {
                let Some((word_start_position, word_end_position)) = self.word_around_position(to)
                else {
                    // no-op
                    return;
                };
                self.selection
                    .add_word_to_position(word_start_position, word_end_position);
                let current_selection = self.selection;
                self.update_selected_lines(&old_selection, &current_selection);
                self.mark_for_rerender();
            } else if self.click.is_triple_click() {
                let Some(last_index_in_line) = self.last_index_in_line(to) else {
                    return;
                };
                self.selection
                    .add_line_to_position(to.line.get(), last_index_in_line);
                let current_selection = self.selection;
                self.update_selected_lines(&old_selection, &current_selection);
                self.mark_for_rerender();
            } else {
                self.selection.to(*to);
                self.update_selected_lines(&old_selection, &self.selection.clone());
                self.mark_for_rerender();
            }
        }
    }

    pub fn end_selection(&mut self, end: &Position) {
        self.text_selection_active = false;
        if !self.click.is_double_click() && !self.click.is_triple_click() {
            let old_selection = self.selection;
            self.selection.end(*end);
            self.update_selected_lines(&old_selection, &self.selection.clone());
        } else {
            // we do this rather than using .end() so that the selection will be marked as inactive
            // (so we won't keep changing its start/end points as we scroll) but so we won't update
            // its end position to the above "end" position (which is incorrect behavior for
            // double/triple click - it will mean we won't mark until the end of the word/line)
            self.selection.finalize();
        }
        self.keep_selected_text();
        self.mark_for_rerender();
    }

    /// Stop a mouse selection where it stands, as `end_selection` would, but without moving its
    /// end: the gesture making it ended without a release here. From then on it scrolls with
    /// its text instead of stretching from its start to a fixed row. A keyboard selection is
    /// not a mouse gesture and keeps going.
    pub fn finalize_mouse_selection(&mut self) {
        if !self.text_selection_active && self.selection.is_active() {
            self.selection.finalize();
            self.keep_selected_text();
        }
    }

    /// Keep the text of a selection that is finished. The program can write over its cells
    /// before it is copied.
    fn keep_selected_text(&mut self) {
        self.finished_selection_text = None;
        self.finished_selection_text = self.get_selected_text();
    }

    /// Every key sent to the pane comes through here, so with nothing selected this must not ask
    /// for a render.
    pub fn reset_selection(&mut self) {
        let old_selection = self.selection;
        let was_selecting = std::mem::take(&mut self.text_selection_active);
        self.selection.reset();
        self.finished_selection_text = None;
        if old_selection.is_empty() && !old_selection.is_active() && !was_selecting {
            return;
        }
        self.update_selected_lines(&old_selection, &self.selection.clone());
        self.mark_for_rerender();
    }
    /// The text that was selected, whatever its cells show now. A selection that is still being
    /// made has the text that is in its cells.
    pub fn get_selected_text(&self) -> Option<String> {
        if self.selection.is_empty() {
            return None;
        }
        self.finished_selection_text
            .clone()
            .or_else(|| self.text_for_selection(&self.selection))
    }
    /// The text between two positions, resolved the way a selection is (scrollback included).
    pub fn text_in_range(&self, start: Position, end: Position) -> Option<String> {
        let mut range_selection = Selection::default();
        range_selection.set_start_and_end_positions(start, end);
        if range_selection.is_empty() {
            return None;
        }
        self.text_for_selection(&range_selection)
    }
    /// The text a `Selection` covers, whether or not it is the selection the user is making.
    ///
    /// Split out of `get_selected_text` so that anything with a pair of positions - the word under
    /// the cursor, the logical line under it - can be turned into text without going through the
    /// grid's own selection state. Two things it carries that a naive row-slice would not: the
    /// lookup spans `lines_above` and `lines_below`, so a selection reaching into scrollback
    /// resolves; and a non-canonical row is joined onto the previous one, so a wrapped logical
    /// line comes back as the single line it is on screen.
    pub fn text_for_selection(&self, selection: &Selection) -> Option<String> {
        let sorted_selection = selection.sorted();
        let (start, end) = (sorted_selection.start, sorted_selection.end);
        let mut text = SelectedText::default();
        for (line, cells, starts_line) in self.display_rows_at(sorted_selection.line_indices()) {
            // A row between the first and the last one is selected up to the pane's edge.
            let from = if line == start.line.get() {
                start.column.get()
            } else {
                0
            };
            let to = if line == end.line.get() {
                end.column.get()
            } else {
                self.width
            };
            if from != to {
                text.push_cells(cells, from..to, starts_line);
            }
        }
        text.finish()
    }

    /// The display rows at `lines`, counted from the top of the viewport as a selection counts
    /// them: the number of each, its cells and whether a logical line starts with it. Lines
    /// outside of the grid are left out.
    ///
    /// One stored row above or below the viewport can take several display rows, so its index is
    /// not the number of a line.
    fn display_rows_at(
        &self,
        lines: RangeInclusive<isize>,
    ) -> impl Iterator<Item = (isize, vec_deque::Iter<'_, TerminalCharacter>, bool)> {
        let (first, last) = lines.into_inner();
        let mut line = 0;
        let mut above = self.lines_above.len();
        while line > first && above > 0 {
            above -= 1;
            line -= self.lines_above[above].display_height(self.width) as isize;
        }
        let wrap = |row| {
            let display_rows = Row::display_rows(row, self.width).enumerate();
            display_rows
                .map(|(index, cells)| (row.columns.range(cells), index == 0 && row.starts_line()))
        };
        // A viewport row is one display row, even if it is wider than a pane that shrank since.
        let viewport = self.viewport.iter();
        let viewport = viewport.map(|row| (row.columns.iter(), row.starts_line()));
        // The program has not written to these screen rows yet. They come after all of the text:
        // a pane from an older server can lack rows while there is text below its viewport.
        let missing_rows = self.height.saturating_sub(self.viewport.len());
        let missing = (0..missing_rows).map(|_| (Default::default(), false));
        let rows = self.lines_above.range(above..).flat_map(wrap);
        let rows = rows.chain(viewport);
        let rows = rows.chain(self.lines_below.iter().flat_map(wrap));
        let rows = rows.chain(missing);
        (line..=last)
            .zip(rows)
            .map(|(line, (cells, starts_line))| (line, cells, starts_line))
            .skip_while(move |(line, ..)| *line < first)
    }

    /// The display position of `column` in the stored row `row`, which [`Self::row_at`] resolves.
    /// A column between two display rows belongs to the end of the first, where
    /// `Row::split_to_rows_of_length` leaves a marker.
    fn display_position(&self, (row, column): StoredPosition) -> Position {
        let height = |row: &Row| row.display_height(self.width) as isize;
        let viewport = self.viewport.len() as isize;
        let mut line = if row < 0 {
            let first = self.lines_above.len().saturating_sub(row.unsigned_abs());
            -self.lines_above.range(first..).map(height).sum::<isize>()
        } else {
            let below = usize::try_from(row - viewport).unwrap_or(0);
            let below = self.lines_below.iter().take(below);
            row.min(viewport) + below.map(height).sum::<isize>()
        };
        let mut column = column;
        if !(0..viewport).contains(&row)
            && let Some(row) = self.row_at(row)
        {
            let mut display_rows = row.display_rows(self.width).peekable();
            while let Some(cells) = display_rows.next() {
                let width = row.columns.range(cells).map(|cell| cell.width()).sum();
                if column <= width || display_rows.peek().is_none() {
                    column = column.min(width);
                    break;
                }
                column -= width;
                line += 1;
            }
        }
        Position::new(line as i32, column.min(u16::MAX as usize) as u16)
    }

    /// The text of the stored rows between two positions in them.
    fn text_between(&self, start: StoredPosition, end: StoredPosition) -> Option<String> {
        let mut text = SelectedText::default();
        for line in start.0..=end.0 {
            let Some(row) = self.row_at(line) else {
                continue;
            };
            let from = if line == start.0 { start.1 } else { 0 };
            let to = match line {
                line if line == end.0 => end.1,
                line if (0..self.viewport.len() as isize).contains(&line) => self.width,
                _ => usize::MAX,
            };
            // The end is before the first column if the output ended with a line feed.
            if to > 0 {
                text.push_cells(row.columns.iter(), from..to, row.starts_line());
            }
        }
        text.finish()
    }
    /// The line of a full [`Grid::dump_screen`] that the cursor's row is in, counted from 1.
    ///
    /// The dump begins a line where the program did. A row that goes on from the one above it is
    /// in the same line, whether the terminal wrapped it or the scrollback split it.
    pub fn cursor_line_in_dump(&self) -> usize {
        let up_to_cursor = self.viewport.iter().take(self.cursor.y + 1);
        lines_in(self.lines_above.iter().chain(up_to_cursor))
    }
    /// How many lines a full [`Grid::dump_screen`] has.
    pub(super) fn lines_in_dump(&self) -> usize {
        let on_screen_and_below = self.viewport.iter().chain(&self.lines_below);
        lines_in(self.lines_above.iter().chain(on_screen_and_below))
    }
    pub fn last_index_in_line(&self, position: &Position) -> Option<usize> {
        let position_row = self.viewport.get(position.line.get() as usize)?;
        Some(position_row.width())
    }
    pub fn word_around_position(&self, position: &Position) -> Option<(Position, Position)> {
        let position_row = self.viewport.get(position.line.get() as usize)?;
        let (index_start, index_end) = position_row
            .word_indices_around_character_index(position.column.get(), &self.word_separators)?;

        let mut position_start = Position::new(position.line.get() as i32, index_start as u16);
        let mut position_end = Position::new(position.line.get() as i32, index_end as u16);
        // A separator is its own selection even when it touches a soft wrap.
        if (index_start == 0 || index_end == position_row.width())
            && position_row.character_at(index_start).is_some_and(|cell| {
                super::row::is_selection_boundary_character(cell.character, &self.word_separators)
            })
        {
            return Some((position_start, position_end));
        }
        let mut found_line_start = position_row.starts_line();

        while !found_line_start && position_start.column.get() == 0 {
            if let Some(position_row_above) = self
                .viewport
                .get(position_start.line.get().saturating_sub(1) as usize)
            {
                let new_start_index =
                    position_row_above.word_start_index_of_last_character(&self.word_separators);
                position_start = Position::new(
                    position_start.line.get().saturating_sub(1) as i32,
                    new_start_index as u16,
                );
                found_line_start = position_row_above.starts_line();
            } else {
                break;
            }
        }

        let mut column_count_in_row = position_row.width();
        while position_end.column.get() == column_count_in_row {
            if let Some(position_row_below) =
                self.viewport.get(position_end.line.get() as usize + 1)
            {
                if position_row_below.starts_line() {
                    break;
                }
                let new_end_index =
                    position_row_below.word_end_index_of_first_character(&self.word_separators);
                position_end =
                    Position::new(position_end.line.get() as i32 + 1, new_end_index as u16);
                column_count_in_row = position_row_below.width();
            } else {
                break;
            }
        }

        Some((position_start, position_end))
    }
    pub fn canonical_line_around_position(
        &self,
        position: &Position,
    ) -> Option<(Position, Position)> {
        let position_row = self.viewport.get(position.line.get() as usize)?;

        let mut position_start = Position::new(position.line.get() as i32, 0);
        let mut position_end =
            Position::new(position.line.get() as i32, position_row.width() as u16);

        let mut found_line_start = position_row.starts_line();
        while !found_line_start {
            if let Some(row_above) = self
                .viewport
                .get(position_start.line.get().saturating_sub(1) as usize)
            {
                position_start.change_line(position_start.line.get().saturating_sub(1));
                found_line_start = row_above.starts_line();
            } else {
                break;
            }
        }

        let mut found_line_end = false;
        while !found_line_end {
            if let Some(row_below) = self.viewport.get(position_end.line.get() as usize + 1) {
                if row_below.starts_line() {
                    found_line_end = true;
                } else {
                    position_end =
                        Position::new(position_end.line.get() as i32 + 1, row_below.width() as u16);
                }
            } else {
                break;
            }
        }
        Some((position_start, position_end))
    }

    /// The stored row `line` rows below the top of the viewport, or above it if negative. That is a
    /// display row only within the viewport: a stored row elsewhere can take several.
    fn row_at(&self, line: isize) -> Option<&Row> {
        if line < 0 {
            let offset_from_end = line.unsigned_abs();
            if self.lines_above.len() >= offset_from_end {
                self.lines_above
                    .get(self.lines_above.len() - offset_from_end)
            } else {
                None
            }
        } else if (line as usize) < self.viewport.len() {
            self.viewport.get(line as usize)
        } else {
            self.lines_below.get((line as usize) - self.viewport.len())
        }
    }

    /// The command around `position`, from its `Input` (or `Output`) marker to the next marker.
    ///
    /// Not gated on `osc133_command_selection`: that option only opts out of triple-click grabbing
    /// a command, and the explicit prompt/command keybindings stay usable. `position` is in the
    /// viewport, where a stored row is a display row.
    fn osc133_command_around_position(&self, position: &Position) -> Option<(Position, Position)> {
        if !self.osc133_markers_seen {
            return None;
        }
        let first_line = -(self.lines_above.len() as isize);
        let last_line = (self.viewport.len() + self.lines_below.len()) as isize - 1;
        let clicked_line = position.line.get();
        let clicked_column = position.column.get();

        let mut latest_output = None;
        let mut selection_start = None;
        'backward: for line in (first_line..=clicked_line.min(last_line)).rev() {
            let Some(row) = self.row_at(line) else {
                continue;
            };
            for marker in row.osc133_markers.iter().rev() {
                if line == clicked_line && marker.column > clicked_column {
                    continue;
                }
                match marker.kind {
                    Osc133MarkerKind::Output => {
                        if latest_output.is_none() {
                            latest_output = Some((line, marker.column));
                        }
                    },
                    Osc133MarkerKind::Input => {
                        latest_output?;
                        selection_start = Some((line, marker.column));
                        break 'backward;
                    },
                    Osc133MarkerKind::Prompt | Osc133MarkerKind::End => {
                        latest_output?;
                        break 'backward;
                    },
                }
            }
        }
        let selection_start = selection_start.or(latest_output)?;

        let mut selection_end = None;
        'forward: for line in clicked_line.max(first_line)..=last_line {
            let Some(row) = self.row_at(line) else {
                continue;
            };
            for marker in row.osc133_markers.iter() {
                if line == clicked_line && marker.column <= clicked_column {
                    continue;
                }
                selection_end = Some((line, marker.column));
                break 'forward;
            }
        }
        let selection_end = selection_end?;

        Some((
            self.display_position(selection_start),
            self.display_position(selection_end),
        ))
    }

    /// How many display rows up the previous prompt is, or `None` when there is none above.
    ///
    /// Walks the scrollback upwards. A `Prompt` marker wins outright; an `Input` marker is
    /// remembered as a fallback for shells that only mark the command, and is used once the
    /// walk passes the `Output`/`End` of the command before it.
    fn previous_prompt_line_delta(&self) -> Option<usize> {
        if !self.osc133_markers_seen {
            return None;
        }
        let first_line = -(self.lines_above.len() as isize);
        let mut input_candidate = None;
        let delta_to =
            |marker: StoredPosition| self.display_position(marker).line.get().unsigned_abs();
        for line in (first_line..0).rev() {
            let Some(row) = self.row_at(line) else {
                continue;
            };
            for marker in row.osc133_markers.iter().rev() {
                match marker.kind {
                    Osc133MarkerKind::Prompt => return Some(delta_to((line, marker.column))),
                    Osc133MarkerKind::Input => {
                        input_candidate.get_or_insert((line, marker.column));
                    },
                    Osc133MarkerKind::Output | Osc133MarkerKind::End => {
                        if let Some(candidate) = input_candidate {
                            return Some(delta_to(candidate));
                        }
                    },
                }
            }
        }
        input_candidate.map(delta_to)
    }

    /// How many rows down the next prompt is, capped at what `lines_below` can still scroll, and
    /// the viewport row it lands on.
    fn next_prompt_line_delta(&self) -> Option<(usize, usize)> {
        if !self.osc133_markers_seen {
            return None;
        }
        let last_line = (self.viewport.len() + self.lines_below.len()) as isize - 1;
        for line in 1..=last_line {
            let Some(row) = self.row_at(line) else {
                continue;
            };
            for marker in row.osc133_markers.iter() {
                match marker.kind {
                    Osc133MarkerKind::Prompt | Osc133MarkerKind::Input => {
                        let position = self.display_position((line, marker.column));
                        let line = position.line.get().unsigned_abs();
                        let heights = self.lines_below.iter();
                        let rows_below = heights.map(|row| row.display_height(self.width)).sum();
                        let reachable_delta = line.min(rows_below);
                        return (reachable_delta > 0)
                            .then_some((reachable_delta, line - reachable_delta));
                    },
                    Osc133MarkerKind::Output | Osc133MarkerKind::End => {},
                }
            }
        }
        None
    }

    /// Returns the viewport row the prompt is on now, or `None` when there is none to scroll to.
    pub fn scroll_to_previous_prompt(&mut self) -> Option<usize> {
        let delta = self.previous_prompt_line_delta()?;
        self.move_viewport_up(delta);
        Some(0)
    }

    /// Returns the viewport row the prompt is on now, or `None` when there is none to scroll to.
    pub fn scroll_to_next_prompt(&mut self) -> Option<usize> {
        let (delta, row) = self.next_prompt_line_delta()?;
        self.move_viewport_down(delta);
        Some(row)
    }

    /// The command at the first of `rows`, or failing that the first command whose output starts
    /// in them. They are the viewport rows a client sees.
    fn osc133_command_in_rows(&self, rows: Range<usize>) -> Option<(Position, Position)> {
        let top = Position::new(rows.start as i32, 0);
        if let Some(command) = self.osc133_command_around_position(&top) {
            return Some(command);
        }
        for line in rows.start as isize..rows.end.min(self.viewport.len()) as isize {
            let Some(row) = self.row_at(line) else {
                continue;
            };
            for marker in row.osc133_markers.iter() {
                if marker.kind != Osc133MarkerKind::Output {
                    continue;
                }
                let anchor = self.display_position((line, marker.column));
                if let Some(command) = self.osc133_command_around_position(&anchor) {
                    return Some(command);
                }
            }
        }
        None
    }

    /// Selects the command at the top of `rows`, the viewport rows the client sees. Returns
    /// whether there is one.
    pub fn select_command_in_rows(&mut self, rows: Range<usize>) -> bool {
        let Some((start_position, end_position)) = self.osc133_command_in_rows(rows) else {
            return false;
        };
        let old_selection = self.selection;
        self.selection
            .set_start_and_end_positions(start_position, end_position);
        self.selection.finalize();
        self.keep_selected_text();
        let current_selection = self.selection;
        self.update_selected_lines(&old_selection, &current_selection);
        self.mark_for_rerender();
        true
    }

    fn command_output_text(&self, start: StoredPosition, end: StoredPosition) -> Option<String> {
        let output = self.text_between(start, end)?;
        let output = output
            .strip_prefix('\n')
            .map(String::from)
            .unwrap_or(output);
        if output.trim().is_empty() {
            return None;
        }
        Some(output)
    }

    /// The output of the most recent command that has both an `Output` marker and a marker
    /// after it (its `End`, or the next prompt), with the positions the text spans.
    pub fn last_completed_command_output(&self) -> Option<(String, Position, Position)> {
        if !self.osc133_markers_seen {
            return None;
        }
        let first_line = -(self.lines_above.len() as isize);
        let last_line = (self.viewport.len() + self.lines_below.len()) as isize - 1;
        let mut command_boundary: Option<StoredPosition> = None;
        for line in (first_line..=last_line).rev() {
            let Some(row) = self.row_at(line) else {
                continue;
            };
            for marker in row.osc133_markers.iter().rev() {
                let marker_position = (line, marker.column);
                if marker.kind == Osc133MarkerKind::Output
                    && let Some(output_end) = command_boundary
                    && let Some(output) = self.command_output_text(marker_position, output_end)
                {
                    let start = self.display_position(marker_position);
                    return Some((output, start, self.display_position(output_end)));
                }
                command_boundary = Some(marker_position);
            }
        }
        None
    }

    pub fn set_command_output_flash(&mut self, start: Position, end: Position) {
        let mut flash = Selection::default();
        flash.set_start_and_end_positions(start, end);
        flash.finalize();
        self.command_output_flash = Some(flash);
        self.output_buffer.update_all_lines();
        self.mark_for_rerender();
    }

    pub fn clear_command_output_flash(&mut self) -> bool {
        if self.command_output_flash.take().is_none() {
            return false;
        }
        self.output_buffer.update_all_lines();
        self.mark_for_rerender();
        true
    }

    #[cfg(test)]
    pub fn command_output_flash_is_shown(&self) -> bool {
        self.command_output_flash.is_some()
    }

    pub(super) fn update_selected_lines(
        &mut self,
        old_selection: &Selection,
        new_selection: &Selection,
    ) {
        for l in old_selection.diff(new_selection, self.height) {
            self.output_buffer.update_line(l as usize);
        }
    }
}
