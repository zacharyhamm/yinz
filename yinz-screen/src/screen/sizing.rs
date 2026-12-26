use yinz_runtime::errors::prelude::*;
use yinz_types::internal_ids::TabId;

use super::Screen;
use crate::ClientId;
use yinz_ipc::ipc::PixelDimensions;
use yinz_types::pane_size::Size;

impl Screen {
    pub fn set_client_size(&mut self, client_id: ClientId, size: Size) -> Result<()> {
        self.core.client_sizes.insert(client_id, size);
        self.permission_surfaces_changed();
        if self.update_pixel_dimensions(client_id, PixelDimensions::default()) {
            self.resize_pty_all_panes()
                .context("failed to re-apply pty pixel sizes after a client resize")?;
        }
        Ok(())
    }

    /// Record whether the client's window shows another session, and lay its tab out for whoever
    /// is left looking at it, or for the client again.
    pub(super) fn set_client_parked(&mut self, client_id: ClientId, parked: bool) -> Result<()> {
        let changed = if parked {
            self.core.parked_clients.insert(client_id)
        } else {
            self.core.parked_clients.remove(&client_id)
        };
        if !changed || self.core.tabs.is_empty() {
            return Ok(());
        }
        self.resize_to_clients()
    }

    pub(super) fn session_size(&self) -> Option<Size> {
        self.min_client_size(|_| true)
    }

    /// The smallest bounds among the connected interactive clients `counts` selects.
    pub(super) fn min_client_size(&self, counts: impl Fn(&ClientId) -> bool) -> Option<Size> {
        self.sized_interactive_clients()
            .filter(|(client_id, _)| counts(client_id))
            .map(|(_, size)| size)
            .reduce(|acc, size| Size {
                rows: acc.rows.min(size.rows),
                cols: acc.cols.min(size.cols),
            })
    }

    /// Attached clients that can shape a layout: no watchers, no retired attachments, none whose
    /// window shows another session and none that has yet to report its bounds.
    pub(super) fn sized_interactive_clients(&self) -> impl Iterator<Item = (ClientId, Size)> + '_ {
        let connected: Vec<ClientId> = self
            .core
            .connected_clients
            .borrow()
            .iter()
            .copied()
            .collect();
        connected
            .into_iter()
            .filter(|client_id| self.core.bus.senders.session.owns_attachment(*client_id))
            .filter(|client_id| !self.core.watcher_clients.contains_key(client_id))
            .filter(|client_id| !self.core.parked_clients.contains(client_id))
            .filter_map(|client_id| Some((client_id, *self.core.client_sizes.get(&client_id)?)))
    }

    pub(super) fn surface_size(&self) -> Size {
        self.session_size().unwrap_or(self.core.last_surface_size)
    }

    pub(super) fn remember_surface_size(&mut self) {
        if let Some(size) = self.session_size() {
            self.core.last_surface_size = size;
        }
    }

    #[cfg(test)]
    pub(super) fn resize_to_screen(&mut self, new_screen_size: Size) -> Result<()> {
        let client_ids: Vec<ClientId> = self
            .core
            .connected_clients
            .borrow()
            .iter()
            .copied()
            .chain(self.core.client_sizes.keys().copied())
            .collect();
        for client_id in client_ids {
            self.set_client_size(client_id, new_screen_size)
                .context("failed to set client size while resizing the screen")?;
        }
        self.resize_to_clients()
    }

    pub fn resize_to_clients(&mut self) -> Result<()> {
        let err_context = || "failed to resize to client sizes".to_string();
        // Still report and render: the frame this schedules is what retries an incomplete reflow.
        let reflowed = self.reflow_all_tabs().with_context(err_context);
        self.log_and_report_session_state()
            .with_context(err_context)?;
        self.render().with_context(err_context)?;
        reflowed
    }

    pub(super) fn size_for_client(&self, client_id: Option<ClientId>) -> Size {
        client_id
            .and_then(|client_id| self.core.client_sizes.get(&client_id).copied())
            .or_else(|| {
                self.get_first_client_id()
                    .and_then(|client_id| self.core.client_sizes.get(&client_id).copied())
            })
            .or_else(|| self.core.client_sizes.values().next().copied())
            .unwrap_or(self.core.last_surface_size)
    }

    pub(super) fn size_of_tab_of_client(&self, client_id: ClientId) -> Size {
        self.core
            .active_tab_ids
            .get(&client_id)
            .and_then(|tab_id| self.core.tabs.get(tab_id))
            .map(|tab| tab.size())
            .unwrap_or_else(|| self.size_for_client(Some(client_id)))
    }

    pub fn recompute_tab_size(&mut self, tab_id: TabId) -> Result<()> {
        self.reflow_tab(tab_id)
            .with_context(|| format!("failed to recompute size for tab {tab_id}"))
    }
}
