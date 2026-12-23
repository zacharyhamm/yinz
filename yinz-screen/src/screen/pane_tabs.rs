use super::*;
use yinz_types::pane_tabs::*;

impl Screen {
    pub(crate) fn report_pane_tabs(&mut self) -> Result<()> {
        let tabs: Vec<_> = self
            .core
            .tabs
            .values()
            .flat_map(Tab::pane_tabs_infos)
            .collect();
        self.core
            .overlay_tab_completions
            .retain_mut(|(id, index, completion)| {
                let slot = tabs
                    .iter()
                    .find(|info| info.id == *id)
                    .and_then(|info| info.tabs.get(*index));
                match slot {
                    Some(PaneTabInfo {
                        plugin_id: Some(plugin),
                        ..
                    }) => {
                        completion.set_affected_pane_id(PaneId::Plugin(*plugin));
                    },
                    Some(slot) if matches!(slot.state, PaneTabLoadState::Loading) => return true,
                    Some(PaneTabInfo {
                        state: PaneTabLoadState::Failed(error),
                        ..
                    }) => {
                        completion.set_exit_status(1);
                        completion.set_error_message(error.clone());
                    },
                    _ => {
                        completion.set_exit_status(1);
                        completion.set_error_message("Overlay tab closed before loading".into());
                    },
                }
                false
            });
        if tabs != self.core.reported_pane_tabs {
            self.core.reported_pane_tabs = tabs.clone();
            self.core
                .bus
                .senders
                .send_to_plugin(PluginInstruction::Update(vec![(
                    None,
                    None,
                    Event::PaneTabsUpdate(tabs),
                )]))
                .context("failed to report pane tabs")?;
        }
        Ok(())
    }

    pub(crate) fn pane_tabs_action(&mut self, step: i8, client: ClientId) -> Result<()> {
        let Some(pane) = self.get_active_pane_id(&client) else {
            return Ok(());
        };
        let Some(tab) = self.tab_containing_pane_mut(pane) else {
            return Ok(());
        };
        let Some(id) = tab.pane_tabs_of(pane) else {
            return Ok(());
        };
        if step == 0 {
            tab.focus_pane_tabs(id, true, client)?;
        } else if let Some(info) = tab.pane_tabs_info(id) {
            let index = info
                .active
                .saturating_add_signed(isize::from(step))
                .min(info.tabs.len() - 1);
            tab.select_pane_tab(id, index, client)?;
        }
        self.log_and_report_session_state()
            .context("failed to report pane tab action")
    }

    pub(crate) fn pane_tabs_command(
        &mut self,
        command: PaneTabsCommand,
        client: ClientId,
    ) -> Result<Option<PaneTabsInfo>> {
        let id = match command {
            PaneTabsCommand::Mount {
                pane_id,
                layout,
                existing,
            } => {
                anyhow::ensure!(
                    !self.warp.metadata_write_blocked(pane_id)
                        || layout.tabs.iter().all(|slot| slot.metadata.is_empty()),
                    "destination does not support pane metadata"
                );
                let owner = self
                    .tab_containing_pane(pane_id)
                    .and_then(|tab| tab.get_pane_with_id(pane_id))
                    .context("pane tabs mount pane not found")?;
                let before = yinz_types::data::pane_metadata_bytes(owner.metadata())
                    .map_err(|e| anyhow!(e))?;
                let after = yinz_types::input::layout::pane_tab_mount_metadata_bytes(
                    owner.metadata(),
                    &layout,
                    existing,
                )
                .map_err(|e| anyhow!(e))?;
                self.check_metadata_capacity(after.saturating_sub(before))?;
                self.tab_containing_pane_mut(pane_id)
                    .context("pane tabs mount pane not found")?
                    .mount_pane_tabs(pane_id, layout, existing, client)?
                    .id
            },
            PaneTabsCommand::Select { id, index } => {
                self.pane_tabs_tab_mut(id)?
                    .select_pane_tab(id, index, client)?;
                id
            },
            PaneTabsCommand::Focus { id, bar } => {
                self.pane_tabs_tab_mut(id)?
                    .focus_pane_tabs(id, bar, client)?;
                id
            },
            PaneTabsCommand::Retry { id, index } => {
                self.pane_tabs_tab_mut(id)?
                    .retry_pane_tab(id, index, client)?;
                id
            },
            PaneTabsCommand::CloseChild { id, index } => {
                self.pane_tabs_tab_mut(id)?
                    .close_pane_tab_child(id, index)?;
                id
            },
            PaneTabsCommand::Close { id } => {
                let pane = self
                    .pane_tabs_tab_mut(id)?
                    .pane_tabs_info(id)
                    .context("unknown pane tabs")?
                    .pane_id;
                if let Some(refusal) = self.close_pane_explicitly(pane, None) {
                    bail!(refusal);
                }
                return Ok(None);
            },
        };
        // Retry and CloseChild can retire the last slot after validating the target.
        let info = self
            .core
            .tabs
            .values()
            .find_map(|tab| tab.pane_tabs_info(id));
        self.log_and_report_session_state()
            .context("failed to report pane tabs state")?;
        Ok(info)
    }

    fn pane_tabs_tab_mut(&mut self, id: PaneTabsId) -> Result<&mut Tab> {
        self.core
            .tabs
            .values_mut()
            .find(|tab| tab.pane_tabs_info(id).is_some())
            .context("unknown pane tabs")
    }

    pub(crate) fn pane_tab_loaded(
        &mut self,
        id: PaneTabsId,
        index: usize,
        generation: u64,
        result: std::result::Result<(PluginId, RunPluginOrAlias), String>,
    ) -> Result<()> {
        // A plugin without a pane cannot fill the slot. The plugin thread unloads it, so the
        // failure path needs no unload of its own.
        let result = match result {
            Ok((plugin_id, run)) if self.core.paneless_plugins.contains_key(&plugin_id) => {
                Err(format!("{} declares no pane", run.location_string()))
            },
            Ok((plugin_id, _)) if self.core.unloaded_plugins.contains(&plugin_id) => Err(format!(
                "plugin {plugin_id} was unloaded before its pane tab was placed"
            )),
            result => result,
        };
        if self.pending_overlay_tab_loaded(id, &result)? {
            return Ok(());
        }
        match self.pane_tabs_tab_mut(id) {
            Ok(tab) => {
                let plugin = result.as_ref().ok().map(|(plugin, _)| *plugin);
                tab.pane_tab_loaded(id, index, generation, result)?;
                if let Some(plugin) = plugin {
                    self.apply_manifest_identity(plugin);
                }
                self.report_pane_tabs()?;
                self.log_and_report_session_state()
                    .context("failed to report loaded pane tab")?;
            },
            _ => {
                if let Ok((plugin_id, _)) = result {
                    self.core
                        .bus
                        .senders
                        .send_to_plugin(PluginInstruction::Unload(plugin_id))
                        .context("failed to unload closed pane tabs child")?;
                }
            },
        }
        Ok(())
    }
}
