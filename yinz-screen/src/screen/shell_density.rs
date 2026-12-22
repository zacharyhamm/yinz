//! Which viewer's compact cell sizes a shell, apart from the frame the shell is drawn in.

use super::{PaneId, Screen};
use crate::ClientId;
use yinz_runtime::errors::prelude::*;
use yinz_types::internal_ids::TabId;
use yinz_types::structured_render::CellDensity;

#[derive(Default)]
pub(super) struct ShellDensity {
    /// Viewers asking for compact text, earliest first. A request outlives ownership, so its
    /// viewer can take over once the size is free.
    requests: Vec<ClientId>,
    /// The request that sizes the shell now. Kept while eligible, whatever else changes.
    owner: Option<ClientId>,
    applied: Option<CellDensity>,
}

impl Screen {
    /// Record or withdraw a viewer's request. [`Self::reconcile_shell_density`] acts on it once
    /// the instruction has settled.
    pub(super) fn request_shell_density(
        &mut self,
        client_id: ClientId,
        pane_id: PaneId,
        compact: bool,
    ) {
        if !compact {
            if let Some(entry) = self.core.shell_density.get_mut(&pane_id) {
                entry.requests.retain(|client| *client != client_id);
            }
            return;
        }
        if !matches!(pane_id, PaneId::Terminal(_)) || self.tab_containing_pane(pane_id).is_none() {
            return;
        }
        let requests = &mut self.core.shell_density.entry(pane_id).or_default().requests;
        if !requests.contains(&client_id) {
            requests.push(client_id);
        }
    }

    /// Client ids are reused, so a departed viewer's requests must not reach its successor.
    pub(super) fn forget_compact_requests(&mut self, client_id: ClientId) {
        for entry in self.core.shell_density.values_mut() {
            entry.requests.retain(|client| *client != client_id);
        }
    }

    /// Settle every shell's owner and size. Runs once per instruction, after tabs settle and
    /// inside its resize cache, so a process sees one final size however ownership moved.
    pub(super) fn reconcile_shell_density(&mut self) -> Result<()> {
        if self.core.shell_density.is_empty() || self.migration_blocks_normal_work() {
            return Ok(());
        }
        let mut entries = std::mem::take(&mut self.core.shell_density);
        let mut changed = false;
        entries.retain(|&pane_id, entry| {
            let Some(tab_id) = self.tab_id_containing_pane(pane_id) else {
                // A pane in transit between tabs keeps its size; a closed one never returns.
                return !self.core.destroyed_panes.contains(&pane_id);
            };
            let viewers = self.tab_viewers(tab_id);
            if viewers.is_empty() {
                entry.owner = None;
                return !entry.requests.is_empty() || entry.applied.is_some();
            }
            let density_of = |client: &ClientId| {
                viewers
                    .contains(client)
                    .then(|| self.core.native_render_clients.get(client))
                    .flatten()
                    .and_then(|state| state.compact_density())
            };
            entry.owner = entry
                .owner
                .filter(|owner| entry.requests.contains(owner) && density_of(owner).is_some())
                .or_else(|| {
                    entry
                        .requests
                        .iter()
                        .copied()
                        .find(|client| density_of(client).is_some())
                });
            entry.applied = entry.owner.as_ref().and_then(density_of);
            if let Some(tab) = self.core.tabs.get_mut(&tab_id) {
                // Only a tiled pane can show a compact grid. The request waits for its return.
                if tab.pane_floats(pane_id) {
                    entry.applied = None;
                }
                match tab.set_pane_density(pane_id, entry.applied) {
                    Ok(resized) => changed |= resized,
                    Err(error) => {
                        // The grid already has its new size, so draw it whatever the PTY said.
                        changed = true;
                        Err::<(), _>(error)
                            .with_context(|| format!("failed to size shell {pane_id:?}"))
                            .non_fatal();
                    },
                }
            }
            !entry.requests.is_empty()
        });
        self.core.shell_density = entries;
        if changed {
            self.schedule_render()
                .context("failed to render a resized shell")?;
        }
        Ok(())
    }

    fn tab_viewers(&self, tab_id: TabId) -> Vec<ClientId> {
        self.sized_interactive_clients()
            .map(|(client_id, _)| client_id)
            .filter(|client_id| self.core.active_tab_ids.get(client_id) == Some(&tab_id))
            .collect()
    }
}
