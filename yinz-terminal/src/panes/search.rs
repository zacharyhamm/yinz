use super::Selection;
use crate::panes::terminal_character::attaches_to_preceding_cell;
use crate::panes::terminal_character::TerminalCharacter;
use crate::panes::{Grid, Row};
use std::borrow::Cow;
use std::collections::VecDeque;
use yinz_types::input::actions::SearchDirection;
use yinz_types::position::Position;

fn is_word_boundary(c: Option<char>) -> bool {
    c.is_none_or(|c| !c.is_alphanumeric() && c != '_')
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct SearchResult {
    // What we have already found in the viewport
    pub selections: Vec<Selection>,
    // Which of the selections we found is currently 'active' (highlighted differently)
    pub active: Option<Selection>,
    // What we are looking for
    pub needle: String,
    // Does case matter?
    pub case_insensitive: bool,
    // Only search whole words, not parts inside a word
    pub whole_word_only: bool,
    // Jump from the bottom to the top (or vice versa), if we run out of lines to search
    pub wrap_search: bool,
}

impl SearchResult {
    /// This is only used for Debug formatting Grid, which itself is only used
    /// for tests.
    pub(crate) fn mark_search_results_in_row(&self, row: &mut Cow<Row>, ridx: usize) {
        for s in &self.selections {
            if s.contains_row(ridx) {
                let replacement_char = if Some(s) == self.active.as_ref() {
                    '_'
                } else {
                    '#'
                };

                let start = if ridx as isize == s.start.line() {
                    s.start.column()
                } else {
                    0
                };
                let end = if ridx as isize == s.end.line() {
                    s.end.column()
                } else {
                    row.width()
                };
                let mut column = 0;
                let columns = row
                    .columns
                    .iter()
                    .flat_map(|character| {
                        let selected = (start..end).contains(&column);
                        column += character.width();
                        if selected {
                            vec![TerminalCharacter::new(replacement_char); character.width()]
                        } else {
                            vec![character.clone()]
                        }
                    })
                    .collect();
                *row.to_mut() = Row::from_columns(columns);
            }
        }
    }

    pub fn has_modifiers_set(&self) -> bool {
        self.wrap_search || self.whole_word_only || self.case_insensitive
    }

    fn matches(&self, a: char, b: char) -> bool {
        if a == b || !self.case_insensitive {
            return a == b;
        }
        if a.is_ascii() && b.is_ascii() {
            return a.eq_ignore_ascii_case(&b);
        }
        // Fold per cell so a Unicode case variant keeps its original terminal coordinates.
        unicase::eq(a.encode_utf8(&mut [0; 4]), b.encode_utf8(&mut [0; 4]))
    }

    /// Find matches starting on one display row. Rows outside the viewport are nearest first.
    /// A soft wrap is neither a word boundary nor a reason to stop matching.
    pub(super) fn search_row<'a>(
        &self,
        ridx: usize,
        viewport: &'a VecDeque<Row>,
        rows_above: impl Iterator<Item = &'a Row>,
        rows_below: impl Iterator<Item = &'a Row> + Clone,
        grid_width: usize,
        visible_rows: usize,
    ) -> Vec<Selection> {
        let mut res = Vec::new();
        let row = &viewport[ridx];
        if self.needle.is_empty() || row.columns.is_empty() {
            return res;
        }

        // Match base characters, so a copied string with combining marks still finds its cells.
        let needle: Vec<char> = self
            .needle
            .chars()
            .filter(|c| !attaches_to_preceding_cell(*c))
            .collect();
        let Some((&first, rest)) = needle.split_first() else {
            return res;
        };

        // A repainted alternate screen can still store cells past the new margin.
        // Only a cut edge breaks a wrap. Scrollback keeps its full logical rows,
        // and a wide character alone in a one-column pane occupies its own row.
        let search_cells = |row: &'a Row, visible: bool| {
            if !visible || (grid_width == 1 && row.columns.len() == 1) {
                return (row.columns.iter(), false);
            }
            let (shown, _) = row.cells_within(grid_width);
            (row.columns.range(..shown), row.is_cut_within(grid_width))
        };
        let mut previous = None;
        if self.whole_word_only && !row.starts_line() {
            for (distance, above) in viewport.range(..ridx).rev().chain(rows_above).enumerate() {
                let (mut cells, cut) = search_cells(above, distance < ridx);
                if cut {
                    break;
                }
                previous = cells.next_back().map(|cell| cell.character);
                if previous.is_some() || above.starts_line() {
                    break;
                }
            }
        }
        let (mut starts, cut) = search_cells(row, true);
        let tail = viewport
            .range(ridx + 1..visible_rows)
            .chain(rows_below)
            .enumerate()
            .scan(cut, |previous_cut, (offset, row)| {
                if *previous_cut || row.starts_line() {
                    return None;
                }
                let (cells, cut) = search_cells(row, ridx + 1 + offset < visible_rows);
                *previous_cut = cut;
                Some(cells)
            });
        let mut column = 0;
        let mut resume = 0;
        // Probe each possible start independently. A failed prefix can itself contain a hit.
        'starts: while let Some(cell) = starts.next() {
            let start = column;
            column += cell.width();
            let before = previous.replace(cell.character);
            if start < resume
                || !self.matches(cell.character, first)
                || (self.whole_word_only && !is_word_boundary(before))
            {
                continue;
            }

            let mut following = tail.clone();
            let mut cells = starts.clone();
            let mut end_line = ridx;
            let mut end = column;
            for &expected in rest {
                while cells.len() == 0 {
                    let Some(next) = following.next() else {
                        break 'starts;
                    };
                    cells = next;
                    end_line += 1;
                    end = 0;
                }
                let Some(next) = cells.next() else {
                    break 'starts;
                };
                if !self.matches(next.character, expected) {
                    continue 'starts;
                }
                // Only stored rows below the viewport need reflow.
                if end_line >= visible_rows && end > 0 && end + next.width() > grid_width {
                    end_line += 1;
                    end = 0;
                }
                end += next.width();
            }
            if self.whole_word_only {
                let after = cells.next().or_else(|| following.flatten().next());
                if !is_word_boundary(after.map(|c| c.character)) {
                    continue;
                }
            }
            let mut selection = Selection::default();
            selection.start(Position::new(ridx as i32, start as u16));
            selection.end(Position::new(end_line as i32, end as u16));
            res.push(selection);
            if end_line != ridx {
                break;
            }
            resume = end;
        }
        res
    }

    pub(crate) fn move_active_selection_to_next(&mut self) {
        if let Some(active_idx) = self.active {
            self.active = self
                .selections
                .iter()
                .skip_while(|s| *s != &active_idx)
                .nth(1)
                .cloned();
        } else {
            self.active = self.selections.first().cloned();
        }
    }

    pub(crate) fn move_active_selection_to_prev(&mut self) {
        if let Some(active_idx) = self.active {
            self.active = self
                .selections
                .iter()
                .rev()
                .skip_while(|s| *s != &active_idx)
                .nth(1)
                .cloned();
        } else {
            self.active = self.selections.last().cloned();
        }
    }

    pub(crate) fn unset_active_selection_if_nonexistent(&mut self) {
        if let Some(active_idx) = self.active
            && !self.selections.contains(&active_idx)
        {
            self.active = None;
        }
    }

    /// Move existing highlights with the text, then search the newly exposed row.
    pub(crate) fn scroll<'a>(
        &mut self,
        direction: SearchDirection,
        viewport: &'a VecDeque<Row>,
        rows_above: impl Iterator<Item = &'a Row>,
        rows_below: impl Iterator<Item = &'a Row> + Clone,
        grid_width: usize,
    ) -> bool {
        for selection in self.selections.iter_mut().chain(self.active.iter_mut()) {
            match direction {
                SearchDirection::Up => selection.move_down(1),
                SearchDirection::Down => selection.move_up(1),
            }
        }
        self.adjust_selections_to_moved_viewport(viewport.len());
        if self.needle.is_empty() || viewport.is_empty() {
            return false;
        }
        let ridx = match direction {
            SearchDirection::Up => 0,
            SearchDirection::Down => viewport.len() - 1,
        };
        let found = self.search_row(
            ridx,
            viewport,
            rows_above,
            rows_below,
            grid_width,
            viewport.len(),
        );
        if found.is_empty() {
            return false;
        }
        match direction {
            SearchDirection::Up => drop(self.selections.splice(..0, found)),
            SearchDirection::Down => self.selections.extend(found),
        }
        true
    }

    fn adjust_selections_to_moved_viewport(&mut self, grid_height: usize) {
        // Throw out all search-results outside of the new viewport
        self.selections
            .retain(|s| (s.start.line() as usize) < grid_height && s.end.line() >= 0);
        // If we have thrown out the active element, set it to None
        self.unset_active_selection_if_nonexistent();
    }
}

impl Grid {
    pub fn search_down(&mut self) {
        self.search_scrollbuffer(SearchDirection::Down);
    }

    pub fn search_up(&mut self) {
        self.search_scrollbuffer(SearchDirection::Up);
    }

    pub fn clear_search(&mut self) {
        if !self.search_results.selections.is_empty() {
            self.mark_for_rerender();
        }
        self.clear_search_highlights();
        self.search_results = Default::default();
    }

    fn clear_search_highlights(&mut self) {
        while let Some(selection) = self.search_results.selections.pop() {
            self.invalidate_search_highlight(&selection);
        }
    }

    pub fn set_search_string(&mut self, needle: &str) {
        self.clear_search_highlights();
        self.search_results.active = None;
        self.search_results.needle = needle.to_string();
        if needle.is_empty() {
            return;
        }
        self.search_viewport();
        // If the current viewport does not contain any hits,
        // we jump around until we find something. Starting
        // going backwards.
        if self.search_results.selections.is_empty() {
            self.search_up();
        }
        if self.search_results.selections.is_empty() {
            self.search_down();
        }
        // We still don't want to pre-select anything at this stage
        self.search_results.active = None;
        self.is_scrolled = true;
    }

    pub fn toggle_search_case_sensitivity(&mut self) {
        self.search_results.case_insensitive = !self.search_results.case_insensitive;
        self.clear_search_highlights();
        self.search_viewport();
        // Maybe the selection we had is now gone
        self.search_results.unset_active_selection_if_nonexistent();
    }

    pub fn toggle_search_wrap(&mut self) {
        self.search_results.wrap_search = !self.search_results.wrap_search;
    }

    pub fn toggle_search_whole_words(&mut self) {
        self.search_results.whole_word_only = !self.search_results.whole_word_only;
        self.clear_search_highlights();
        self.search_results.active = None;
        self.search_viewport();
        // Maybe the selection we had is now gone
        self.search_results.unset_active_selection_if_nonexistent();
    }

    fn search_scrollbuffer(&mut self, dir: SearchDirection) {
        let previous_active = self.search_results.active;
        let was_scrolled = self.is_scrolled;
        if self.search_viewport_again(dir)
            || self.search_viewport_move(dir)
            || (self.search_results.wrap_search && self.search_viewport_wrap(dir))
        {
            self.reveal_active_match();
        } else {
            // Scrolling back restores the text, but can drop the active match or
            // clear the scroll flag when the original viewport was at the bottom.
            self.search_results.active = previous_active;
            self.is_scrolled = was_scrolled;
        }
    }

    fn search_viewport_again(&mut self, dir: SearchDirection) -> bool {
        let edge = match dir {
            SearchDirection::Up => self.search_results.selections.first(),
            SearchDirection::Down => self.search_results.selections.last(),
        };
        if edge.is_none() || self.search_results.active.as_ref() == edge {
            return false;
        }
        if let Some(active) = self.search_results.active {
            self.invalidate_search_highlight(&active);
        }
        match dir {
            SearchDirection::Up => self.search_results.move_active_selection_to_prev(),
            SearchDirection::Down => self.search_results.move_active_selection_to_next(),
        }
        if let Some(active) = self.search_results.active {
            self.invalidate_search_highlight(&active);
        }
        self.search_results.active.is_some()
    }

    fn reveal_active_match(&mut self) {
        // A match can begin on screen and continue below it. Reveal as much as fits while
        // keeping the start on screen. Scrolling moves the active highlight along with it.
        if let Some(active) = self.search_results.active {
            let hidden = (active.end.line() as usize + 1).saturating_sub(self.height);
            let rows = hidden.min(active.start.line() as usize);
            if rows > 0 {
                self.scroll_down_rows(rows, false);
            }
        }
    }

    fn search_viewport_move(&mut self, dir: SearchDirection) -> bool {
        // Scroll row by row until a row brings a match or the scrollback ends, in one run so a
        // long line is split once.
        let scrolled = match dir {
            SearchDirection::Up => self.scroll_up_rows(usize::MAX, true),
            SearchDirection::Down => self.scroll_down_rows(usize::MAX, true),
        };
        if scrolled.found_search_match && self.search_viewport_again(dir) {
            return true;
        }
        match dir {
            SearchDirection::Up => self.scroll_down_rows(scrolled.steps, false),
            SearchDirection::Down => self.scroll_up_rows(scrolled.steps, false),
        };
        false
    }

    fn search_viewport_wrap(&mut self, dir: SearchDirection) -> bool {
        let rows = self.move_viewport_to_opposite_end(dir);
        if self.search_results.selections.is_empty() {
            // The original viewport has already been searched. A miss must stop there.
            match dir {
                SearchDirection::Up => self.scroll_up_rows(rows, true),
                SearchDirection::Down => self.scroll_down_rows(rows, true),
            };
        }
        if let SearchDirection::Down = dir
            && let Some(first) = self.search_results.selections.first()
        {
            // Align the first match with the top when wrapping forward.
            let rows = usize::try_from(first.start.line()).unwrap_or_default();
            self.scroll_down_rows(rows, false);
        }
        // Start at the opposite end even if the old match is still visible.
        self.search_results.active = None;
        self.search_viewport_again(dir)
    }

    fn move_viewport_to_opposite_end(&mut self, dir: SearchDirection) -> usize {
        match dir {
            // Go to the bottom
            SearchDirection::Up => self.scroll_down_rows(usize::MAX, false).steps,
            // Go to the top
            SearchDirection::Down => self.scroll_up_rows(usize::MAX, false).steps,
        }
    }
}
