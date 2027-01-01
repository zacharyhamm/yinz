//! Where in its cell the pointer is, for the client messages that carry mouse events.

use crate::{mouse::MouseEvent, structured_render::PaneMouse};
use serde::{Deserialize, Serialize};

/// Cell sides and offsets stay below this, as in `PaneMetrics`.
const MAX_CELL: u16 = 4096;

/// The pointer's pixels from the top-left corner of its cell, and the size of the cell they were
/// measured in. Plugins do not get it: their mouse events name cells only.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PointerOffset {
    pub dx: u16,
    pub dy: u16,
    pub cell_width: u16,
    pub cell_height: u16,
}

impl PointerOffset {
    /// `None` if the offset is not inside the cell.
    pub fn new((dx, dy): (u16, u16), (cell_width, cell_height): (u16, u16)) -> Option<Self> {
        (dx < cell_width && dy < cell_height && cell_width <= MAX_CELL && cell_height <= MAX_CELL)
            .then_some(Self {
                dx,
                dy,
                cell_width,
                cell_height,
            })
    }
}

/// What a client reports of its pointer's motion. Every server gets one report per cell.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum WantedMotion {
    #[default]
    PerCell,
    /// Also each motion past the grid with a button held, as a repeated mouse event. A text
    /// selection scrolls by one step for each.
    PastGrid,
    /// Those, and motion inside a cell as [`PixelMotion`].
    Pixels,
}

/// Pointer motion inside the cell of the client's last mouse report. A client sends it only
/// for [`WantedMotion::Pixels`], and it never counts as a mouse event: only a program that asked
/// for pixels learns of it. Other programs, plugins and selections see one motion per cell.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PixelMotion {
    Cell {
        event: MouseEvent,
        offset: PointerOffset,
    },
    /// Measured against the pane grids of a native window.
    Pane(PaneMouse),
}
