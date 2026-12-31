//! Which part of the shared grid each client sees.
//!
//! The emulator can be larger or smaller than the rectangle a client has for it, because another
//! viewer's text size sized it. Each client then looks at its own part of the one grid, with
//! blanks where the grid ends. This is
//! session state: it is never saved, migrated or moved to another session.
use super::*;
use crate::pane::{ClientView, FakeCursorCells, OwnGridView};
use std::ops::Range as Span;

#[derive(Default)]
pub(super) struct View {
    /// The first grid cell the client sees: in its own grid if it has one, else in the frame.
    offset: (usize, usize),
    /// Set by a pan, until the client asks to follow the cursor again.
    manual: bool,
    /// The size of the client's own grid.
    own_grid: Option<(usize, usize)>,
    /// The first grid cell in the frame. Equal to `offset` without an own grid. With one it is
    /// the part of the client's view that the frame beneath the grid can hold, which is what
    /// watchers of this client see.
    frame: (usize, usize),
    /// What the client's last complete paint showed. `None` for the whole grid.
    painted: Option<ClientView>,
    /// The last jump the client left to follow the cursor.
    left_jump: u64,
}

/// Where the last search or prompt jump landed in the grid. Like the cursor, it is a place on the
/// screen and not in the text, so scrolling on from it does not move a view.
pub(super) struct Jump {
    serial: u64,
    columns: Span<usize>,
    rows: Span<usize>,
}

/// Move a window of `size` cells at `offset` the smallest distance that shows `cells`.
fn follow(offset: usize, size: usize, cells: &Span<usize>) -> usize {
    if cells.start < offset || cells.len() > size {
        cells.start
    } else if cells.end > offset + size {
        cells.end - size
    } else {
        offset
    }
}

fn clamp(offset: (usize, usize), size: (usize, usize), logical: (usize, usize)) -> (usize, usize) {
    (
        offset.0.min(logical.0.saturating_sub(size.0)),
        offset.1.min(logical.1.saturating_sub(size.1)),
    )
}

/// One axis of the frame's offset. The frame shows part of the client's own view, or all of the
/// view and more where it is the larger of the two.
fn frame_axis(
    previous: usize,
    size: usize,
    own: Span<usize>,
    logical: usize,
    cursor: Option<&Span<usize>>,
) -> usize {
    let (first, last) = if size <= own.len() {
        (own.start, own.end - size)
    } else {
        (
            own.end.saturating_sub(size),
            own.start.min(logical.saturating_sub(size)),
        )
    };
    cursor
        .map_or(previous, |cells| follow(previous, size, cells))
        .clamp(first, last)
}

/// `position` within a window at `offset`, or `None` outside its `size`.
fn within(
    (x, y): (usize, usize),
    offset: (usize, usize),
    size: (usize, usize),
) -> Option<(usize, usize)> {
    let (x, y) = (x.checked_sub(offset.0)?, y.checked_sub(offset.1)?);
    (x < size.0 && y < size.1).then_some((x, y))
}

impl TerminalPane {
    fn content_size(&self) -> (usize, usize) {
        (self.get_content_columns(), self.get_content_rows())
    }

    /// Whether another pane tab is selected and the pane shows its loading message instead of
    /// the shell.
    pub(super) fn shows_tab_placeholder(&self) -> bool {
        self.pane_tabs.as_ref().is_some_and(|tabs| {
            tabs.tabs[tabs.active].pane_id() != Some(PaneId::Terminal(self.pid))
        })
    }

    pub(super) fn frame_only(&self, client: ClientId) -> bool {
        self.guest_modal.contains_key(&client) || self.shows_tab_placeholder()
    }

    pub(super) fn view_of(&self, client: ClientId) -> Option<ClientView> {
        let frame_size = self.content_size();
        if frame_size.0 == 0 || frame_size.1 == 0 {
            return None;
        }
        let logical = self.logical_size();
        let placeholder = self.shows_tab_placeholder();
        let view = self.views.get(&client).filter(|_| !placeholder);
        let own_grid = view.and_then(|view| view.own_grid);
        if own_grid.is_none() && logical == frame_size {
            return None;
        }
        // Clamped here too, so a size that changed since the last refresh shows no cell outside
        // the grid.
        Some(ClientView {
            own: own_grid.map(|size| OwnGridView {
                offset: clamp(view.map_or((0, 0), |view| view.offset), size, logical),
                size,
            }),
            frame: clamp(view.map_or((0, 0), |view| view.frame), frame_size, logical),
            frame_size,
            logical,
            placeholder,
        })
    }

    /// The rows of the shared grid a client sees: in its own grid if it has one, else in the frame.
    pub(super) fn visible_rows(&self, client: ClientId) -> Span<usize> {
        let Some(view) = self.view_of(client) else {
            return 0..self.grid.height();
        };
        let (offset, size) = view
            .own
            .map_or((view.frame, view.frame_size), |own| (own.offset, own.size));
        offset.1..(offset.1 + size.1).min(view.logical.1)
    }

    /// The cells the cursor covers, both columns of a wide glyph included. The position counts
    /// even while the application hides the cursor, and a cursor waiting to wrap is on the last
    /// column.
    fn cursor_cells(&self) -> Option<(Span<usize>, Span<usize>)> {
        let (x, y) = match self.grid.cursor_coordinates() {
            Some((x, y, _)) => (x, y),
            None => {
                let (x, y) = self.grid.selection_cursor_coordinates()?;
                (x.min(self.grid.width().checked_sub(1)?), y)
            },
        };
        let index = |x| self.grid.get_absolute_character_index(x, y);
        let wide = self
            .grid
            .get_character_at(x, y)
            .is_some_and(|character| character.width() > 1);
        let columns = match wide {
            true if x > 0 && index(x - 1) == index(x) => x - 1..x + 1,
            true => x..x + 2,
            false => x..x + 1,
        };
        Some((columns, y..y + 1))
    }

    fn set_jump(&mut self, columns: Span<usize>, rows: Span<usize>) {
        self.jumps += 1;
        self.jump = Some(Jump {
            serial: self.jumps,
            columns,
            rows,
        });
    }

    /// Follow the active search match, or while the term is typed the one a backward search
    /// starts from. A search that found nothing leaves the views where they are.
    pub(super) fn jump_to_search_match(&mut self) {
        let results = self.grid.search_results();
        let Some(found) = results
            .active
            .or_else(|| results.selections.last().copied())
        else {
            return;
        };
        let line = |line: isize| usize::try_from(line).unwrap_or(0);
        let (first, last) = (line(found.start.line()), line(found.end.line()));
        let start = found.start.column();
        // Only the start of a match that wraps has a column worth following.
        let end = if first == last { found.end.column() } else { 0 };
        self.set_jump(start..end.max(start + 1), first..last.max(first) + 1);
    }

    pub(super) fn jump_to_prompt(&mut self, row: usize) {
        self.set_jump(0..1, row..row + 1);
    }

    /// Called after the grid moved for another reason than a jump. Back on the live screen, the
    /// views follow the cursor.
    pub(super) fn end_jump_unless_scrolled(&mut self) {
        if !self.grid.is_scrolled() {
            self.jump = None;
        }
    }

    /// A resize moves the cursor by as many rows as the text around the jump.
    pub(super) fn move_jump_with_cursor(&mut self, before: Option<(usize, usize)>) {
        let after = self.grid.selection_cursor_coordinates();
        if let (Some(jump), Some((_, before)), Some((_, after))) =
            (self.jump.as_mut(), before, after)
        {
            let start = (jump.rows.start + after).saturating_sub(before);
            jump.rows = start..start + jump.rows.len();
        }
    }

    /// The cells a client's view follows: the moving end of a keyboard selection, else the last
    /// jump unless the client left it, else the cursor.
    fn followed_cells(&self, client: ClientId) -> Option<(Span<usize>, Span<usize>)> {
        let left = self.views.get(&client).map_or(0, |view| view.left_jump);
        let jump = self
            .jump
            .as_ref()
            .filter(|jump| jump.serial > left && self.grid.text_selection_cursor().is_none());
        let Some(jump) = jump else {
            return self.cursor_cells();
        };
        let inside = |cells: &Span<usize>, size: usize| {
            let start = cells.start.min(size.saturating_sub(1));
            start..cells.end.min(size).max(start + 1)
        };
        let (cols, rows) = self.logical_size();
        Some((inside(&jump.columns, cols), inside(&jump.rows, rows)))
    }

    /// Settle a client's view on the grid as it is now: follow the cursor or the last jump unless
    /// the client panned, then keep the view inside the grid.
    pub(super) fn refresh_view(&mut self, client: ClientId) {
        // A view the client cannot see holds still, so it is where it was when the shell returns.
        if self.frame_only(client) {
            return;
        }
        let frame_size = self.content_size();
        let logical = self.logical_size();
        if frame_size.0 == 0
            || frame_size.1 == 0
            || (logical == frame_size && !self.views.contains_key(&client))
        {
            return;
        }
        // Synchronized output moves the cursor about before the frame it draws is complete.
        let cursor = (!self.grid.is_mid_frame())
            .then(|| self.followed_cells(client))
            .flatten();
        let view = self.views.entry(client).or_default();
        let size = view.own_grid.unwrap_or(frame_size);
        if let Some((columns, rows)) = cursor.as_ref().filter(|_| !view.manual) {
            view.offset = (
                follow(view.offset.0, size.0, columns),
                follow(view.offset.1, size.1, rows),
            );
        }
        view.offset = clamp(view.offset, size, logical);
        if view.own_grid.is_none() {
            view.frame = view.offset;
            return;
        }
        let own_columns = view.offset.0..(view.offset.0 + size.0).min(logical.0);
        let own_rows = view.offset.1..(view.offset.1 + size.1).min(logical.1);
        let cursor = cursor.filter(|(columns, rows)| {
            own_columns.contains(&columns.start) && own_rows.contains(&rows.start)
        });
        view.frame = (
            frame_axis(
                view.frame.0,
                frame_size.0,
                own_columns,
                logical.0,
                cursor.as_ref().map(|(columns, _)| columns),
            ),
            frame_axis(
                view.frame.1,
                frame_size.1,
                own_rows,
                logical.1,
                cursor.as_ref().map(|(_, rows)| rows),
            ),
        );
    }

    /// Move a client's view by half of what it shows. Returns whether it shows other cells now.
    pub(super) fn pan_view(&mut self, client: ClientId, direction: Direction) -> bool {
        let Some(before) = self.view_of(client).filter(|_| !self.frame_only(client)) else {
            return false;
        };
        let size = before.own.map_or(before.frame_size, |own| own.size);
        let (visible, logical) = match direction {
            Direction::Left | Direction::Right => (size.0, before.logical.0),
            Direction::Up | Direction::Down => (size.1, before.logical.1),
        };
        if logical <= visible {
            return false;
        }
        let step = (visible / 2).max(1);
        let view = self.views.entry(client).or_default();
        view.manual = true;
        view.offset = clamp(view.offset, size, before.logical);
        let (x, y) = &mut view.offset;
        match direction {
            Direction::Left => *x = x.saturating_sub(step),
            Direction::Right => *x += step,
            Direction::Up => *y = y.saturating_sub(step),
            Direction::Down => *y += step,
        }
        self.refresh_view(client);
        self.view_of(client) != Some(before)
    }

    /// Return a client's view to the cursor, from a pan or a jump. Returns whether it shows other cells now.
    pub(super) fn resume_follow(&mut self, client: ClientId) -> bool {
        if self.frame_only(client) {
            return false;
        }
        let before = self.view_of(client);
        if let Some(view) = self.views.get_mut(&client) {
            view.manual = false;
            view.left_jump = self.jumps;
        }
        self.refresh_view(client);
        self.view_of(client) != before
    }

    pub(super) fn set_own_grid(&mut self, client: ClientId, size: Option<(usize, usize)>) -> bool {
        if self.own_grid(client) == size {
            return false;
        }
        self.views.entry(client).or_default().own_grid = size;
        true
    }

    pub(super) fn own_grid(&self, client: ClientId) -> Option<(usize, usize)> {
        self.views.get(&client)?.own_grid
    }

    pub(super) fn view_is_stale(&self, client: ClientId) -> bool {
        let painted = self.views.get(&client).and_then(|view| view.painted);
        let (cols, rows) = self.content_size();
        cols > 0 && rows > 0 && painted != self.view_of(client)
    }

    pub(super) fn record_painted_view(&mut self, client: ClientId, shell: bool) {
        let painted = self.view_of(client).filter(|_| shell);
        if painted.is_some() || self.views.contains_key(&client) {
            self.views.entry(client).or_default().painted = painted;
        }
    }

    /// Where a visible cursor belonging to `owner` is for `viewer`. Whether `owner`'s own view
    /// reaches it does not matter. Nobody has a cursor in a shell they do not see, and synchronized
    /// output moves the cursor about before the frame it draws is complete.
    pub(super) fn cursor_cells_of(&self, viewer: ClientId, owner: ClientId) -> FakeCursorCells {
        let Some((x, y, true)) = self.cursor_coordinates().filter(|_| {
            !self.grid.is_mid_frame() && !self.frame_only(owner) && !self.frame_only(viewer)
        }) else {
            return FakeCursorCells::default();
        };
        match self.view_of(viewer) {
            None => FakeCursorCells {
                frame: Some((x, y)),
                own: None,
            },
            Some(view) => FakeCursorCells {
                frame: within((x, y), view.frame, view.frame_size),
                own: view
                    .own
                    .and_then(|own| within((x, y), own.offset, own.size)),
            },
        }
    }

    pub(super) fn frame_cursor(&self, client: ClientId) -> Option<(usize, usize, bool)> {
        let (x, y, visible) = self.cursor_coordinates()?;
        let (x, y) = match self.view_of(client) {
            None => (x, y),
            Some(view) => within((x, y), view.frame, view.frame_size)?,
        };
        Some((x, y, visible))
    }

    pub(super) fn own_grid_cursor(&self, client: ClientId) -> Option<(usize, usize)> {
        let own = self.view_of(client)?.own?;
        let (x, y, visible) = self.cursor_coordinates()?;
        within((x, y), own.offset, own.size).filter(|_| visible)
    }
}
