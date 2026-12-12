//! What a screen instruction addresses: the pane or tab a client has focused, or one named by
//! id, position or number.
//!
//! Each family of pane or tab operations is one
//! [`ScreenInstruction`](crate::screen::ScreenInstruction) variant carrying a [`PaneTarget`] or
//! [`TabTarget`], instead of a variant per way of naming the pane or tab. Every (operation,
//! target kind) pair a producer sends dispatches to the handler that operation always had for that
//! kind; a pair no producer sends is refused on the instruction's completion.

use crate::{ClientId, PaneId};
use yinz_types::geometry::Direction;
use yinz_types::internal_ids::{TabId, TabNumber, TabPosition};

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

/// The tab a tab-targeted screen instruction acts on. Each kind keeps the index type its
/// producers always used: a tab's stable id, its 0-based display position, or the 1-based number
/// a user types.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TabTarget {
    /// The tab this client has active.
    Focused(ClientId),
    /// The tab with this stable id.
    Id(TabId),
    /// The tab at this 0-based display position.
    Position(TabPosition),
    /// The tab with this 1-based number.
    Number(TabNumber),
}

impl TabTarget {
    /// The name of this target's kind, for an error that refuses it.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Focused(_) => "Focused",
            Self::Id(_) => "Id",
            Self::Position(_) => "Position",
            Self::Number(_) => "Number",
        }
    }
}

/// Which way a [`ScreenInstruction::SwapLayout`](crate::screen::ScreenInstruction::SwapLayout)
/// steps through a tab's swap layouts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SwapDirection {
    Next,
    Previous,
}
