//! Which part of the shared grid each client sees.
//!
//! The emulator can be larger than the rectangle a client has for it, because another viewer's
//! compact cell sized it. Each client then looks at its own part of the one grid. This is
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
    /// The size of the client's own compact grid.
    own_grid: Option<(usize, usize)>,
    /// The first grid cell in the frame. Equal to `offset` without an own grid. With one it is
    /// the part of the client's view that the frame beneath the grid can hold, which is what
    /// watchers of this client see.
    frame: (usize, usize),
    /// What the client's last complete paint showed. `None` for the whole grid.
    painted: Option<ClientView>,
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

/// One axis of the frame's offset. The frame shows part of the client's own view, or the whole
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
        (0, logical.saturating_sub(size))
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

    /// Settle a client's view on the grid as it is now: follow the cursor unless the client
    /// panned, then keep the view inside the grid.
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
            .then(|| self.cursor_cells())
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

    /// Return a client's view to the cursor. Returns whether it shows other cells now.
    pub(super) fn resume_follow(&mut self, client: ClientId) -> bool {
        if self.frame_only(client) {
            return false;
        }
        let before = self.view_of(client);
        if let Some(view) = self.views.get_mut(&client) {
            view.manual = false;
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
    /// reaches it does not matter. Nobody has a cursor in a shell they do not see.
    pub(super) fn cursor_cells_of(&self, viewer: ClientId, owner: ClientId) -> FakeCursorCells {
        let Some((x, y, true)) = self
            .cursor_coordinates()
            .filter(|_| !self.frame_only(owner) && !self.frame_only(viewer))
        else {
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
