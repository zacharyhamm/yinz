use super::Selection;
use crate::panes::terminal_character::attaches_to_preceding_cell;
use crate::panes::terminal_character::TerminalCharacter;
use crate::panes::{Grid, Row};
use std::borrow::Cow;
use std::collections::VecDeque;
use std::ops::Range;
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
}

/// Prepared once for a viewport scan or a run of scroll steps.
pub(super) struct RowSearch {
    needle: Vec<char>,
    prefix: Vec<usize>,
    case_insensitive: bool,
    whole_word_only: bool,
    width: usize,
    alternate_screen: bool,
}

impl RowSearch {
    pub(super) fn new(grid: &Grid) -> Self {
        let search = &grid.search_results;
        // Match base characters, so a copied string with combining marks still finds its cells.
        let needle: Vec<char> = search
            .needle
            .chars()
            .filter(|c| !attaches_to_preceding_cell(*c))
            .collect();
        let mut pattern = Self {
            prefix: vec![0; needle.len()],
            needle,
            case_insensitive: search.case_insensitive,
            whole_word_only: search.whole_word_only,
            width: grid.width,
            alternate_screen: grid.is_alternate_mode_active(),
        };
        // KMP: prefix[i] is the longest proper prefix that also ends at i.
        for i in 1..pattern.needle.len() {
            pattern.prefix[i] = pattern.advance(pattern.prefix[i - 1], pattern.needle[i]);
        }
        pattern
    }

    fn advance(&self, mut matched: usize, character: char) -> usize {
        loop {
            if self.matches(character, self.needle[matched]) {
                return matched + 1;
            }
            if matched == 0 {
                return 0;
            }
            matched = self.prefix[matched - 1];
        }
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
        visible_rows: usize,
    ) -> Vec<Selection> {
        let mut res = Vec::new();
        let row = &viewport[ridx];
        if self.needle.is_empty() || row.columns.is_empty() {
            return res;
        }

        // A repainted alternate screen can still store cells past the new margin.
        // Only a cut edge breaks a wrap. Scrollback keeps its full logical rows,
        // and on the primary screen a wide cell can occupy a one-column row.
        let search_cells = |row: &'a Row, visible: bool| {
            if !visible || (!self.alternate_screen && self.width == 1 && row.columns.len() == 1) {
                return (row.columns.iter(), false);
            }
            let (shown, _) = row.cells_within(self.width);
            (row.columns.range(..shown), row.is_cut_within(self.width))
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
        let (starts, cut) = search_cells(row, true);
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
        let start_count = starts.len();
        let mut rows = std::iter::once(starts).chain(tail);
        let mut end_line = ridx;
        let mut seen = 0;
        let mut matched = 0;
        let mut start_index = 0;
        let mut start_column = 0;
        while let Some(mut cells) = rows.next() {
            let mut end = 0;
            while let Some(cell) = cells.next() {
                // Only stored rows below the viewport need reflow.
                if end_line >= visible_rows && end > 0 && end + cell.width() > self.width {
                    end_line += 1;
                    end = 0;
                }
                end += cell.width();
                seen += 1;
                matched = self.advance(matched, cell.character);
                // Even the longest surviving prefix must start on the requested row.
                let start = seen - matched;
                if start >= start_count {
                    return res;
                }
                if matched < self.needle.len() {
                    continue;
                }

                // Starts advance monotonically, so each cell's width is counted just once.
                for skipped in row.columns.range(start_index..start) {
                    start_column += skipped.width();
                    previous = Some(skipped.character);
                }
                start_index = start;
                if self.whole_word_only {
                    let after = cells
                        .clone()
                        .next()
                        .or_else(|| rows.clone().flatten().next());
                    if !is_word_boundary(previous) || !is_word_boundary(after.map(|c| c.character))
                    {
                        matched = self.prefix[matched - 1];
                        continue;
                    }
                }
                let mut selection = Selection::default();
                selection.start(Position::new(ridx as i32, start_column as u16));
                selection.end(Position::new(end_line as i32, end as u16));
                res.push(selection);
                // Accepted matches on a row do not overlap.
                matched = 0;
                if end_line != ridx {
                    return res;
                }
            }
            if seen - matched >= start_count {
                break;
            }
            end_line += 1;
        }
        res
    }
}

/// The visible part of a line about to be joined with scrollback. Offsets
/// count terminal columns across wraps, so moving a break preserves them.
pub(super) struct SearchReflow {
    rows: Range<usize>,
    retained_width: usize,
    active_offset: Option<usize>,
}

impl SearchResult {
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

    /// Called after removing the outgoing row, before bringing in the next.
    pub(super) fn before_reflow(
        &self,
        direction: SearchDirection,
        viewport: &VecDeque<Row>,
        joining: bool,
    ) -> Option<SearchReflow> {
        if !joining || self.needle.is_empty() || viewport.is_empty() {
            return None;
        }
        let retained = match direction {
            SearchDirection::Up => 0..viewport.iter().take_while(|row| !row.is_canonical).count(),
            SearchDirection::Down => {
                viewport.iter().rposition(Row::starts_line).unwrap_or(0)..viewport.len()
            },
        };
        let active_offset = self.active.and_then(|hit| {
            let line = hit.start.line() - isize::from(direction == SearchDirection::Down);
            let line = usize::try_from(line).ok()?;
            retained.contains(&line).then(|| {
                viewport
                    .range(retained.start..line)
                    .map(Row::width)
                    .sum::<usize>()
                    + hit.start.column()
            })
        });
        Some(SearchReflow {
            rows: retained.start..retained.end + 1,
            retained_width: viewport.range(retained).map(Row::width).sum(),
            active_offset,
        })
    }

    /// Move existing highlights with the text, then search the newly exposed cells.
    pub(super) fn scroll<'a>(
        &mut self,
        direction: SearchDirection,
        viewport: &'a VecDeque<Row>,
        rows_above: impl Iterator<Item = &'a Row> + Clone,
        rows_below: impl Iterator<Item = &'a Row> + Clone,
        search: &RowSearch,
        reflow: Option<SearchReflow>,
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
        let search_row = |line| {
            search.search_row(
                line,
                viewport,
                rows_above.clone(),
                rows_below.clone(),
                viewport.len(),
            )
        };
        let (hits, found) = if let Some(reflow) = reflow {
            let rows = reflow.rows.start..reflow.rows.end.min(viewport.len());
            let added_above = match direction {
                SearchDirection::Up => viewport
                    .range(rows.clone())
                    .map(Row::width)
                    .sum::<usize>()
                    .saturating_sub(reflow.retained_width),
                SearchDirection::Down => 0,
            };
            let active = reflow.active_offset.map(|offset| offset + added_above);
            if active.is_some() {
                self.active = None;
            }
            self.selections
                .retain(|hit| !rows.contains(&(hit.start.line() as usize)));
            // A newly visible start can be on a retained row. A match whose
            // end merely moved should not stop navigation.
            let mut found = false;
            let mut offset = 0;
            let mut hits = Vec::new();
            for line in rows {
                for hit in search_row(line) {
                    let start = offset + hit.start.column();
                    if Some(start) == active {
                        self.active = Some(hit);
                    }
                    found |= match direction {
                        SearchDirection::Up => start < added_above,
                        SearchDirection::Down => start >= reflow.retained_width,
                    };
                    hits.push(hit);
                }
                offset += viewport[line].width();
            }
            (hits, found)
        } else {
            let hits = search_row(match direction {
                SearchDirection::Up => 0,
                SearchDirection::Down => viewport.len() - 1,
            });
            let found = !hits.is_empty();
            (hits, found)
        };
        if !hits.is_empty() {
            match direction {
                SearchDirection::Up => drop(self.selections.splice(..0, hits)),
                SearchDirection::Down => self.selections.extend(hits),
            }
        }
        found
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
        let was_scrolled = self.is_scrolled;
        if self.search_viewport_again(dir)
            || self.search_viewport_move(dir)
            || (self.search_results.wrap_search && self.search_viewport_wrap(dir))
        {
            self.reveal_active_match();
        } else {
            // Scrolling back to the bottom can clear the scroll flag.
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

    // Reflow preserves the number of columns before a hit, even if its start changes rows.
    fn search_start_offset(&self, start: Position) -> usize {
        start.column()
            + self
                .viewport
                .iter()
                .take(start.line() as usize)
                .map(Row::width)
                .sum::<usize>()
    }

    fn refresh_search_at(&mut self, mut offset: usize) {
        // Scrolling already invalidated the whole viewport.
        self.search_results.selections.clear();
        self.search_viewport();
        let start = self.viewport.iter().enumerate().find_map(|(line, row)| {
            let width = row.width();
            if offset < width {
                return Some(Position::new(line as i32, offset as u16));
            }
            offset -= width;
            None
        });
        self.search_results.active = self
            .search_results
            .selections
            .iter()
            .find(|hit| Some(hit.start) == start)
            .copied();
    }

    fn reveal_active_match(&mut self) {
        let Some(active) = self.search_results.active else {
            return;
        };
        if active.start.line() <= 0 || active.end.line() < self.height as isize {
            return;
        }
        // The first step can rewrap the bottom line and change the hit's end.
        if self.scroll_down_rows(1, false).steps == 0 {
            return;
        }

        // The line now fits the current width. Reveal the rest while keeping the start visible.
        if let Some(active) = self.search_results.active {
            let hidden = (active.end.line() as usize + 1).saturating_sub(self.height);
            let rows = hidden.min(active.start.line() as usize);
            if rows > 0 {
                self.scroll_down_rows(rows, false);
            }
        }
    }

    fn search_viewport_move(&mut self, dir: SearchDirection) -> bool {
        let active = self
            .search_results
            .active
            .map(|hit| self.search_start_offset(hit.start));
        // Scroll row by row until a row brings a match or the scrollback ends, in one run so a
        // long line is split once.
        let scrolled = match dir {
            SearchDirection::Up => self.scroll_up_rows(usize::MAX, true),
            SearchDirection::Down => self.scroll_down_rows(usize::MAX, true),
        };
        if scrolled.found_search_match && self.search_viewport_again(dir) {
            return true;
        }
        if scrolled.steps == 0 {
            return false;
        }
        // On a miss, skip searching the same rows again on the way back. Only an
        // existing hit needs its coordinates refreshed in case the text rewrapped.
        let search = std::mem::take(&mut self.search_results);
        match dir {
            SearchDirection::Up => self.scroll_down_rows(scrolled.steps, false),
            SearchDirection::Down => self.scroll_up_rows(scrolled.steps, false),
        };
        self.search_results = search;
        if let Some(offset) = active {
            self.refresh_search_at(offset);
        }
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
