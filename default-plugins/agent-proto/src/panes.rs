//! Turning a host pane manifest into the shape agent detection wants.
//!
//! agent-service builds the visible list; an explicit pane lookup uses the same
//! conversion, `project_data::agent_pane::agent_pane`, for hidden sources. Plugins read the
//! result off the wire.

use crate::agents;
use crate::launch;
pub use project_data::agent_pane::agent_pane;
use std::collections::{BTreeMap, BTreeSet};
use yinz_tile::prelude::TabId;
use yinz_tile::prelude::TabPosition;
use yinz_tile::prelude::{PaneManifest, TabInfo};

/// The terminal panes of a manifest, as the agent module wants them.
///
/// Plugin panes are dropped here rather than checked later: an agent is a program at a
/// prompt, and Agent itself is a plugin pane. Hidden stack-list terminals remain
/// discoverable through their list entries. Other suppressed panes are excluded.
pub fn terminal_panes(manifest: &PaneManifest, tabs: &[TabInfo]) -> Vec<agents::AgentPane> {
    terminal_panes_by_visibility(manifest, tabs, false)
}

/// Hidden terminals omitted from the normal agent list. Stack members are already in it.
pub fn suppressed_terminal_panes(
    manifest: &PaneManifest,
    tabs: &[TabInfo],
) -> Vec<agents::AgentPane> {
    terminal_panes_by_visibility(manifest, tabs, true)
}

fn terminal_panes_by_visibility(
    manifest: &PaneManifest,
    tabs: &[TabInfo],
    suppressed: bool,
) -> Vec<agents::AgentPane> {
    // The manifest is keyed by tab *position*, not tab id — same join as
    // tools::list_session.
    let by_position: BTreeMap<TabPosition, (TabId, &str)> = tabs
        .iter()
        .map(|tab| (tab.position, (tab.tab_id, tab.name.as_str())))
        .collect();
    let mut panes: Vec<agents::AgentPane> = manifest
        .panes
        .iter()
        .flat_map(|(position, panes)| panes.iter().map(move |pane| (Some(*position), pane)))
        .filter(|(_, pane)| {
            !pane.is_plugin()
                && (pane.focus.is_suppressed && !pane.focus.is_stack_list_member) == suppressed
        })
        .map(|(position, pane)| {
            agent_pane(
                pane,
                position
                    .and_then(|position| by_position.get(&position))
                    .map(|(id, name)| (*id, (*name).to_owned())),
            )
        })
        .collect();
    // The manifest is a HashMap keyed by tab position, so its order is not stable.
    // agent_list is read by a model on every turn; give it the same order every time.
    panes.sort_by_key(|pane| pane.pane_id);
    panes
}

/// A pane as shown to a person or a model: its command without the planner's hook wiring,
/// kilobytes per claude pane that say nothing about it. A title that is still the raw
/// command is shortened the same way. Detection reads the full command, so only output
/// goes through this.
pub fn displayed(mut pane: agents::AgentPane) -> agents::AgentPane {
    if let Some(command) = pane.command.take() {
        if pane.title == command {
            pane.title = launch::display_command(&pane.title);
        }
        pane.command = Some(launch::display_command(&command));
    }
    pane
}

/// Every terminal pane the manifest carries, suppressed ones included.
///
/// `terminal_panes` drops the suppressed, which is right for a list the user reads
/// and wrong for deciding a pane has closed. A pane is suppressed while something
/// stands in front of it — the scrollback editor, most often — and it comes back
/// with the same id, still running whatever it was running. Pruning what the daemon
/// knows against the visible list alone threw that away: the folder, the branch
/// probed from it, and the latch that says the pane runs an agent at all.
pub fn manifest_pane_ids(manifest: &PaneManifest) -> BTreeSet<u32> {
    manifest
        .panes
        .values()
        .flatten()
        .filter(|pane| !pane.is_plugin())
        .map(|pane| pane.id.legacy_parts().0)
        .collect()
}

/// The terminal pane the user is looking at, if it is one.
///
/// `PaneInfoFocus::is_focused` is "focused in its layer", so a manifest flags one pane per
/// tab per layer — the answer is only the user's pane once the tab is the active one
/// and the layer is the one on top. A plugin pane is not an answer at all: agent
/// itself is one, and focusing the sidebar returns no focused terminal.
pub fn focused_pane(manifest: &PaneManifest, tabs: &[TabInfo]) -> Option<u32> {
    let active = tabs.iter().find(|tab| tab.active);
    manifest
        .panes
        .iter()
        .filter(|(position, _)| active.map(|tab| tab.position) == Some(**position))
        .flat_map(|(_, panes)| panes.iter())
        .filter(|pane| {
            active.map(|tab| tab.are_floating_panes_visible) == Some(pane.focus.is_floating)
        })
        .find(|pane| {
            pane.focus.is_focused
                && !pane.is_plugin()
                && (!pane.focus.is_suppressed || pane.focus.is_stack_list_member)
        })
        .map(|pane| pane.id.legacy_parts().0)
}

#[cfg(test)]
#[path = "unit/panes.rs"]
mod tests;
