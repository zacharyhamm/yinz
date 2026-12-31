use yinz_runtime::errors::prelude::*;
use yinz_types::internal_ids::TabId;

use super::thread_main::{apply_pane_agent_report, replay_pending_pane_event, PendingEvents};
use super::{replay_pending_plugin_events, Screen};
use crate::background_jobs::BackgroundJob;
use crate::panes::PaneId;
use crate::plugins::PluginId;
use crate::pty::PtyInstruction;
use crate::route::NotificationEnd;
use crate::{ClientId, ServerInstruction};
use std::collections::HashMap;
use yinz_bus::screen::{HoldForCommand, TabOverrideResult};
use yinz_types::agent::AgentInfo;
use yinz_types::input::command::RunCommand;
use yinz_types::input::layout::{FloatingPaneLayout, TiledPaneLayout};
use yinz_types::internal_ids::TerminalId;
use yinz_types::pane_size::{Size, Viewport};

impl Screen {
    /// Validate the whole override before replacing any panes or closing surplus tabs.
    pub(super) fn complete_override_layout(
        &mut self,
        tab_results: Vec<TabOverrideResult>,
        failed_tabs: Vec<TabId>,
        mut cleanup: yinz_bus::screen::OverrideTabCleanup,
        retain_existing_terminal_panes: bool,
        retain_existing_plugin_panes: bool,
        client_id: ClientId,
        pending: &mut PendingEvents,
    ) -> Result<()> {
        // Only the original instances can be replaced, closed, or rolled back. A surplus
        // tab that the user already closed needs no work, even if its ID is in use again.
        let mut expected = cleanup.lifetimes;
        let original = |id: &TabId, lifetime: &std::sync::Weak<()>| {
            self.core
                .tabs
                .get(id)
                .is_some_and(|tab| tab.owns_agent_tab_lifetime(lifetime))
        };
        cleanup.surplus.retain(|id| {
            expected
                .remove(id)
                .is_some_and(|lifetime| original(id, &lifetime))
        });
        cleanup.reserved.retain(|id| {
            expected
                .get(id)
                .is_some_and(|lifetime| original(id, lifetime))
        });
        let mut result = (|| {
            let mut projected = HashMap::new();
            anyhow::ensure!(
                failed_tabs.is_empty(),
                "Failed to spawn layout for tabs {failed_tabs:?}"
            );
            anyhow::ensure!(!tab_results.is_empty(), "No tab layouts to apply");
            for tab_result in &tab_results {
                let id = tab_result.tab_index;
                let lifetime = expected
                    .remove(&id)
                    .with_context(|| format!("Unexpected or duplicate layout for tab {id}"))?;
                let bytes = self
                    .core
                    .tabs
                    .get_mut(&id)
                    .filter(|tab| tab.owns_agent_tab_lifetime(&lifetime))
                    .with_context(|| format!("Tab {id} closed while the layout was loading"))?
                    .validate_override_layout(
                        &tab_result.tiled_layout,
                        &tab_result.floating_layouts,
                        &tab_result.new_terminal_pids,
                        &tab_result.new_floating_pane_pids,
                        &tab_result.plugin_ids,
                        retain_existing_terminal_panes,
                        retain_existing_plugin_panes,
                        client_id,
                    )
                    .with_context(|| format!("Failed to override layout for tab {id}"))?;
                projected.insert(id, bytes);
            }
            anyhow::ensure!(expected.is_empty(), "Incomplete set of replacement tabs");
            let mut bytes = projected.values().sum();
            for id in &cleanup.surplus {
                if let Some(tab) = self.core.tabs.get(id) {
                    bytes += self.metadata_bytes_after_tab_close(tab)?;
                }
            }
            self.check_resulting_metadata_capacity(
                bytes,
                self.core.tabs.values().filter(|tab| {
                    !projected.contains_key(&tab.id()) && !cleanup.surplus.contains(&tab.id())
                }),
            )
        })();
        let group_layouts: Vec<_> = tab_results
            .iter()
            .filter(|tab| tab.tiled_layout.tab_group.is_some())
            .map(|tab| {
                (
                    tab.tab_index,
                    TiledPaneLayout {
                        tab_group: tab.tiled_layout.tab_group.clone(),
                        group_focused: tab.tiled_layout.group_focused,
                        ..Default::default()
                    },
                )
            })
            .collect();
        let placed_plugins: Vec<PluginId> = tab_results
            .iter()
            .flat_map(|tab| tab.plugin_ids.values().flatten().copied())
            .collect();
        for tab_result in tab_results {
            let spawned_panes: Vec<_> = tab_result
                .new_terminal_pids
                .iter()
                .chain(&tab_result.new_floating_pane_pids)
                .map(|(id, _)| PaneId::Terminal(*id))
                .chain(
                    tab_result
                        .plugin_ids
                        .values()
                        .flatten()
                        .copied()
                        .map(PaneId::Plugin),
                )
                .collect();
            if result.is_ok() {
                result = self
                    .core
                    .tabs
                    .get_mut(&tab_result.tab_index)
                    .context("override tab is missing")
                    .and_then(|tab| {
                        tab.override_layout(
                            tab_result.tiled_layout,
                            tab_result.floating_layouts,
                            tab_result.swap_tiled_layouts,
                            tab_result.swap_floating_layouts,
                            tab_result.new_terminal_pids,
                            tab_result.new_floating_pane_pids,
                            tab_result.plugin_ids,
                            retain_existing_terminal_panes,
                            retain_existing_plugin_panes,
                            client_id,
                            None,
                        )?;
                        if let Some(name) = tab_result.tab_name {
                            tab.set_name(name);
                        }
                        Ok(())
                    });
            }
            if result.is_err() {
                self.discard_spawned_layout_panes(spawned_panes, pending);
            }
        }
        if result.is_ok() {
            // As in `land_layout`: a slot for a plugin that declared no pane, or is gone, goes.
            let mut removed_plugin_panes = false;
            for plugin_id in placed_plugins {
                if self.plugin_has_no_pane(plugin_id) {
                    removed_plugin_panes |= self.remove_plugin_pane_quietly(plugin_id);
                } else {
                    self.apply_manifest_identity(plugin_id);
                }
            }
            if removed_plugin_panes {
                self.retain_only_existing_panes_in_pane_groups();
            }
            for tab_id in cleanup.surplus {
                if self.core.tabs.contains_key(&tab_id) {
                    // Each tab is settled whatever becomes of the others, and the events that
                    // waited for this layout go ahead: nothing would let them go later.
                    self.close_tab_by_id(tab_id).non_fatal();
                }
            }
        } else {
            for tab_id in cleanup.reserved {
                self.recover_pending_tab(tab_id, None).non_fatal();
            }
        }

        self.refresh_agent_worktrees();
        self.sync_nested_guest_fullscreen_state();

        // Deferred moves use the final group order, including newly reserved tabs.
        if result.is_ok() {
            for (tab, layout) in group_layouts {
                self.restore_tab_group(tab, &layout);
            }
            self.finish_group_restore();
        }
        self.resume_after_layout(pending)?;

        result
    }

    fn go_on_after_landing(&mut self, step: Result<()>) {
        if let Err(error) = &step {
            self.fail_adoption_in_progress(error);
        }
        step.context("failed to finish landing a layout")
            .non_fatal();
    }

    /// Pending tabs can already hold panes moved or adopted before their layout arrives.
    pub(super) fn recover_pending_tab(
        &mut self,
        tab_id: TabId,
        layout_failure: Option<(ClientId, &str)>,
    ) -> Result<()> {
        self.cancel_pending_adoption(tab_id);
        if let Some(tab) = self
            .core
            .tabs
            .get_mut(&tab_id)
            .filter(|tab| tab.is_pending())
        {
            tab.release_pending_metadata();
            tab.fail_pending_agent_placements(
                "destination layout failed; inspect the retained pane and tab before retrying",
            );
            if tab.get_all_pane_ids().is_empty() {
                self.teardown_tab(tab_id, false, layout_failure)?;
            } else {
                tab.finish_pending_layout();
                self.core.opening_layout_landed = true;
            }
        }
        Ok(())
    }

    /// A failed or cancelled layout will never send ApplyLayout. Release its
    /// waiters here, including moves whose completion the caller still owns.
    pub(super) fn resume_after_cancelled_layout(&mut self, pending: &mut PendingEvents) {
        self.resume_after_layout(pending).non_fatal();
    }

    fn resume_after_layout(&mut self, pending: &mut PendingEvents) -> Result<()> {
        // Focused moves resolve synchronously during replay. Release the waiters
        // even if switching fails, since no later layout may arrive.
        let switched = self.finish_layout_navigation(pending, None);
        self.replay_events_waiting_for_layout(pending);
        switched
    }

    fn finish_layout_navigation(
        &mut self,
        pending: &mut PendingEvents,
        mut focus: Option<(TabId, ClientId)>,
    ) -> Result<()> {
        let delayed = self.has_pending_tabs();
        // A tab opened during a wait belongs between the requests accepted before
        // and after it, regardless of which layout finishes first.
        if let Some((tab, client)) = focus
            && pending
                .tab_switches
                .confirm_layout_focus(tab, client, delayed)
        {
            focus = None;
        }
        if delayed {
            pending.layout_focus.extend(focus);
            return Ok(());
        }

        // Finish earlier layout focus before replaying the ordered requests.
        // A requester can depart while other tabs load, so recheck its attachment on replay.
        let mut result = Ok(());
        for (tab, client) in pending.layout_focus.drain(..) {
            if self.core.bus.senders.session.owns_attachment(client)
                && let Some(position) = self.get_tab_position_by_id(tab)
            {
                result = result.and(self.navigate_to_tab(position, None, true, client));
            }
        }
        if let Some((tab, client)) = focus
            && let Some(position) = self.get_tab_position_by_id(tab)
        {
            result = result.and(self.switch_active_tab(position, None, true, client));
        }
        result.and(self.apply_deferred_navigation(pending))
    }

    pub(super) fn replay_events_waiting_for_layout(&mut self, pending: &mut PendingEvents) {
        for event in std::mem::take(&mut pending.waiting_for_client) {
            replay_pending_pane_event(self, event, pending).non_fatal();
        }

        for event in std::mem::take(&mut pending.waiting_for_tab) {
            replay_pending_pane_event(self, event, pending).non_fatal();
        }
    }

    pub(super) fn report_layout_error(
        &self,
        message: String,
        client_id: ClientId,
        completion_tx: &mut Option<NotificationEnd>,
    ) {
        log::error!("{message}");
        if let Some(completion) = completion_tx.as_mut() {
            completion.set_exit_status(1);
            completion.set_error_message(message.clone());
        }
        if !self.core.bus.senders.session.owns_attachment(client_id) {
            return;
        }
        if let Some(pane_id) = self.get_active_pane_id(&client_id) {
            self.core
                .bus
                .senders
                .send_to_background_jobs(BackgroundJob::DisplayPaneError(
                    Some(client_id),
                    vec![pane_id],
                    message.clone(),
                ))
                .context("failed to display rejected layout error")
                .non_fatal();
        }
        self.core
            .bus
            .senders
            .send_to_server(ServerInstruction::LogError(vec![message], client_id, None))
            .context("failed to report rejected layout")
            .non_fatal();
    }

    fn discard_spawned_layout_panes(&mut self, pane_ids: Vec<PaneId>, pending: &mut PendingEvents) {
        for pane_id in pane_ids {
            if let Some(tab) = self
                .core
                .tabs
                .values_mut()
                .find(|tab| tab.has_pane_with_pid(&pane_id))
            {
                tab.extract_pane_leaving_tab(pane_id);
            }
            pending.waiting_for_pane.remove(&pane_id);
            self.core
                .bus
                .senders
                .send_to_pty(PtyInstruction::ClosePane(pane_id, None))
                .context("failed to close pane from rejected layout")
                .non_fatal();
        }
    }

    /// The pty thread has spawned a `NewTab`'s panes: apply the layout to the tab, restore any
    /// adopted agents' records, switch to the tab now or once every pending tab has landed, and
    /// replay what was waiting for the new panes, the client and the tab.
    pub(super) fn land_layout(
        &mut self,
        mut layout: TiledPaneLayout,
        floating_panes_layout: Vec<FloatingPaneLayout>,
        new_pane_pids: Vec<(TerminalId, HoldForCommand)>,
        new_floating_pane_pids: Vec<(TerminalId, HoldForCommand)>,
        adopted_terminals: Vec<(TerminalId, RunCommand, Option<AgentInfo>)>,
        loaded_plugins: yinz_bus::plugins::LayoutPlugins,
        tab_id: TabId,
        should_change_focus_to_new_tab: bool,
        client_id: ClientId,
        mut completion_tx: Option<NotificationEnd>,
        mut blocking_terminal: Option<(TerminalId, NotificationEnd)>,
        pending: &mut PendingEvents,
    ) -> Result<()> {
        log::info!(
            "ScreenInstruction::ApplyLayout: applying layout for tab {}",
            tab_id
        );
        let new_plugin_ids: HashMap<_, Vec<_>> = loaded_plugins
            .iter()
            .map(|(run, plugins)| (run.clone(), plugins.iter().map(|(id, _)| *id).collect()))
            .collect();
        let completion = completion_tx
            .as_mut()
            .or_else(|| blocking_terminal.as_mut().map(|(_, tx)| tx));
        if let Some(completion) = completion
            && let Some(lifetime) = completion.layout_lifetime()
            && !self
                .core
                .tabs
                .get(&tab_id)
                .is_some_and(|tab| tab.owns_agent_tab_lifetime(lifetime))
        {
            completion.set_exit_status(1);
            completion
                .set_error_message(format!("Tab {tab_id} closed while the layout was loading"));
            // A cancelled adoption is handed back by PTY. Closing those IDs
            // here would terminate the very processes being returned.
            let panes = new_pane_pids
                .iter()
                .chain(&new_floating_pane_pids)
                .filter(|(id, _)| !adopted_terminals.iter().any(|(adopted, ..)| id == adopted))
                .map(|(id, _)| PaneId::Terminal(*id))
                .chain(
                    new_plugin_ids
                        .values()
                        .flatten()
                        .copied()
                        .map(PaneId::Plugin),
                )
                .collect();
            self.discard_spawned_layout_panes(panes, pending);
            return Ok(());
        }
        // From this point the layout owns the adopted terminals. On rejection
        // the existing fallback below keeps them in the destination.
        self.warp.pending_tab_claims.remove(&tab_id);
        if let Some(first_terminal_pane) = new_pane_pids.first() {
            if let Some(c) = completion_tx.as_mut() {
                c.set_affected_pane_id(PaneId::Terminal(first_terminal_pane.0))
            }
        } else if let Some(plugin_id) = new_plugin_ids.values().next().and_then(|v| v.first())
            && let Some(c) = completion_tx.as_mut()
        {
            c.set_affected_pane_id(PaneId::Plugin(*plugin_id))
        }
        // Set the affected tab ID for plugin API return value
        if let Some(c) = completion_tx.as_mut() {
            c.set_affected_tab_id(tab_id)
        }
        let new_terminal_pane_ids: Vec<_> = new_pane_pids
            .iter()
            .chain(&new_floating_pane_pids)
            .map(|(terminal_id, _)| PaneId::Terminal(*terminal_id))
            .collect();
        let adopted_commands: HashMap<_, _> = adopted_terminals
            .iter()
            .map(|(id, command, _)| (*id, command))
            .collect();
        // Geometry can still reject the layout after adoption. Retain each terminal's
        // admitted annotations along with its command when rebuilding it in the fallback tab.
        let mut retained_metadata = HashMap::new();
        if !adopted_commands.is_empty()
            && self
                .core
                .tabs
                .get(&tab_id)
                .is_some_and(|tab| tab.pending_metadata_bytes() > 0)
        {
            let tiled = layout
                .warp_slots_mut()
                .into_iter()
                .filter(|slot| !matches!(slot.run, Some(yinz_types::input::layout::Run::Plugin(_))))
                .map(|slot| &slot.metadata)
                .zip(&new_pane_pids);
            let floating = floating_panes_layout
                .iter()
                .filter(|slot| !matches!(slot.run, Some(yinz_types::input::layout::Run::Plugin(_))))
                .map(|slot| &slot.metadata)
                .zip(&new_floating_pane_pids);
            for (metadata, (id, _)) in tiled.chain(floating) {
                if !metadata.is_empty() && adopted_commands.contains_key(id) {
                    retained_metadata.insert(*id, metadata.clone());
                }
            }
        }
        let retained_terminals: Vec<_> = new_pane_pids
            .iter()
            .chain(&new_floating_pane_pids)
            .filter_map(|(id, held_command)| {
                adopted_commands.get(id).map(|&command| {
                    (
                        *id,
                        command.clone(),
                        held_command.clone(),
                        retained_metadata.remove(id).unwrap_or_default(),
                    )
                })
            })
            .collect();
        let spawned_panes: Vec<_> = new_terminal_pane_ids
            .iter()
            .copied()
            .filter(|id| !matches!(id, PaneId::Terminal(id) if adopted_commands.contains_key(id)))
            .chain(
                new_plugin_ids
                    .values()
                    .flatten()
                    .copied()
                    .map(PaneId::Plugin),
            )
            .collect();
        let should_change_focus_to_new_tab = should_change_focus_to_new_tab
            && self.core.bus.senders.session.owns_attachment(client_id);
        let applied = self.apply_layout(
            layout,
            floating_panes_layout,
            new_pane_pids,
            new_floating_pane_pids,
            new_plugin_ids,
            tab_id,
            should_change_focus_to_new_tab,
            client_id,
            blocking_terminal,
        );
        if let Ok(source) = &applied {
            self.core.opening_layout_landed = true;
            if let Some(source) = source {
                pending.remove_client_plugin_output(*source);
            }
        }
        let layout_failed = applied.is_err();
        if let Err(error) = applied {
            if self.transfer.migration_tab_pending(tab_id) {
                self.disarm_provisional_text();
                self.transfer.fail_migration_adoption(format!(
                    "migration layout {tab_id} failed: {error:#}"
                ));
            }
            let mut message = format!("Failed to apply layout for tab {tab_id}: {error:#}");
            if let Some(completion) = completion_tx.as_mut() {
                completion.set_exit_status(1);
                completion.set_error_message(message.clone());
            }
            self.discard_spawned_layout_panes(spawned_panes, pending);
            let retained = if !retained_terminals.is_empty() {
                let retention = (|| {
                    if !self.core.tabs.contains_key(&tab_id) {
                        self.new_tab(tab_id, (vec![], vec![]), None, None)?;
                    }
                    self.core
                        .tabs
                        .get_mut(&tab_id)
                        .context("missing adopted-pane destination")?
                        .retain_adopted_layout_terminals(retained_terminals, client_id)
                })();
                match retention {
                    Ok(()) => {
                        message.push_str(
                            "; transferred terminals were retained in their destination tab",
                        );
                        true
                    },
                    Err(error) => {
                        message.push_str(&format!(
                            "; could not finish retaining transferred terminals: {error:#}"
                        ));
                        adopted_commands.keys().all(|id| {
                            self.core
                                .tabs
                                .values()
                                .any(|tab| tab.has_pane_with_pid(&PaneId::Terminal(*id)))
                        })
                    },
                }
            } else {
                false
            };
            self.recover_pending_tab(tab_id, Some((client_id, &message)))
                .non_fatal();
            for pane_id in &new_terminal_pane_ids {
                if self.restore_staged_transfer_state(*pane_id) {
                    self.fire_agent_start_for_new_pane(*pane_id);
                }
            }
            self.warp.reject_layout(tab_id, retained, &message);
            self.report_layout_error(message, client_id, &mut completion_tx);
        }
        for pane_id in &new_terminal_pane_ids {
            if self.restore_staged_transfer_state(*pane_id) {
                self.fire_agent_start_for_new_pane(*pane_id);
            }
        }
        // The tab has landed. From here a step that fails must not keep back the output and the
        // requests that waited for it: nothing would let them go later.
        for (terminal_id, _, agent) in adopted_terminals {
            let Some(agent) = agent else {
                continue;
            };
            let pane_id = PaneId::Terminal(terminal_id);
            let reported = apply_pane_agent_report(self, pane_id, Some(agent));
            if reported.as_ref().is_ok_and(|found| !found) {
                Err::<(), _>(anyhow!(
                    "adopted agent record refers to missing terminal pane {terminal_id}"
                ))
                .non_fatal();
            }
            self.go_on_after_landing(reported.map(|_| ()));
        }
        let focus =
            (should_change_focus_to_new_tab && !layout_failed).then_some((tab_id, client_id));
        let switched = self.finish_layout_navigation(pending, focus);
        self.go_on_after_landing(switched);

        for pane_id in new_terminal_pane_ids {
            pending.replay_for_pane(self, pane_id);
        }

        let mut removed_plugin_panes = false;
        for plugins in loaded_plugins.values() {
            for (plugin_id, render_client) in plugins {
                // The plugin declared no pane, or is gone, before its slot landed: the slot
                // goes, and the first render must not wait for a plugin that never renders.
                if self.plugin_has_no_pane(*plugin_id) {
                    removed_plugin_panes |= self.remove_plugin_pane_quietly(*plugin_id);
                    continue;
                }
                self.apply_manifest_identity(*plugin_id);
                let pane_id = PaneId::Plugin(*plugin_id);
                let plugin_exists = self
                    .core
                    .tabs
                    .values()
                    .any(|tab| tab.has_plugin(*plugin_id));
                if plugin_exists {
                    if self
                        .core
                        .bus
                        .senders
                        .session
                        .owns_attachment(*render_client)
                    {
                        self.core
                            .render_blocker
                            .register_blocking_plugin(*plugin_id, *render_client);
                    }
                    if let Some(pending_events) = pending.waiting_for_pane.remove(&pane_id) {
                        let replayed = replay_pending_plugin_events(self, pending_events);
                        self.go_on_after_landing(replayed);
                    }
                }
            }
        }
        if removed_plugin_panes {
            self.retain_only_existing_panes_in_pane_groups();
            let reported = self.log_and_report_session_state();
            self.go_on_after_landing(reported);
        }

        self.refresh_agent_worktrees();
        self.sync_nested_guest_fullscreen_state();
        self.replay_events_waiting_for_layout(pending);
        self.warp.complete_tab_adoption(tab_id);

        Ok(())
    }

    /// Only interactive clients viewing this tab contribute to its bounds, and a client whose
    /// window shows another session views nothing.
    /// Without a contributing viewer, the tab retains its current geometry.
    pub(super) fn tab_surface_size(&self, tab_id: TabId) -> Option<Size> {
        self.min_client_size(|client_id| self.core.active_tab_ids.get(client_id) == Some(&tab_id))
    }

    /// Reflow tabs against their viewers and remember a fallback size for creating detached tabs.
    ///
    /// The recording belongs here rather than at the debounced render that follows: a client that
    /// attaches and detaches inside that window would otherwise leave `last_surface_size` on its
    /// pre-attach value. Once every client has detached, `size_for_client` uses it so a
    /// `yinz action new-tab` can build a tab at the most recently recorded session minimum.
    pub(super) fn reflow_all_tabs(&mut self) -> Result<()> {
        // `and` evaluates every tab while retaining the first error: tabs are sized independently,
        // so one that cannot finish must not strand the others at a stale size.
        let mut result = Ok(());
        for tab_id in self.core.tabs.keys().copied().collect::<Vec<_>>() {
            result = result.and(self.reflow_tab(tab_id));
        }
        result.context("failed to reflow every tab")?;
        self.remember_surface_size();
        Ok(())
    }

    /// Reflow for a client that is joining. Only its own tab failing is a reason to turn it away:
    /// another viewer's tab retries on the next frame whether or not this client stays.
    pub(super) fn reflow_tabs_for_arrival(&mut self, client_id: ClientId) -> Result<()> {
        if let Some(tab_id) = self.core.active_tab_ids.get(&client_id).copied() {
            self.reflow_tab(tab_id)?;
        }
        self.reflow_all_tabs()
            .context("failed to reflow the tabs an arriving client is not joining")
            .non_fatal();
        Ok(())
    }

    /// Lay tab `tab_id` out against its interactive viewers' bounds.
    ///
    /// With no interactive client there is no size to derive, so the tab keeps its last layout
    /// and any pending retry until a viewer returns.
    pub(super) fn reflow_tab(&mut self, tab_id: TabId) -> Result<()> {
        let Some(tab_size) = self.tab_surface_size(tab_id) else {
            return Ok(());
        };
        self.reflow_tab_to(tab_id, tab_size)
    }

    /// Lay out a tab with nothing selectable at the size it will have once `client_id` arrives, so
    /// that recovering parked work judges the room this client will really have. An unviewed tab's
    /// geometry is whatever its last viewers left it, and only a visit changes it - so a refusal
    /// based on that alone could never clear. A tab the client then does not enter is put back by
    /// the next reflow if it has viewers, and otherwise waits for its next visit like any other.
    pub(super) fn size_empty_tab_for_arrival(
        &mut self,
        tab_id: TabId,
        client_id: ClientId,
    ) -> Result<()> {
        if self
            .core
            .tabs
            .get(&tab_id)
            .is_none_or(|tab| tab.is_pending() || tab.has_selectable_panes())
        {
            return Ok(());
        }
        let everyone_moves = self.core.session_is_mirrored;
        let Some(tab_size) = self.min_client_size(|id| {
            everyone_moves || *id == client_id || self.core.active_tab_ids.get(id) == Some(&tab_id)
        }) else {
            return Ok(());
        };
        self.reflow_tab_to(tab_id, tab_size)
    }

    fn reflow_tab_to(&mut self, tab_id: TabId, tab_size: Size) -> Result<()> {
        if let Some(tab) = self.core.tabs.get_mut(&tab_id)
            && (tab.get_display_area() != tab_size
                || self.core.tabs_needing_reflow.contains(&tab_id))
        {
            // A failed resize finishes the layout but still has pane sizes left to send.
            self.core.tabs_needing_reflow.insert(tab_id);
            tab.resize_whole_tab_to(tab_size)
                .with_context(|| format!("failed to lay out tab {tab_id} at {tab_size:?}"))?;
            self.core.tabs_needing_reflow.remove(&tab_id);
            tab.set_force_render();
            self.permission_surfaces_changed();
            self.sync_nested_guest_fullscreen_state();
        }
        Ok(())
    }

    /// This tab's display area at the screen origin.
    pub(super) fn tab_surface(&self, tab_id: TabId) -> Option<Viewport> {
        let tab = self.core.tabs.get(&tab_id)?;
        let size = self
            .tab_surface_size(tab_id)
            .unwrap_or_else(|| tab.get_display_area());
        Some(Viewport {
            x: 0,
            y: 0,
            cols: size.cols,
            rows: size.rows,
        })
    }

    /// The display area of the tab this client is viewing, which its overlays are laid out against.
    pub(super) fn client_surface(&self, client_id: ClientId) -> Option<Viewport> {
        self.core
            .active_tab_ids
            .get(&client_id)
            .and_then(|tab_id| self.tab_surface(*tab_id))
    }
}
