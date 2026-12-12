//! Placement of panes drawn over the whole session surface rather than a tab's floating layer.
use serde::{Deserialize, Serialize};
use std::str::FromStr;
use yinz_core::geometry::FloatingPaneCoordinates;

/// What a pane drawn over the whole session surface does when the user's attention moves
/// elsewhere.
///
/// The distinction used to be a string in the plugin's own configuration map, read back out of
/// `Pane::invoked_with()` at every decision point - which meant only a plugin pane could ever be
/// modal, and that a caller which rebuilt a pane's coordinates silently dropped it.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum OverlayKind {
    /// Watches `PaneUpdate` and closes itself once it sees it is no longer focused, so focus may
    /// be taken from it freely - `file-finder`.
    #[default]
    Dismissible,
    /// Closes only on Esc, on submit, or on `Event::Visible(false)`. It has no way to learn that
    /// it lost focus, so taking focus from it strands it on screen while the keyboard goes
    /// somewhere else - `new-agent`, `quit-confirmation`.
    Modal,
}

impl OverlayKind {
    pub fn is_modal(&self) -> bool {
        matches!(self, OverlayKind::Modal)
    }
}

impl FromStr for OverlayKind {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "dismissible" | "Dismissible" | "overlay" => Ok(OverlayKind::Dismissible),
            "modal" | "Modal" => Ok(OverlayKind::Modal),
            _ => Err(format!("No such overlay kind: {s}")),
        }
    }
}

/// A request to place a pane on the session surface rather than on a tab's floating layer.
///
/// The placement is the thing that says what the pane is, so
/// that overlay-ness cannot be lost by a caller that rebuilds the coordinates.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverlayPlacement {
    pub kind: OverlayKind,
    /// Where on the surface. `None` centres it at a default size.
    #[serde(default)]
    pub coordinates: Option<FloatingPaneCoordinates>,
    /// Values below 100 opt into global background_opacity; the requested percentage
    /// does not override it. Unspecified or explicit 100 keeps the overlay opaque.
    #[serde(default)]
    pub background_opacity: Option<u8>,
}

impl OverlayPlacement {
    pub fn new(kind: OverlayKind, coordinates: Option<FloatingPaneCoordinates>) -> Self {
        OverlayPlacement {
            kind,
            coordinates,
            background_opacity: None,
        }
    }
    pub fn validate(&self) -> Result<(), &'static str> {
        validate_background_opacity(self.background_opacity)
    }
    pub fn modal(coordinates: Option<FloatingPaneCoordinates>) -> Self {
        OverlayPlacement::new(OverlayKind::Modal, coordinates)
    }
    pub fn dismissible(coordinates: Option<FloatingPaneCoordinates>) -> Self {
        OverlayPlacement::new(OverlayKind::Dismissible, coordinates)
    }
    pub fn is_modal(&self) -> bool {
        self.kind.is_modal()
    }
    /// Where on the surface this overlay sits, defaulted if it did not say.
    ///
    /// Only the geometry: what makes it an overlay is the placement itself, and which kind of
    /// overlay is `kind`. Coordinates cannot express either.
    pub fn as_floating_pane_coordinates(&self) -> FloatingPaneCoordinates {
        self.coordinates.clone().unwrap_or_default()
    }
}

pub fn validate_background_opacity(opacity: Option<u8>) -> Result<(), &'static str> {
    if opacity.is_some_and(|opacity| opacity > 100) {
        Err("background opacity must be between 0 and 100")
    } else {
        Ok(())
    }
}
