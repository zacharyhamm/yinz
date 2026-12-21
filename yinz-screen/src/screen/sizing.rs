use yinz_runtime::errors::prelude::*;
use yinz_types::internal_ids::TabId;

use super::Screen;
use crate::ClientId;
use yinz_ipc::ipc::PixelDimensions;
use yinz_types::pane_size::Size;

impl Screen {
    pub fn set_client_size(&mut self, client_id: ClientId, size: Size) -> Result<()> {
        self.core.client_sizes.insert(client_id, size);
        // A window answers the top rows it was last told with this size, so those are the rows
        // it holds. One told after it sent this size answers with another resize.
        let band_rows = self.client_band_rows(client_id);
        self.core.reported_band_rows.insert(client_id, band_rows);
        self.permission_surfaces_changed();
        if self.update_pixel_dimensions(client_id, PixelDimensions::default()) {
            self.resize_pty_all_panes()
                .context("failed to re-apply pty pixel sizes after a client resize")?;
        }
        Ok(())
    }

    pub(super) fn session_size(&self) -> Option<Size> {
        self.min_client_size(|_| true)
    }

    /// The smallest bounds among the connected interactive clients `counts` selects.
    pub(super) fn min_client_size(&self, counts: impl Fn(&ClientId) -> bool) -> Option<Size> {
        self.min_client_size_by(counts, |_, size| size)
    }

    /// The smallest bounds among the clients `counts` selects, each size first passed through
    /// `size_of`.
    pub(super) fn min_client_size_by(
        &self,
        counts: impl Fn(&ClientId) -> bool,
        size_of: impl Fn(ClientId, Size) -> Size,
    ) -> Option<Size> {
        let connected = self.core.connected_clients.borrow();
        connected
            .iter()
            .filter(|client_id| self.core.bus.senders.session.owns_attachment(**client_id))
            .filter(|client_id| !self.core.watcher_clients.contains_key(client_id))
            .filter(|client_id| counts(client_id))
            .filter_map(|client_id| {
                let size = self.core.client_sizes.get(client_id).copied()?;
                Some(size_of(*client_id, size))
            })
            .reduce(|acc, size| Size {
                rows: acc.rows.min(size.rows),
                cols: acc.cols.min(size.cols),
            })
    }

    /// `size`, the grid `client` last reported, as it will be once `client`'s window shows tab
    /// `tab_id`: without the rows it added beside its cutout for the tab it reported for, and
    /// with those `tab_id`'s top rows will have it add. Laying a tab out at this size before
    /// the window answers is what spares its panes a resize for each.
    pub(super) fn client_size_for_tab(&self, client: ClientId, tab_id: TabId, size: Size) -> Size {
        let Some(tab) = self.core.tabs.get(&tab_id) else {
            return size;
        };
        if !self.core.native_render_clients.contains_key(&client) {
            return size;
        }
        let reported = self
            .core
            .reported_band_rows
            .get(&client)
            .copied()
            .unwrap_or(0);
        let rows = size
            .rows
            .saturating_sub(reported)
            .saturating_add(self.band_rows_for(client, tab.top_rows(client)))
            .max(1);
        Size { rows, ..size }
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
