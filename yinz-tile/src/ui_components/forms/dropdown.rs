//! The list a [`Select`](super::Select) or a [`Combo`](super::Combo) drops
//! under its row: which options match, which one the highlight is on, and where
//! the rows landed for hit-testing.
//!
//! This started inside `select.rs` and moved out the moment a second widget
//! needed a list, the way [`fuzzy_filter`](super::fuzzy_filter),
//! [`list_window`](super::list_window) and [`viewport`](super::viewport)
//! already had. Nothing here knows what the value of the widget above it *is* —
//! a select's value is one of the options, a combo's is whatever was typed —
//! which is exactly why the two can share it.
//!
//! ## The highlight is optional
//!
//! `None` is not "the first row": it is *nothing chosen yet*, and it is what
//! keeps a combo from replacing a genuinely new value with a suggestion the
//! user never asked for. A select re-anchors it with
//! [`Dropdown::ensure_highlight`] after every refilter, because a select with no
//! highlight has nothing to commit.

use super::fuzzy::{fuzzy_filter, Match};
use super::list::list_window;
use super::viewport::take_columns;
use super::Rect;
use super::RenderBuffer;
use crate::ui_components::Text;
use std::sync::Arc;
use unicode_width::UnicodeWidthStr;

/// Option rows a dropdown shows before it starts scrolling.
pub const DEFAULT_MAX_VISIBLE_OPTIONS: usize = 6;

/// Everything a widget with a dropdown needs from the form holding it.
///
/// `Form` reaches for this rather than for a concrete widget: "the field with an
/// open list" is a question about the list, not about what kind of field it
/// belongs to.
pub(super) trait HasDropdown {
    fn is_open(&self) -> bool;
    fn open(&mut self);
    fn close(&mut self);
    /// The widget's own row, for hit-testing. `None` until it has been drawn.
    fn row_rect(&self) -> Option<Rect>;
    fn row_contains(&self, x: usize, y: usize) -> bool;
    /// Which option a click at `(x, y)` lands on, if any are on screen.
    fn option_at(&self, x: usize, y: usize) -> Option<usize>;
    /// Shared list state for pointer navigation without committing a value.
    fn list_mut(&mut self) -> &mut Dropdown;
    /// Take the option a click landed on and close.
    fn commit_option(&mut self, index: usize) -> bool;
    fn overlay_rect(&self) -> Option<Rect>;
    fn render_overlay(&mut self, buffer: &mut RenderBuffer, max_rows: usize);
}

/// A list index only identifies an option within one revision. A form may
/// outlive its widget, so a fresh list must never reuse a pending press's
/// revision. Clones share the identity until their options change.
#[derive(Debug, Clone, Default)]
pub(super) struct OptionsRevision(Arc<()>);

impl PartialEq for OptionsRevision {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

/// A widget cloned after a list refresh can have the new options and the
/// previous draw's row indices. Share the exact hit map with the drawing form.
#[derive(Debug, Clone)]
pub(super) struct RenderedOverlay {
    pub(super) rect: Rect,
    pub(super) revision: OptionsRevision,
    rows: Arc<Vec<(usize, Rect)>>,
}

impl RenderedOverlay {
    pub(super) fn matches(&self, list: &Dropdown) -> bool {
        self.revision == list.options_revision && Arc::ptr_eq(&self.rows, &list.last_option_rects)
    }
}

#[derive(Debug, Clone)]
pub(super) struct Dropdown {
    /// Options matching the filter, best first. Only meaningful while open.
    matches: Vec<Match>,
    /// Position *within `matches`* of the row under the highlight, or nothing
    /// highlighted at all.
    highlighted: Option<usize>,
    max_visible_options: usize,
    /// The option rows currently on screen, as `(option index, rectangle)`.
    last_option_rects: Arc<Vec<(usize, Rect)>>,
    options_revision: OptionsRevision,
    /// Visible match positions, including wheel movement pending a redraw.
    window: std::ops::Range<usize>,
    keep_window: bool,
}

impl Default for Dropdown {
    fn default() -> Self {
        Dropdown {
            matches: vec![],
            highlighted: None,
            max_visible_options: DEFAULT_MAX_VISIBLE_OPTIONS,
            last_option_rects: Arc::default(),
            options_revision: OptionsRevision::default(),
            window: 0..0,
            keep_window: false,
        }
    }
}

impl Dropdown {
    pub(super) fn options_changed(&mut self) {
        self.options_revision = OptionsRevision::default();
    }

    pub(super) fn revision(&self) -> &OptionsRevision {
        &self.options_revision
    }

    pub(super) fn rendered_overlay(&self) -> Option<RenderedOverlay> {
        Some(RenderedOverlay {
            rect: self.overlay_rect()?,
            revision: self.options_revision.clone(),
            rows: self.last_option_rects.clone(),
        })
    }

    pub(super) fn set_max_visible_options(&mut self, rows: usize) {
        self.max_visible_options = rows.max(1);
    }

    #[cfg(test)]
    pub(super) fn matches(&self) -> &[Match] {
        &self.matches
    }

    pub(super) fn is_empty(&self) -> bool {
        self.matches.is_empty()
    }

    #[cfg(test)]
    pub(super) fn highlighted(&self) -> Option<usize> {
        self.highlighted
    }

    pub(super) fn set_highlighted(&mut self, position: Option<usize>) {
        self.highlighted = position.filter(|p| *p < self.matches.len());
    }

    /// The option under the highlight, as an index into the full option list.
    pub(super) fn highlighted_index(&self) -> Option<usize> {
        self.highlighted
            .and_then(|p| self.matches.get(p))
            .map(|m| m.index)
    }

    /// Where an option sits in the current matches, if it matched at all.
    pub(super) fn position_of(&self, index: usize) -> Option<usize> {
        self.matches.iter().position(|m| m.index == index)
    }

    /// Recompute the matches for `query`, keeping the highlight on a row that
    /// still exists.
    ///
    /// Narrowing the filter can leave the highlight past the end of what is
    /// left; clamping is what keeps Enter from committing nothing.
    pub(super) fn refilter(&mut self, options: &[String], query: &str) {
        self.keep_window = false;
        self.window = 0..0;
        self.matches = fuzzy_filter(options, query);
        self.highlighted = match self.highlighted {
            _ if self.matches.is_empty() => None,
            Some(position) => Some(position.min(self.matches.len() - 1)),
            None => None,
        };
    }

    /// Put the highlight on the first match when there is none and there is
    /// something to highlight — what a select wants, and a combo does not.
    pub(super) fn ensure_highlight(&mut self) {
        if self.highlighted.is_none() && !self.matches.is_empty() {
            self.highlighted = Some(0);
        }
    }

    /// Move the highlight one row, wrapping. From nothing it lands on the first
    /// row going forward and the last going backward.
    pub(super) fn move_highlight(&mut self, forward: bool) {
        self.keep_window = false;
        let count = self.matches.len();
        if count == 0 {
            return;
        }
        self.highlighted = Some(match self.highlighted {
            None if forward => 0,
            None => count - 1,
            Some(position) if forward => (position + 1) % count,
            Some(position) => (position + count - 1) % count,
        });
    }

    /// Forget the matches and the highlight. Called when a list closes.
    pub(super) fn clear(&mut self) {
        self.keep_window = false;
        self.window = 0..0;
        self.matches.clear();
        self.highlighted = None;
        self.clear_rendered();
    }

    pub(super) fn clear_rendered(&mut self) {
        // Reuse storage between draws unless a form or clone still holds the map.
        if let Some(rows) = Arc::get_mut(&mut self.last_option_rects) {
            rows.clear();
        } else {
            self.last_option_rects = Arc::default();
        }
    }

    /// The area an open dropdown covers, or `None` when it drew no rows.
    pub(super) fn overlay_rect(&self) -> Option<Rect> {
        let (_, first) = self.last_option_rects.first()?;
        Some(Rect::new(
            first.x,
            first.y,
            first.columns,
            self.last_option_rects.len(),
        ))
    }

    pub(super) fn option_at(&self, x: usize, y: usize) -> Option<usize> {
        self.last_option_rects
            .iter()
            .find(|(_, rect)| rect.contains(x, y))
            .map(|(index, _)| *index)
    }

    /// A batch can contain several hover/wheel pairs before the next draw.
    /// Track the row in the moving window, leaving click targets as drawn.
    pub(super) fn hover_row(&mut self, row: usize) -> bool {
        let Some(position) = self.window.clone().nth(row) else {
            // A refilter invalidates the window before the next draw. Keep
            // the existing hover behavior for a still-matching drawn option.
            let Some(&(index, _)) = self.last_option_rects.get(row) else {
                return false;
            };
            return self.highlight_option(index);
        };
        self.keep_window = true;
        self.highlighted.replace(position) != Some(position)
    }

    pub(super) fn scroll(&mut self, row: usize, lines: usize, down: bool) -> bool {
        let rows = self.window.len();
        if row >= rows || self.last_option_rects.len() != rows {
            return false;
        }
        // Never skip unseen choices, even with only one row of space.
        let step = lines.min(rows);
        let start = if down {
            self.window.start + step.min(self.matches.len() - self.window.end)
        } else {
            self.window.start.saturating_sub(step)
        };
        if start == self.window.start {
            return false;
        }
        self.window = start..start + rows;
        self.hover_row(row);
        true
    }

    pub(super) fn highlight_option(&mut self, index: usize) -> bool {
        self.keep_window = false;
        match self.position_of(index) {
            Some(position) if Some(position) != self.highlighted => {
                self.highlighted = Some(position);
                true
            },
            _ => false,
        }
    }

    /// Draw the list under `row`, in at most `max_rows` rows, over whatever is
    /// already there.
    pub(super) fn render(
        &mut self,
        buffer: &mut RenderBuffer,
        options: &[String],
        row: Rect,
        max_rows: usize,
    ) {
        let rects = Arc::make_mut(&mut self.last_option_rects);
        rects.clear();
        let visible_rows = self.max_visible_options.min(max_rows);
        if !self.keep_window || self.window.len() != visible_rows.min(self.matches.len()) {
            let (start, _, end) = list_window(self.matches.len(), visible_rows, self.highlighted);
            self.window = start..end;
            self.keep_window = false;
        }

        for (offset, position) in self.window.clone().enumerate() {
            let Some(matched) = self.matches.get(position) else {
                continue;
            };
            let Some(option) = options.get(matched.index) else {
                continue;
            };
            let y = row.y + 1 + offset;
            // Padded to the full width so the row underneath is covered rather
            // than showing through to the right of a short option.
            let label = take_columns(option, row.columns);
            let padding = " ".repeat(row.columns.saturating_sub(label.width()));
            let mut text = Text::new(format!("{}{}", label, padding));
            let shown_chars = label.chars().count();
            let indices: Vec<usize> = matched
                .indices
                .iter()
                .copied()
                .filter(|i| *i < shown_chars)
                .collect();
            if !indices.is_empty() {
                text = text.color_indices(3, indices);
            }
            if Some(position) == self.highlighted {
                text = text.selected();
            }
            buffer.text(text, row.x, y, Some(row.columns), None);
            rects.push((matched.index, Rect::new(row.x, y, row.columns, 1)));
        }
    }
}

#[cfg(test)]
#[path = "unit/dropdown.rs"]
mod tests;
