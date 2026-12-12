//! What a screen instruction addresses: the pane a client has focused, or a pane named by id.
//!
//! Each family of pane operations is one [`ScreenInstruction`](crate::screen::ScreenInstruction)
//! variant carrying a [`PaneTarget`], instead of a variant per way of naming the pane. Every
//! (operation, target kind) pair a producer sends dispatches to the handler that operation always
//! had for that kind; a pair no producer sends is refused on the instruction's completion.

use crate::{ClientId, PaneId};
use yinz_types::geometry::Direction;

/// The pane a pane-targeted screen instruction acts on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaneTarget {
    /// The pane this client has focused in its active tab.
    Focused(ClientId),
    /// The pane with this id, reporting a missing pane on the completion, as the CLI's
    /// `--pane-id` actions do.
    Pane(PaneId),
    /// The pane with this id, ignoring a missing pane, as plugin commands addressed by id do.
    PaneUnreported(PaneId),
}

impl PaneTarget {
    /// The name of this target's kind, for an error that refuses it.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Focused(_) => "Focused",
            Self::Pane(_) => "Pane",
            Self::PaneUnreported(_) => "PaneUnreported",
        }
    }
}

/// How far a [`ScreenInstruction::Scroll`](crate::screen::ScreenInstruction::Scroll) moves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScrollMotion {
    Up,
    Down,
    ToTop,
    ToBottom,
    PageUp,
    PageDown,
    HalfPageUp,
    HalfPageDown,
}

/// Where a [`ScreenInstruction::MovePane`](crate::screen::ScreenInstruction::MovePane) moves its
/// pane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaneMovement {
    /// To the next position in the layout.
    Next,
    /// To the previous position in the layout.
    Previous,
    /// To the neighbouring position in a direction.
    Direction(Direction),
}

impl PaneMovement {
    /// The CLI's movement: in `direction` when one is given, and otherwise to the next position.
    pub fn next_or(direction: Option<Direction>) -> Self {
        direction.map_or(Self::Next, Self::Direction)
    }
}
