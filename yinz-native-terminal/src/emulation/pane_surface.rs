use std::sync::atomic::{AtomicU64, Ordering};

use yinz_types::structured_render::{
    PaneGrid, PaneGrids, TextScale, TitleRow, TitleRows, WireCell,
};

use crate::emulation::damage::Damage;
use crate::emulation::screen_buffer::ScreenBuffer;
use crate::emulation::terminal::TerminalState;

pub(crate) const HORIZONTAL_LINE: u32 = '─' as u32;
pub(crate) const VERTICAL_LINE: u32 = '│' as u32;

/// One pane's own grid of smaller or larger cells, drawn over the part of the frame it replaces.
pub(crate) struct PaneSurface {
    /// Unique within the process. A pane whose grid went away and came back is a new surface,
    /// so nothing kept for the old one applies to it. Only the text of a selection outlives
    /// its surface, in the window's own selection.
    id: u64,
    /// The entry this surface shows, without its cells.
    binding: PaneGrid,
    /// Where the frame has the pane title that this surface draws, if it is one.
    title: Option<TitleRow>,
    /// The columns of a title with a border line, and their cells. The state has blanks there.
    lines: Vec<(usize, WireCell)>,
    state: TerminalState,
    damage: Damage,
}

impl PaneSurface {
    fn new(grid: &PaneGrid) -> Self {
        static IDS: AtomicU64 = AtomicU64::new(1);
        Self {
            id: IDS.fetch_add(1, Ordering::Relaxed),
            binding: grid.unchanged(),
            title: None,
            lines: Vec::new(),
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

    /// The pane title this surface draws, without its cells.
    pub(crate) fn title(&self) -> Option<&TitleRow> {
        self.title.as_ref()
    }

    /// The border lines in a title. The window draws them like those of the frame, which they
    /// meet, and not in the title's smaller cells.
    pub(crate) fn lines(&self) -> &[(usize, WireCell)] {
        &self.lines
    }

    /// Whether this is a bar or a pane title, whose rows the window places itself.
    pub(crate) fn bar(&self) -> bool {
        self.binding.bar
    }

    pub(crate) fn state(&self) -> &TerminalState {
        &self.state
    }

    /// The rows changed since the last [`Self::take_damage`].
    pub(crate) fn damage(&self) -> &Damage {
        &self.damage
    }

    /// The rows changed since the last call.
    pub(crate) fn take_damage(&mut self) -> Damage {
        std::mem::replace(&mut self.damage, Damage::Rows(Vec::new()))
    }

    fn show(&mut self, grid: &PaneGrid, links: &ScreenBuffer) {
        self.binding = grid.unchanged();
        for row in self.state.show_grid(grid, links) {
            self.mark_row(row);
        }
    }

    fn mark_row(&mut self, row: usize) {
        if let Damage::Rows(rows) = &mut self.damage
            && let Err(at) = rows.binary_search(&row)
        {
            rows.insert(at, row);
        }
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
        surface.show(grid, links);
        surfaces.push(surface);
    }
    old
}

/// Make `surfaces` show exactly `titles`, each as a grid of one row.
pub(super) fn sync_titles(
    surfaces: &mut Vec<PaneSurface>,
    titles: Option<&TitleRows>,
    links: &ScreenBuffer,
) {
    let mut old = std::mem::take(surfaces);
    for (scale, title) in titles
        .into_iter()
        .flat_map(|titles| titles.rows.iter().map(|title| (titles.scale, title)))
    {
        let mut cells = title.cells.clone();
        let mut lines = Vec::new();
        for (column, cell) in cells.iter_mut().enumerate() {
            if [HORIZONTAL_LINE, VERTICAL_LINE].contains(&cell.ch) {
                lines.push((column, *cell));
                cell.ch = WireCell::BLANK.ch;
            }
        }
        let grid = PaneGrid {
            scale,
            bar: true,
            size: (title.width, 1),
            cells,
            clusters: title.clusters.clone(),
            ..Default::default()
        };
        // Another owner index alone is the same title: a pane before it came or went.
        let same = |surface: &PaneSurface| {
            surface.shows(&grid)
                && surface
                    .title
                    .as_ref()
                    .is_some_and(|old| (old.x, old.y, old.cols) == (title.x, title.y, title.cols))
        };
        let mut surface = match old.iter().position(same) {
            Some(at) => old.swap_remove(at),
            None => PaneSurface::new(&grid),
        };
        surface.title = Some(title.unchanged());
        surface.show(&grid, links);
        if surface.lines != lines {
            surface.lines = lines;
            surface.mark_row(0);
        }
        surfaces.push(surface);
    }
}
