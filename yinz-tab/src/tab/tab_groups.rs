use super::*;
use crate::panes::TabBarRows;

impl Tab {
    pub fn update_tab_groups(&mut self, enabled: bool) -> Result<()> {
        self.default_mode_info.tab_groups = Some(enabled);
        for mode in self.mode_info.values_mut() {
            mode.tab_groups = Some(enabled);
        }
        self.sync_tab_bar_height()
    }

    pub(super) fn tab_bar_rows(&self) -> TabBarRows {
        TabBarRows {
            groups: if self.default_mode_info.tab_groups == Some(false) {
                1
            } else {
                self.tab_group_count
            },
            cutout: self.cutout_rows,
        }
    }

    /// Records how many top rows the viewers' display cutouts cross and grows or shrinks the tab
    /// bar to match. A viewer whose terminal this tab does not start at the top of needs none.
    /// Like its size, a tab without viewers keeps what it has, so that switching between tabs
    /// does not resize their panes.
    pub(super) fn sync_cutout_rows(&mut self) -> Result<()> {
        let viewers = self
            .client_offsets
            .iter()
            .filter(|(client, _)| self.connected_clients.contains(client));
        let rows = viewers.map(|(client, (_, dy))| {
            self.mode_info
                .get(client)
                .and_then(|mode_info| mode_info.top_cutout)
                .filter(|_| *dy == 0)
                .map_or(0, |cutout| cutout.rows)
        });
        let Some(rows) = rows.max() else {
            return Ok(());
        };
        self.cutout_rows = rows;
        self.sync_tab_bar_height()
    }

    pub(super) fn sync_tab_bar_height(&mut self) -> Result<()> {
        if self.tiled_panes.tab_bar_needs_resize(self.tab_bar_rows()) {
            self.resize_whole_tab_to(self.size)
                .context("resize tab for its tab bar's rows")?;
        }
        Ok(())
    }
}
