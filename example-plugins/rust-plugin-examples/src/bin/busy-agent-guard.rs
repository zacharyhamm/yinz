#![forbid(unsafe_code)]

use std::collections::BTreeSet;
use yinz_plugin_sdk::{
    types::{
        agent::AgentState,
        data::{EventType, PaneId, PaneManifest},
        internal_ids::TerminalId,
    },
    Event, Host, Plugin, PluginCommand as C,
};

const REASON: &str = "Agent is still working";

#[derive(Default)]
struct Guard {
    guarded: BTreeSet<TerminalId>,
}

fn busy_terminals(manifest: &PaneManifest) -> BTreeSet<TerminalId> {
    manifest
        .panes
        .values()
        .flatten()
        .filter_map(|pane| match (pane.id, &pane.process.agent) {
            (PaneId::Terminal(id), Some(agent)) if agent.state == AgentState::Busy => Some(id),
            _ => None,
        })
        .collect()
}

impl Guard {
    /// Records a change only once the host accepts it, so the next update retries a failure.
    fn set(&mut self, pane_id: TerminalId, busy: bool, h: &mut Host<'_>) {
        let reason = busy.then(|| REASON.to_owned());
        if let Err(error) = h.command(C::SetPaneCloseGuard { pane_id, reason }) {
            h.log(&error.to_string());
        } else if busy {
            self.guarded.insert(pane_id);
            h.log(&format!("Guarding terminal_{pane_id}"));
        } else {
            self.guarded.remove(&pane_id);
            h.log(&format!("Stopped guarding terminal_{pane_id}"));
        }
    }
}

impl Plugin for Guard {
    fn load(&mut self, _: std::collections::BTreeMap<String, String>, h: &mut Host<'_>) {
        if let Err(error) = h.command(C::Subscribe([EventType::PaneUpdate].into())) {
            h.log(&error.to_string());
        }
    }
    fn update(&mut self, event: Event, h: &mut Host<'_>) -> bool {
        if let Event::PaneUpdate(manifest) = event {
            let busy = busy_terminals(&manifest);
            let changed: Vec<_> = busy.symmetric_difference(&self.guarded).copied().collect();
            for pane_id in changed {
                self.set(pane_id, busy.contains(&pane_id), h);
            }
        }
        false
    }
}
fn main() -> Result<(), yinz_plugin_sdk::Error> {
    yinz_plugin_sdk::run(Guard::default())
}

#[cfg(test)]
#[path = "../unit/busy-agent-guard.rs"]
mod tests;
