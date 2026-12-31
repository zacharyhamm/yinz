use super::*;
use crate::{geometry::Direction, keys::KeyWithModifier};
use serde::{Deserialize, Serialize};

/// Only single, directly routed actions have a representation here.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum NavigationAction {
    NextTab,
    PreviousTab,
    Focus(Direction),
}

/// Viewer-specific routing information passed from the server to the screen.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Shortcuts {
    pub direct: Vec<(KeyWithModifier, NavigationAction)>,
    pub redirects: Vec<KeyWithModifier>,
    pub held_prefix: bool,
}

/// One frame's complete snapshot. Identities are tab incarnations, never positions or labels.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Navigation {
    pub active: String,
    /// Next/previous order in the viewer's current group.
    pub order: Vec<String>,
    pub shortcuts: Vec<(KeyWithModifier, NavigationAction)>,
    /// Keys that can change the navigation source or routing without a predictable
    /// destination. Older servers omit this field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redirects: Option<Vec<KeyWithModifier>>,
    /// A layer sequence owns the next key only, including a mismatch.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub held_prefix: bool,
    /// Visible plugin tokens known to be neither tab bars nor compact bars.
    #[serde(default, alias = "status_bars", skip_serializing_if = "Vec::is_empty")]
    pub non_navigation_plugins: Vec<u64>,
    /// Pane token and left-click destinations in that pane's own cells.
    pub bars: Vec<(u64, Vec<crate::tab_bar::TabHit>)>,
    /// A visible bar requests QUIC samples from this viewer. Older servers never ask.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub quic_tooltip: bool,
}

impl Navigation {
    const LIMIT: usize = 64 * 1024;

    pub fn append(&self, frame: &mut Vec<u8>) {
        if let Ok(bytes) = serde_json::to_vec(self)
            && bytes.len() <= Self::LIMIT
        {
            pane_grid::append_records(frame, |builder| {
                builder.push_record(RECORD_KIND_NAVIGATION, GRAPHICS_MEDIUM_INLINE, |out| {
                    out.extend(bytes)
                });
            });
        }
    }

    pub(super) fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() > Self::LIMIT {
            return None;
        }
        let snapshot: Self = serde_json::from_slice(bytes).ok()?;
        let mut ids = std::collections::HashSet::new();
        let mut keys = std::collections::BTreeSet::new();
        if !snapshot.order.contains(&snapshot.active)
            || snapshot
                .order
                .iter()
                .any(|id| id.is_empty() || !ids.insert(id))
            || snapshot.shortcuts.iter().any(|(key, _)| !keys.insert(key))
            || snapshot
                .redirects
                .iter()
                .flatten()
                .any(|key| !keys.insert(key))
        {
            return None;
        }
        Some(snapshot)
    }

    /// Raw LF takes the router's special Ctrl+J path. Leave it to the server.
    pub fn shortcut(&self, key: &KeyWithModifier, raw: &[u8]) -> Option<NavigationAction> {
        if raw == [10] {
            return None;
        }
        self.shortcuts
            .iter()
            .find_map(|(candidate, action)| (candidate == key).then_some(*action))
    }

    /// Use only after the current grid has accepted the pointer and resolved its token.
    pub fn destination(&self, token: u64, row: usize, column: usize) -> Option<&str> {
        let mut hits = self
            .bars
            .iter()
            .filter(|(pane, _)| token != 0 && *pane == token)
            .flat_map(|(_, hits)| hits)
            .filter(|hit| hit.row == row && hit.columns.contains(&column));
        let target = &hits.next()?.target;
        (hits.next().is_none() && !target.is_empty() && *target != self.active).then_some(target)
    }
}
