use super::*;
use crate::panes::TabBarRows;

/// The tallest a tab bar grows to fill the space beside a display cutout.
const MAX_ROWS_BESIDE_CUTOUT: usize = 4;

impl Tab {
    pub fn update_tab_groups(&mut self, enabled: bool) -> Result<()> {
        self.default_mode_info.tab_groups = Some(enabled);
        for mode in self.mode_info.values_mut() {
            mode.tab_groups = Some(enabled);
        }
        self.sync_tab_bar_height()
    }

    pub(super) fn tab_bar_rows(&self) -> TabBarRows {
        let groups_show =
            self.default_mode_info.tab_groups != Some(false) && self.tab_group_count > 1;
        TabBarRows {
            content: if groups_show { 2 } else { 1 },
            beside_cutout: self.rows_beside_cutout,
        }
    }

    pub(super) fn sync_tab_bar_height(&mut self) -> Result<()> {
        if self.tiled_panes.tab_bar_needs_resize(self.tab_bar_rows()) {
            self.resize_whole_tab_to(self.size)
                .context("resize tab after its tab bar height changed")?;
        }
        Ok(())
    }

    /// Recomputes how many rows fit beside the cutout of every client viewing this tab. They
    /// share one bar, so one client without room keeps it short for all. A tab nobody views
    /// keeps its height, so switching tabs does not resize its panes.
    pub(super) fn update_rows_beside_cutout(&mut self) {
        let rows = self
            .connected_clients
            .to_vec()
            .iter()
            .map(|client| self.client_rows_beside_cutout(*client))
            .min();
        if let Some(rows) = rows {
            self.rows_beside_cutout = rows;
        }
    }

    /// How many rows fit beside `client`'s cutout, or one when it has none or this tab does
    /// not start at the top of its terminal.
    fn client_rows_beside_cutout(&self, client: ClientId) -> usize {
        let starts_at_top = self
            .client_offsets
            .get(&client)
            .is_none_or(|(_, dy)| *dy == 0);
        self.mode_info
            .get(&client)
            .and_then(|mode_info| mode_info.top_cutout)
            .filter(|_| starts_at_top)
            .map_or(1, |cutout| cutout.rows.clamp(1, MAX_ROWS_BESIDE_CUTOUT))
    }

    /// How many of this tab's top rows `client`'s window should draw beside its cutout: those
    /// of the builtin tab bar, which lays every one of them out around it. Anything else in
    /// the top row gets only that row.
    pub fn top_rows(&self, client: ClientId) -> usize {
        let covered = self.tiled_panes.fullscreen_covers_ui()
            || self.floating_panes.fullscreen_covers_ui()
            || self.overlay_panes.fullscreen_covers_ui();
        let bar = self
            .tiled_panes
            .get_panes()
            .find(|(_, pane)| {
                pane.is_builtin_tab_bar()
                    && pane.get_content_y() == 0
                    && !pane.position_and_size().is_stacked()
            })
            .filter(|_| !covered);
        bar.map_or(1, |(_, pane)| {
            pane.get_content_rows()
                .clamp(1, self.client_rows_beside_cutout(client))
        })
    }
}
