use std::sync::atomic::{AtomicU64, Ordering};

use yinz_types::structured_render::{PaneGrid, PaneGrids, TextScale};

use crate::emulation::damage::Damage;
use crate::emulation::screen_buffer::ScreenBuffer;
use crate::emulation::terminal::TerminalState;

/// One pane's own grid of smaller or larger cells, drawn over the part of the frame it replaces.
pub(crate) struct PaneSurface {
    /// Unique within the process. A pane whose grid went away and came back is a new surface,
    /// so nothing kept for the old one applies to it. Only the text of a selection outlives
    /// its surface, in the window's own selection.
    id: u64,
    /// The entry this surface shows, without its cells.
    binding: PaneGrid,
    state: TerminalState,
    damage: Damage,
}

impl PaneSurface {
    fn new(grid: &PaneGrid) -> Self {
        static IDS: AtomicU64 = AtomicU64::new(1);
        Self {
            id: IDS.fetch_add(1, Ordering::Relaxed),
            binding: grid.unchanged(),
            state: TerminalState::new(grid.size.1.into(), grid.size.0.into()),
            damage: Damage::Everything,
        }
    }

    pub(crate) fn id(&self) -> u64 {
        self.id
    }

    pub(crate) fn token(&self) -> u64 {
        self.binding.token
    }

    pub(crate) fn scale(&self) -> TextScale {
        self.binding.scale
    }

    /// Rows of the pane's content above this grid, which the frame draws.
    pub(crate) fn header(&self) -> u8 {
        self.binding.header
    }

    /// Whether this is the tab bar, whose rows the window places itself.
    pub(crate) fn bar(&self) -> bool {
        self.binding.bar
    }

    pub(crate) fn state(&self) -> &TerminalState {
        &self.state
    }

    /// The rows changed since the last call.
    pub(crate) fn take_damage(&mut self) -> Damage {
        std::mem::replace(&mut self.damage, Damage::Rows(Vec::new()))
    }

    fn shows(&self, grid: &PaneGrid) -> bool {
        self.binding.token == grid.token
            && self.binding.scale == grid.scale
            && self.binding.size == grid.size
            && self.binding.header == grid.header
    }
}

/// Make `surfaces` show exactly the scaled grids of an accepted frame. A normal grid needs no
/// surface: its cells are the frame's own. Returns the surfaces that ended, with the last cells
/// they showed.
#[must_use]
pub(super) fn sync(
    surfaces: &mut Vec<PaneSurface>,
    grids: Option<&PaneGrids>,
    links: &ScreenBuffer,
) -> Vec<PaneSurface> {
    let mut old = std::mem::take(surfaces);
    let shown = grids
        .into_iter()
        .flat_map(|grids| &grids.panes)
        .filter(|grid| grid.scale != TextScale::NORMAL && !grid.cells.is_empty());
    for grid in shown {
        let mut surface = match old.iter().position(|surface| surface.shows(grid)) {
            Some(at) => old.swap_remove(at),
            None => PaneSurface::new(grid),
        };
        surface.binding = grid.unchanged();
        let changed = surface.state.show_grid(grid, links);
        if let Damage::Rows(rows) = &mut surface.damage {
            rows.extend(changed);
            rows.sort_unstable();
            rows.dedup();
        }
        surfaces.push(surface);
    }
    old
}
