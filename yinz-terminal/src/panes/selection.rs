use std::{collections::HashSet, ops::Range};

use yinz_types::position::Position;

// The selection is empty when start == end
// it includes the character at start, and everything before end.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Selection {
    pub start: Position,
    pub end: Position,
    active: bool, // used to handle moving the selection up and down
    last_added_word_position: Option<(Position, Position)>, // (start / end)
    last_added_line_index: Option<isize>,
}

impl Selection {
    pub fn start(&mut self, start: Position) {
        self.active = true;
        self.start = start;
        self.end = start;
    }

    pub fn to(&mut self, to: Position) {
        self.end = to
    }

    pub fn end(&mut self, end: Position) {
        self.active = false;
        self.end = end;
    }

    pub fn finalize(&mut self) {
        self.active = false;
    }

    pub fn set_start_and_end_positions(&mut self, start: Position, end: Position) {
        self.active = true;
        self.start = start;
        self.end = end;
        self.last_added_word_position = Some((start, end));
        self.last_added_line_index = Some(start.line.get());
    }
    pub fn add_word_to_position(&mut self, word_start: Position, word_end: Position) {
        let Some((last_start, last_end)) = self
            .last_added_word_position
            .replace((word_start, word_end))
        else {
            return;
        };
        if (last_start, last_end) == (word_start, word_end) {
            return;
        }

        let above = word_start.line < last_start.line;
        let below = word_end.line > last_end.line;
        if above && word_start.line < self.start.line {
            self.start = word_start;
        } else if below && word_end.line > self.end.line {
            self.end = word_end;
        } else if below && word_start.line > self.start.line {
            self.start = word_start;
        } else if above && word_end.line < self.end.line {
            self.end = word_end;
        } else if word_end.column <= last_start.column
            && self.start.line == word_start.line
            && self.start.column > word_start.column
        {
            self.start.column = word_start.column;
        } else if last_start.column == word_end.column
            || (word_start.column >= last_end.column
                && self.end.line == word_end.line
                && self.end.column < word_end.column)
        {
            self.end.column = word_end.column;
        } else if last_end.column == word_start.column {
            self.start.column = word_start.column;
        }
    }

    pub fn add_line_to_position(&mut self, line_index: isize, last_index_in_line: usize) {
        let Some(last) = self.last_added_line_index.replace(line_index) else {
            return;
        };
        if line_index < last && line_index < self.start.line.get() {
            self.start = Position::new(line_index as i32, 0);
        } else if (line_index > last && line_index > self.end.line.get())
            || (line_index < last && line_index < self.end.line.get())
        {
            self.end = Position::new(line_index as i32, last_index_in_line as u16);
        } else if line_index > last && line_index > self.start.line.get() {
            self.start = Position::new(line_index as i32, 0);
        }
    }

    pub fn contains(&self, row: usize, col: usize) -> bool {
        let row = row as isize;
        let (start, end) = if self.start <= self.end {
            (self.start, self.end)
        } else {
            (self.end, self.start)
        };

        if (start.line.get()) < row && row < end.line.get() {
            return true;
        }
        if start.line == end.line {
            return row == start.line.get() && start.column.get() <= col && col < end.column.get();
        }
        if start.line.get() == row && col >= start.column.get() {
            return true;
        }
        end.line.get() == row && col < end.column.get()
    }

    pub fn contains_row(&self, row: usize) -> bool {
        let row = row as isize;
        let (start, end) = if self.start <= self.end {
            (self.start, self.end)
        } else {
            (self.end, self.start)
        };
        start.line.get() <= row && end.line.get() >= row
    }

    /// The columns [`Self::contains`] accepts on `row`, cut at `end`. `None` when there are none.
    pub(crate) fn columns_in_row(&self, row: usize, end: usize) -> Option<Range<usize>> {
        if !self.contains_row(row) {
            return None;
        }
        let row = row as isize;
        let Selection {
            start: first,
            end: last,
            ..
        } = self.sorted();
        let from = if first.line.get() == row {
            first.column.get()
        } else {
            0
        };
        let to = if last.line.get() == row {
            last.column.get().min(end)
        } else {
            end
        };
        (from < to).then_some(from..to)
    }

    pub fn is_empty(&self) -> bool {
        self.start == self.end
    }

    pub fn is_active(&self) -> bool {
        self.active
    }

    /// Exchange the anchor and the moving end, so subsequent movement drives the other side.
    /// `end` stays the live point by construction, which keeps `move_up`/`move_down` correct.
    pub fn swap_ends(&mut self) {
        std::mem::swap(&mut self.start, &mut self.end);
    }

    pub fn reset(&mut self) {
        self.active = false;
        self.start = Position::new(0, 0);
        self.end = self.start;
    }

    pub fn sorted(&self) -> Self {
        let (start, end) = if self.start <= self.end {
            (self.start, self.end)
        } else {
            (self.end, self.start)
        };
        Self {
            start,
            end,
            active: self.active,
            last_added_word_position: self.last_added_word_position,
            last_added_line_index: self.last_added_line_index,
        }
    }

    pub fn line_indices(&self) -> std::ops::RangeInclusive<isize> {
        let sorted = self.sorted();
        sorted.start.line.get()..=sorted.end.line.get()
    }

    pub fn move_up(&mut self, lines: usize) {
        self.start
            .change_line(self.start.line.get() - lines as isize);
        if !self.active {
            self.end.change_line(self.end.line.get() - lines as isize);
        }
    }

    pub fn move_down(&mut self, lines: usize) {
        self.start
            .change_line(self.start.line.get() + lines as isize);
        if !self.active {
            self.end.change_line(self.end.line.get() + lines as isize);
        }
    }
    pub fn offset(mut self, offset_x: usize, offset_y: usize) -> Self {
        self.start
            .change_line(self.start.line.get() + offset_y as isize);
        self.end
            .change_line(self.end.line.get() + offset_y as isize);
        self.start.change_column(self.start.column.get() + offset_x);
        self.end.change_column(self.end.column.get() + offset_x);
        self
    }

    /// Return an iterator over the line indices, up to max, that are not present in both self and other,
    /// except for the indices of the first and last line of both self and s2, that are always included.
    pub fn diff(&self, other: &Self, max: usize) -> impl Iterator<Item = isize> + use<> {
        let mut lines_to_update = HashSet::new();

        lines_to_update.insert(self.start.line.get());
        lines_to_update.insert(self.end.line.get());
        lines_to_update.insert(other.start.line.get());
        lines_to_update.insert(other.end.line.get());

        let old_lines: HashSet<isize> = self.get_visible_indices(max).collect();
        let new_lines: HashSet<isize> = other.get_visible_indices(max).collect();

        old_lines.symmetric_difference(&new_lines).for_each(|&l| {
            let _ = lines_to_update.insert(l);
        });

        lines_to_update
            .into_iter()
            .filter(move |&l| l >= 0 && l < max as isize)
    }

    fn get_visible_indices(&self, max: usize) -> Range<isize> {
        let Selection { start, end, .. } = self.sorted();
        let start = start.line.get().max(0);
        let end = end.line.get().min(max as isize);
        start..end
    }
}

#[cfg(test)]
#[path = "./unit/selection_tests.rs"]
mod selection_tests;
