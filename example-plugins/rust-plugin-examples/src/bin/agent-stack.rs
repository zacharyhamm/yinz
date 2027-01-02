#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};
use yinz_plugin_sdk::{
    types::data::{EventType, PaneId, PaneInfo, PaneTree},
    Event, Host, Plugin, PluginCommand as C,
};

/// The panes of one tab: those without an agent, and those with one.
///
/// Two updates with equal groups need no second arrangement. Comparing trees instead could loop:
/// the hidden members of a stack arrive in no particular order, and updates that were queued
/// before an arrangement still arrive after it.
type Groups = (BTreeSet<PaneId>, BTreeSet<PaneId>);

#[derive(Default)]
struct AgentStack {
    /// What the host accepted. Panes belong to one tab, so the groups name theirs. Tab positions
    /// would not do, because they shift when a tab closes.
    arranged: Vec<Groups>,
}

/// The groups of a tab, and the tree that arranges them. `None` if either group is empty.
fn arrangement(panes: &[PaneInfo]) -> Option<(Groups, PaneTree)> {
    let (agents, others): (Vec<_>, Vec<_>) = panes
        .iter()
        .filter(|pane| {
            let focus = &pane.focus;
            focus.is_selectable
                && !focus.is_floating
                && (!focus.is_suppressed || focus.is_stack_list_member)
        })
        .partition(|pane| pane.process.agent.is_some());
    if agents.is_empty() || others.is_empty() {
        return None;
    }
    let stack: BTreeSet<_> = agents.iter().map(|pane| pane.id).collect();
    let column = others.iter().map(|pane| (1, PaneTree::Pane(pane.id)));
    let tree = PaneTree::Row(vec![
        (2, PaneTree::Column(column.collect())),
        (1, PaneTree::Stack(stack.iter().copied().collect())),
    ]);
    let column = others.iter().map(|pane| pane.id).collect();
    Some(((column, stack), tree))
}

impl Plugin for AgentStack {
    fn load(&mut self, _: BTreeMap<String, String>, h: &mut Host<'_>) {
        if let Err(error) = h.command(C::Subscribe([EventType::PaneUpdate].into())) {
            h.log(&error.to_string());
        }
    }
    fn update(&mut self, event: Event, h: &mut Host<'_>) -> bool {
        if let Event::PaneUpdate(manifest) = event {
            let before = std::mem::take(&mut self.arranged);
            // The manifest is a hash map. Visit the tabs in position order.
            let tabs: BTreeMap<_, _> = manifest.panes.into_iter().collect();
            for (groups, tree) in tabs.values().filter_map(|tab| arrangement(tab)) {
                if !before.contains(&groups) {
                    // A refused tab is not remembered, so the next update tries it again.
                    if let Err(error) = h.command(C::ArrangePanes(tree)) {
                        h.log(&error.to_string());
                        continue;
                    }
                    let (column, stack) = &groups;
                    h.log(&format!(
                        "Arranged {} panes beside {} agents",
                        column.len(),
                        stack.len()
                    ));
                }
                self.arranged.push(groups);
            }
        }
        false
    }
}
fn main() -> Result<(), yinz_plugin_sdk::Error> {
    yinz_plugin_sdk::run(AgentStack::default())
}

#[cfg(test)]
#[path = "../unit/agent-stack.rs"]
mod tests;
