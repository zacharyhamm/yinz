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
    /// bar to match. A viewer whose terminal this tab does not start at the top of needs none. One
    /// that may still report a cutout needs the rows there are, so that a window that attaches
    /// again does not resize the panes twice.
    /// Like its size, a tab without viewers keeps what it has, so that switching between tabs
    /// does not resize their panes. A tab that was never drawn is taken to start at the top, and
    /// without viewers it is fit to every client, so that its panes are not resized in view when
    /// the first of them comes.
    pub fn sync_cutout_rows(&mut self) -> Result<()> {
        let undrawn = self.client_offsets.is_empty().then_some((0, 0));
        let mut clients = self.connected_clients.to_vec();
        if clients.is_empty() && undrawn.is_some() {
            clients.extend(self.mode_info.keys().chain(&self.cutouts_awaited));
        }
        let rows = clients
            .into_iter()
            .filter_map(|client| {
                let (_, dy) = self.client_offsets.get(&client).copied().or(undrawn)?;
                let cutout = self
                    .mode_info
                    .get(&client)
                    .and_then(|mode_info| mode_info.top_cutout)
                    .filter(|_| dy == 0);
                Some(match cutout {
                    Some(cutout) => cutout.rows,
                    None if dy == 0 && self.cutouts_awaited.contains(&client) => self.cutout_rows,
                    None => 0,
                })
            })
            .max();
        if let Some(rows) = rows {
            self.cutout_rows = rows;
        }
        self.sync_tab_bar_height()
    }

    /// How many top rows the viewers' display cutouts cross, as of the last frame.
    pub fn cutout_rows(&self) -> usize {
        self.cutout_rows
    }

    /// Whether `client_id` may still report a cutout.
    pub fn set_cutout_awaited(&mut self, client_id: ClientId, awaited: bool) {
        if awaited {
            self.cutouts_awaited.insert(client_id);
        } else {
            self.cutouts_awaited.remove(&client_id);
        }
    }

    pub(super) fn sync_tab_bar_height(&mut self) -> Result<()> {
        if self.tiled_panes.tab_bar_needs_resize(self.tab_bar_rows()) {
            self.resize_whole_tab_to(self.size)
                .context("resize tab for its tab bar's rows")?;
        }
        Ok(())
    }
}
