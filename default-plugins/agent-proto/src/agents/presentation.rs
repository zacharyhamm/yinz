//! Agent state and tab labels inferred from project and checkout ownership.

use super::{Activity, AgentPane, HookFeeds, HookPhase, Summaries};
use std::collections::{BTreeMap, BTreeSet};
use yinz_tile::prelude::TabId;
use yinz_types::agent::AgentState;
use yinz_types::tab_bar::TabTitle;

/// Fall back to screen activity only when the agent hasn't reported a phase.
/// A summary can flag a wait only while the same screen is still idle.
pub(crate) fn running_state(
    summaries: &Summaries,
    activity: &Activity,
    hooks: &HookFeeds,
    pane_id: u32,
) -> Option<AgentState> {
    if let Some(feed) = hooks.get(&pane_id) {
        return Some(match feed.phase {
            HookPhase::Busy => AgentState::Busy,
            HookPhase::Waiting => AgentState::Waiting,
            HookPhase::Idle => AgentState::Idle,
        });
    }
    let &(hash, polls) = activity.get(&pane_id)?;
    Some(if polls == 0 {
        AgentState::Busy
    } else if summaries
        .get(&pane_id)
        .is_some_and(|s| s.awaiting && s.hash == hash)
    {
        AgentState::Waiting
    } else {
        AgentState::Idle
    })
}

/// Include every pane, even shells, and sort so manifest order cannot shuffle the label.
pub fn tab_project_labels<'a>(
    panes: impl IntoIterator<Item = &'a AgentPane>,
    owners: &BTreeMap<u32, (String, Option<String>)>,
) -> BTreeMap<TabId, Vec<(String, Option<String>)>> {
    let mut found: BTreeMap<TabId, BTreeSet<(String, Option<String>)>> = BTreeMap::new();
    for pane in panes {
        let (Some((tab_id, _)), Some(owner)) = (&pane.tab, owners.get(&pane.pane_id)) else {
            continue;
        };
        found.entry(*tab_id).or_default().insert(owner.clone());
    }
    found
        .into_iter()
        .map(|(tab_id, projects)| (tab_id, projects.into_iter().collect()))
        .collect()
}

/// Name every one of these sorted, unique project/branch pairs, without repeating a project that
/// the entry before it has. The bars shorten the label to the room they have.
pub fn tab_project_label(projects: &[(String, Option<String>)]) -> Option<String> {
    let names: Vec<_> = projects
        .iter()
        .enumerate()
        .map(|(index, (project, branch))| match branch {
            Some(branch) if index > 0 && projects[index - 1].0 == *project => branch.clone(),
            Some(branch) => format!("{project}:{branch}"),
            None => project.clone(),
        })
        .collect();
    (!names.is_empty()).then(|| TabTitle::label(&names))
}
