//! Which viewer's text size sizes a shell, apart from the frame the shell is drawn in.

use super::{PaneId, Screen};
use crate::ClientId;
use std::collections::HashMap;
use yinz_runtime::errors::prelude::*;
use yinz_types::internal_ids::TabId;
use yinz_types::structured_render::{CellDensity, TextScale};

#[derive(Default)]
pub(super) struct ShellDensity {
    /// Viewers asking for other text than normal and the size they want, earliest first. A
    /// request outlives ownership, so its viewer can take over once the size is free.
    requests: Vec<(ClientId, TextScale)>,
    /// The request that sizes the shell now. Kept while eligible, whatever else changes.
    owner: Option<ClientId>,
    applied: Option<CellDensity>,
}

impl Screen {
    /// Record or withdraw a viewer's request. Another size keeps the request's place, and with it
    /// the shell's ownership. [`Self::reconcile_shell_density`] acts on it once
    /// the instruction has settled.
    pub(super) fn request_shell_density(
        &mut self,
        client_id: ClientId,
        pane_id: PaneId,
        scale: TextScale,
    ) {
        if scale == TextScale::NORMAL {
            if let Some(entry) = self.core.shell_density.get_mut(&pane_id) {
                entry.requests.retain(|(client, _)| *client != client_id);
            }
            return;
        }
        if !matches!(pane_id, PaneId::Terminal(_)) || self.tab_containing_pane(pane_id).is_none() {
            return;
        }
        let requests = &mut self.core.shell_density.entry(pane_id).or_default().requests;
        match requests.iter_mut().find(|(client, _)| *client == client_id) {
            Some((_, wanted)) => *wanted = scale,
            None => requests.push((client_id, scale)),
        }
    }

    /// Client ids are reused, so a departed viewer's requests must not reach its successor.
    pub(super) fn forget_text_size_requests(&mut self, client_id: ClientId) {
        for entry in self.core.shell_density.values_mut() {
            entry.requests.retain(|(client, _)| *client != client_id);
        }
    }

    /// Settle every shell's owner and size. Runs once per instruction, after tabs settle and
    /// inside its resize cache, so a process sees one final size however ownership moved.
    pub(super) fn reconcile_shell_density(&mut self) -> Result<()> {
        if self.core.shell_density.is_empty() || self.migration_blocks_normal_work() {
            return Ok(());
        }
        let mut entries = std::mem::take(&mut self.core.shell_density);
        let mut by_tab = HashMap::<TabId, Vec<_>>::new();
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
            let usable = |(client, scale): &(ClientId, TextScale)| {
                viewers
                    .contains(client)
                    .then(|| self.core.native_render_clients.get(client))
                    .flatten()
                    .and_then(|state| state.cell_density(*scale))
                    .map(|density| (*client, density))
            };
            let settled = entry
                .requests
                .iter()
                .find(|(client, _)| Some(*client) == entry.owner)
                .and_then(usable)
                .or_else(|| entry.requests.iter().find_map(usable));
            (entry.owner, entry.applied) = settled.unzip();
            if let Some(tab) = self.core.tabs.get(&tab_id) {
                // An overlay has no text size of its own. The request waits until it is none.
                if tab.pane_is_overlay(pane_id) {
                    entry.applied = None;
                }
                by_tab
                    .entry(tab_id)
                    .or_default()
                    .push((pane_id, entry.applied));
            }
            !entry.requests.is_empty()
        });
        self.core.shell_density = entries;
        let mut grid_changed = false;
        let mut geometry_changed = false;
        for (tab_id, requests) in by_tab {
            let Some(tab) = self.core.tabs.get_mut(&tab_id) else {
                continue;
            };
            match tab.set_pane_densities(requests) {
                Ok(changes) => {
                    grid_changed |= changes.grid_changed;
                    geometry_changed |= changes.geometry_changed;
                },
                Err(error) => {
                    // The grids may already have changed despite a failed PTY send.
                    grid_changed = true;
                    Err::<(), _>(error)
                        .with_context(|| format!("failed to size shells in tab {tab_id}"))
                        .non_fatal();
                },
            }
        }
        if geometry_changed {
            self.report_pane_state()
                .context("publish pane geometry after sizing shells")
                .non_fatal();
        }
        if grid_changed || geometry_changed {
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
