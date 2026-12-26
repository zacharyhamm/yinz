//! Panes as the pty thread and the CLI see them: bytes arriving for a terminal, a new pane to
//! place, a pane to close, focus or dump.
use yinz_runtime::errors::prelude::*;
use yinz_types::internal_ids::TabId;
use yinz_types::internal_ids::TerminalId;

use super::agent_placement::is_agent_spawn;
use super::thread_main::{replay_pending_pane_event, PendingEvents};
use super::{active_tab_and_connected_client_id, Screen, ScreenInstruction};
use crate::panes::PaneId;
use crate::pty::{ClientTabIndexOrPaneId, PtyInstruction};
use crate::route::NotificationEnd;
use crate::tab::Tab;
use crate::{ClientId, ServerInstruction};
use std::time::Instant;
use yinz_bus::pty::VteBytes;
use yinz_bus::screen::NewPaneRequest;
use yinz_bus::screen::{HoldForCommand, InitialTitle};
use yinz_types::agent::launch::LaunchReason;
use yinz_types::data::{Event, NewPanePlacement};
use yinz_types::geometry::Direction;
use yinz_types::input::layout::Run;

impl Screen {
    /// Focuses a pane by id for a client. An already focused pane is a successful no-op;
    /// a missing pane answers the completion with an error. Deferred while a tab's layout
    /// has not landed, for the reason `GoToTab` is.
    pub(super) fn focus_pane_by_request(
        &mut self,
        pane_id: PaneId,
        should_float_if_hidden: bool,
        should_be_in_place_if_hidden: bool,
        client_id: ClientId,
        mut completion_tx: Option<NotificationEnd>,
        pending: &mut PendingEvents,
    ) -> Result<()> {
        let headless = match pane_id {
            PaneId::Plugin(plugin_id) => self.headless_plugin_error(plugin_id),
            PaneId::Terminal(_) => None,
        };
        let pane_exists = self.tab_containing_pane(pane_id).is_some();
        if let Some(error) = headless {
            if let Some(c) = completion_tx.as_mut() {
                c.set_exit_status(1);
                c.set_error_message(error);
            }
        } else if !pane_exists {
            if let Some(c) = completion_tx.as_mut() {
                c.set_exit_status(1);
                c.set_error_message(format!("Pane with id {:?} not found", pane_id));
            }
        } else if self.has_pending_tabs() {
            // Deferred for the reason `GoToTab` is: a tab whose layout has not landed
            // has provisional geometry, and its layout landing may move the client
            // itself. A plugin that spawned a pane into a tab made for it focuses the
            // pane in the same breath, and that focus should land after the layout,
            // on the tab as it really is.
            pending
                .waiting_for_tab
                .push(ScreenInstruction::FocusPaneWithId(
                    pane_id,
                    should_float_if_hidden,
                    should_be_in_place_if_hidden,
                    client_id,
                    completion_tx,
                ));
        } else {
            self.focus_existing_pane_now(
                pane_id,
                should_float_if_hidden,
                should_be_in_place_if_hidden,
                client_id,
            )?;
        }
        Ok(())
    }

    /// Execute focus while the caller owns the screen turn and layouts are ready.
    /// Web identity checks must not be separated from local focus by another queued action.
    pub(super) fn focus_existing_pane_now(
        &mut self,
        pane_id: PaneId,
        should_float_if_hidden: bool,
        should_be_in_place_if_hidden: bool,
        client_id: ClientId,
    ) -> Result<()> {
        let already_focused = self
            .get_active_pane_id(&client_id)
            .map(|active| active == pane_id)
            .unwrap_or(false);
        if !already_focused {
            self.focus_pane_with_id(
                pane_id,
                should_float_if_hidden,
                should_be_in_place_if_hidden,
                client_id,
            )?;
            self.clear_bell_for_pane_id(pane_id, client_id);
            self.sync_scroll_mode_on_focus(client_id)?;
            self.log_and_report_session_state()?;
            // Quiet panes may produce no subsequent PTY or plugin activity.
            // Publish the new cursor, focus frame and host directory ourselves.
            self.render()?;
        }
        Ok(())
    }

    /// Closes a pane, whether its command exited on its own (no client, no completion: the
    /// `pane_exit` hook's moment) or an action asked for it. A close for a pane that has not
    /// been placed yet waits in `pending` for it; a plugin is also unloaded meanwhile.
    pub(super) fn close_pane_from_instruction(
        &mut self,
        id: PaneId,
        client_id: Option<ClientId>,
        completion_tx: Option<NotificationEnd>,
        exit_status: Option<i32>,
        pending: &mut PendingEvents,
    ) -> Result<()> {
        // A command pane whose command exited without `hold_on_close` arrives here from
        // the pty with no client and no completion; explicit ID-targeted actions carry
        // a completion. A plugin's `close_self` also has neither, but no command. This is the `pane_exit`
        // hook's moment for a pane that is not held.
        if client_id.is_none()
            && completion_tx.is_none()
            && let Some(run_command) = self
                .tab_containing_pane(id)
                .and_then(|tab| tab.pane_run_command(id))
        {
            self.fire_pane_exit_hook(id, exit_status, &run_command, false);
        }
        self.close_pane_without_exit_hook(id, client_id, completion_tx, exit_status, pending)
    }

    /// `close_pane_from_instruction` for a close that is no process's exit, so no `pane_exit`
    /// hook's moment either, though it has neither a client nor a completion: a slot the plugin
    /// thread gives up, whose held command never ran.
    pub(super) fn close_pane_without_exit_hook(
        &mut self,
        id: PaneId,
        client_id: Option<ClientId>,
        completion_tx: Option<NotificationEnd>,
        exit_status: Option<i32>,
        pending: &mut PendingEvents,
    ) -> Result<()> {
        let requested = client_id.is_some() || completion_tx.is_some();
        // An explicit close of a placed pane retains its agents itself, once no guard refuses it.
        if !requested || self.tab_containing_pane(id).is_none() {
            self.retain_closed_agent(id, std::time::Instant::now());
        }
        // A headless plugin has no pane to close, nor has one still resolving its repository:
        // closing it unloads it. The plugin thread reports the unload with `PluginUnloaded`; the
        // action is done once it is asked.
        if let PaneId::Plugin(plugin_id) = id
            && self.closes_by_unloading(plugin_id)
        {
            self.unload_paneless_plugin(plugin_id);
            drop(completion_tx);
            return Ok(());
        }
        if self.core.destroyed_panes.contains(&id) && self.tab_containing_pane(id).is_none() {
            drop(completion_tx);
        } else if requested {
            if self.tab_containing_pane(id).is_some() {
                self.close_pane_explicitly(id, completion_tx);
            } else {
                pending
                    .waiting_for_pane
                    .entry(id)
                    .or_default()
                    .push(ScreenInstruction::ClosePane(
                        id,
                        client_id,
                        completion_tx,
                        exit_status,
                    ));
                // A terminal ends when it is placed. A plugin's pane may never come: its load
                // can fail before it declares one, or its placement can wait for a client. So
                // ask for the unload now, which `PluginUnloaded` reports and which settles the
                // close. The close still waits, for a placement already queued ahead of that.
                if matches!(id, PaneId::Plugin(_)) {
                    self.core
                        .bus
                        .senders
                        .send_to_pty(PtyInstruction::ClosePane(id, None))
                        .context("failed to unload a plugin that has no pane yet")
                        .non_fatal();
                }
            }
        } else {
            self.repaint_tab_of_closing_overlay(id);
            if let Some(tab) = self.tab_containing_pane_mut(id) {
                tab.close_pane(id, false, exit_status);
                if !tab.has_pane_with_pid(&id) {
                    self.cleanup_closed_pane(id);
                }
            } else {
                pending
                    .waiting_for_pane
                    .entry(id)
                    .or_default()
                    .push(ScreenInstruction::ClosePane(id, None, None, exit_status));
            }
            // Natural process exit still owes the PTY its resource cleanup.
            let _ = self
                .core
                .bus
                .senders
                .send_to_pty(PtyInstruction::ClosePane(id, None));
        }

        let connected_client_ids: Vec<ClientId> =
            self.core.active_tab_ids.keys().copied().collect();
        for connected_client_id in connected_client_ids {
            self.sync_scroll_mode_on_focus(connected_client_id)?;
        }
        Ok(())
    }

    /// Writes a pane's screen (the named one, or the client's active one) to `file`, or sends it
    /// back to the CLI client as log output when no file is named. A named pane that does not exist
    /// is an error: an empty dump would pass for an empty screen.
    pub(super) fn dump_screen(
        &mut self,
        file: Option<String>,
        client_id: ClientId,
        full: bool,
        pane_id: Option<PaneId>,
        mut completion_tx: Option<NotificationEnd>,
        cli_client_id: Option<ClientId>,
        ansi: bool,
    ) -> Result<()> {
        if let Some(pane_id) = pane_id
            && self.tab_containing_pane(pane_id).is_none()
        {
            Self::report_pane_not_found(pane_id, &mut completion_tx);
            return Ok(());
        }
        match file {
            Some(file_path) => {
                // Write dump to file (existing behavior)
                match pane_id {
                    Some(pane_id) => {
                        if let Some(tab) = self.tab_containing_pane_mut(pane_id) {
                            if ansi {
                                tab.dump_with_ansi_terminal_screen(
                                    Some(file_path.clone()),
                                    pane_id,
                                    full,
                                )?;
                            } else {
                                tab.dump_terminal_screen(Some(file_path.clone()), pane_id, full)?;
                            }
                        }
                    },
                    None => {
                        if ansi {
                            active_tab_and_connected_client_id!(
                                self,
                                client_id,
                                |tab: &mut Tab, client_id: ClientId| tab.dump_with_ansi_active_terminal_screen(
                                    Some(file_path.to_string()),
                                    client_id,
                                    full
                                ),
                                ?
                            );
                        } else {
                            active_tab_and_connected_client_id!(
                                self,
                                client_id,
                                |tab: &mut Tab, client_id: ClientId| tab.dump_active_terminal_screen(
                                    Some(file_path.to_string()),
                                    client_id,
                                    full
                                ),
                                ?
                            );
                        }
                    },
                }
                self.render()?;
                drop(completion_tx);
            },
            None => {
                // Dump to STDOUT via Log
                let dump = match pane_id {
                    Some(pane_id) => {
                        let mut result = String::new();
                        if let Some(tab) = self.tab_containing_pane_mut(pane_id) {
                            let dump = if ansi {
                                tab.get_dump_with_ansi_terminal_screen(pane_id, full)
                            } else {
                                tab.get_dump_terminal_screen(pane_id, full)
                            };
                            if let Some(dump) = dump {
                                result = dump;
                            }
                        }
                        result
                    },
                    None => {
                        let mut result = String::new();
                        if ansi {
                            active_tab_and_connected_client_id!(
                                self,
                                client_id,
                                |tab: &mut Tab, client_id: ClientId| {
                                    result = tab.get_dump_with_ansi_active_terminal_screen(client_id, full);
                                    Ok::<(), anyhow::Error>(())
                                },
                                ?
                            );
                        } else {
                            active_tab_and_connected_client_id!(
                                self,
                                client_id,
                                |tab: &mut Tab, client_id: ClientId| {
                                    result = tab.get_dump_active_terminal_screen(client_id, full);
                                    Ok::<(), anyhow::Error>(())
                                },
                                ?
                            );
                        }
                        result
                    },
                };
                self.core
                    .bus
                    .senders
                    .send_to_server(ServerInstruction::Log(
                        vec![dump],
                        cli_client_id.unwrap_or(client_id),
                        completion_tx,
                    ))?;
            },
        }
        Ok(())
    }

    /// The pty thread has opened a terminal (or a plugin has been placed): put its pane where
    /// the instruction says - beside a client's active pane, in a given tab, or split off a named
    /// pane - holding it for its command if asked, then replay what was waiting for the pane.
    pub(super) fn place_new_pane(
        &mut self,
        pid: PaneId,
        initial_pane_title: Option<InitialTitle>,
        hold_for_command: HoldForCommand,
        invoked_with: Option<Run>,
        new_pane_placement: NewPanePlacement,
        start_suppressed: bool,
        client_or_tab_index: ClientTabIndexOrPaneId,
        mut completion_tx: Option<NotificationEnd>,
        set_blocking: bool,
        pending: &mut PendingEvents,
    ) -> Result<()> {
        self.warp.pane_arrived(pid);
        if let Some(c) = completion_tx.as_mut() {
            c.set_affected_pane_id(pid)
        }

        let original_target = client_or_tab_index;
        // Taken from the request itself. A target without a client does not say this, and neither
        // does the client that stands in for a plugin's missing pane.
        let leaves_focus_alone = matches!(
            original_target,
            ClientTabIndexOrPaneId::ClientIdNoFocus(_)
                | ClientTabIndexOrPaneId::TabIndexNoFocus(_)
                | ClientTabIndexOrPaneId::PaneIdNoFocus(_)
        );
        let managed_gate = completion_tx.as_ref().and_then(|c| c.launch.clone());
        let captured_source = completion_tx.as_ref().and_then(|c| c.agent_source.as_ref());
        let agent = captured_source.is_some()
            || managed_gate.is_some()
            || (is_agent_spawn(invoked_with.as_ref())
                && !self.agents.staged_transfers().any(|pane| pane == pid));
        let mut client_or_tab_index = self.resolve_pane_placement(original_target);
        // A strict pane target follows the source even if it moved after launch began.
        let source = captured_source.map(|source| source.pane_id()).or(
            match (original_target, &new_pane_placement) {
                (
                    ClientTabIndexOrPaneId::PaneId(source @ PaneId::Terminal(_))
                    | ClientTabIndexOrPaneId::PaneIdNoFocus(source @ PaneId::Terminal(_)),
                    NewPanePlacement::Tiled {
                        direction: None, ..
                    },
                ) if agent && !start_suppressed => Some(source),
                _ => None,
            },
        );
        if let Some(source) = source {
            let source_is_current = match captured_source {
                Some(captured) => self.core.terminal_source(source).as_ref() == Some(captured),
                None => managed_gate.is_none(),
            };
            let destination = source_is_current
                .then(|| self.tab_id_containing_pane(source))
                .flatten()
                .filter(|tab| !self.core.deferred_tab_closes.contains(tab));
            let Some(destination) = destination else {
                let message = format!(
                    "source pane {source} changed or is no longer available in this session"
                );
                if let Some(c) = completion_tx.as_mut() {
                    c.set_error_message(message.clone());
                }
                if let Some(gate) = &managed_gate {
                    gate.revoke(LaunchReason::SourceChanged);
                }
                pending.waiting_for_pane.remove(&pid);
                self.forget_unplaced_pane(pid, message);
                return Ok(());
            };
            if self.core.tabs[&destination].is_pending() {
                pending
                    .waiting_for_tab
                    .push(ScreenInstruction::NewPane(Box::new(NewPaneRequest {
                        pane_id: pid,
                        initial_pane_title,
                        hold_for_command,
                        invoked_with,
                        new_pane_placement,
                        start_suppressed,
                        client_or_tab_index: original_target,
                        completion_tx,
                        set_blocking,
                    })));
                return Ok(());
            }
            client_or_tab_index = ClientTabIndexOrPaneId::TabIndexNoFocus(destination);
        }

        let mut resolved_controller = None;
        if let Some(c) = completion_tx.as_mut().filter(|_| !set_blocking) {
            c.wait_for_placement();
            if let Some(reason) = c.launch.as_ref().and_then(|gate| gate.snapshot().revoked) {
                let message = format!("agent reservation revoked: {reason:?}");
                c.set_error_message(message.clone());
                pending.waiting_for_pane.remove(&pid);
                self.forget_unplaced_pane(pid, message);
                return Ok(());
            }
            // Resolving a destination on the host is only a hint until Screen admits the
            // placeholder. Follow a controller that moved in that interval; after admission
            // the slot's tab incarnation is fixed and a move revokes it instead.
            if let Some(gate) = c
                .launch
                .as_ref()
                .filter(|gate| gate.snapshot().slot.is_none())
                && let Some(target) = c.agent_tab.as_mut()
            {
                let destination = if let Some(reference) = &target.controller_ref {
                    Some(self.resolve_controller_destination(reference))
                } else {
                    target.stack_controller.map(|pane| {
                        self.tab_id_containing_pane(pane)
                            .map(|tab| (pane, tab))
                            .ok_or(LaunchReason::ControllerClosed)
                    })
                };
                match destination {
                    Some(Ok((pane, tab_id))) => {
                        resolved_controller = Some(pane);
                        target.tab_id = tab_id;
                        target.lifetime = self.core.tabs[&tab_id].agent_tab_lifetime();
                        target.stack_controller = target.stack_controller.map(|_| pane);
                        gate.destination(target.clone());
                        client_or_tab_index = ClientTabIndexOrPaneId::TabIndexNoFocus(tab_id);
                    },
                    Some(Err(reason)) => {
                        gate.revoke(reason);
                        let message =
                            format!("controller unavailable during agent launch: {reason:?}");
                        c.set_error_message(message.clone());
                        pending.waiting_for_pane.remove(&pid);
                        self.forget_unplaced_pane(pid, message);
                        return Ok(());
                    },
                    None => {},
                }
            }
            if let Some(target) = &c.agent_tab {
                let live = target
                    .stack_controller
                    .is_none_or(|owner| self.tab_id_containing_pane(owner) == Some(target.tab_id))
                    && !self.core.deferred_tab_closes.contains(&target.tab_id)
                    && self
                        .core
                        .tabs
                        .get(&target.tab_id)
                        .is_some_and(|tab| tab.owns_agent_tab_lifetime(&target.lifetime));
                if !live {
                    if let Some(gate) = &c.launch {
                        gate.revoke(yinz_types::agent::launch::LaunchReason::DestinationClosed);
                    }
                    c.set_error_message("destination tab closed during agent launch".into());
                    pending.waiting_for_pane.remove(&pid);
                    self.forget_unplaced_pane(
                        pid,
                        "destination tab closed during agent launch".into(),
                    );
                    return Ok(());
                }
            }
        }
        // The CLI can spawn before the initial NewTab arrives from the plugin thread.
        if !self.core.has_created_tab
            && matches!(
                client_or_tab_index,
                ClientTabIndexOrPaneId::ClientId(_) | ClientTabIndexOrPaneId::ClientIdNoFocus(_)
            )
            && completion_tx.as_ref().is_none_or(|c| c.agent_tab.is_none())
        {
            pending
                .waiting_for_tab
                .push(ScreenInstruction::NewPane(Box::new(NewPaneRequest {
                    pane_id: pid,
                    initial_pane_title,
                    hold_for_command,
                    invoked_with,
                    new_pane_placement,
                    start_suppressed,
                    client_or_tab_index,
                    completion_tx,
                    set_blocking,
                })));
            return Ok(());
        }

        let client_destination = match client_or_tab_index {
            ClientTabIndexOrPaneId::ClientId(client_id)
            | ClientTabIndexOrPaneId::ClientIdNoFocus(client_id) => {
                let connected_client = self.connected_client_to_act_for(client_id);
                let tab_id = match connected_client {
                    Some(client) => self.core.active_tab_ids.get(&client).copied(),
                    None => self.core.tabs.keys().next().copied(),
                };
                let Some(tab_id) = tab_id.filter(|tab| {
                    self.core.tabs.contains_key(tab) && !self.core.deferred_tab_closes.contains(tab)
                }) else {
                    let message = "cannot place pane: destination tab no longer exists";
                    if let Some(c) = completion_tx.as_mut() {
                        c.set_error_message(message.into());
                    }
                    if let Some(gate) = &managed_gate {
                        gate.revoke(LaunchReason::DestinationClosed);
                    }
                    pending.waiting_for_pane.remove(&pid);
                    self.forget_unplaced_pane(pid, message.into());
                    return Ok(());
                };
                Some((connected_client, tab_id))
            },
            _ => None,
        };

        let mut blocking_notification = if set_blocking {
            completion_tx.take()
        } else {
            None
        };

        if let Some(target) = completion_tx
            .as_ref()
            .and_then(|c| c.agent_tab.as_ref())
            .filter(|t| t.stack_controller.is_some())
        {
            client_or_tab_index = ClientTabIndexOrPaneId::TabIndexNoFocus(target.tab_id);
        }
        // Keep the tab incarnation with the completion so managed launches and the
        // held command both refer to the tab that accepted the pane.
        if let Some(c) = completion_tx.as_mut() {
            let tab_id = match client_or_tab_index {
                ClientTabIndexOrPaneId::TabIndex(id)
                | ClientTabIndexOrPaneId::TabIndexNoFocus(id)
                | ClientTabIndexOrPaneId::TabIndexForClient(id, _) => Some(id),
                ClientTabIndexOrPaneId::ClientId(_)
                | ClientTabIndexOrPaneId::ClientIdNoFocus(_) => {
                    client_destination.map(|(_, tab)| tab)
                },
                ClientTabIndexOrPaneId::PaneId(id)
                | ClientTabIndexOrPaneId::PaneIdNoFocus(id)
                | ClientTabIndexOrPaneId::PaneIdOrClient(id, _) => self.tab_id_containing_pane(id),
            };
            if let Some(tab) = tab_id.and_then(|id| self.core.tabs.get(&id)) {
                c.agent_tab
                    .get_or_insert_with(|| yinz_bus::route::AgentTabPlacement {
                        tab_id: tab.id(),
                        lifetime: tab.agent_tab_lifetime(),
                        created: c.created_tab_id == Some(tab.id()),
                        controller_ref: None,
                        stack_controller: None,
                    });
            }
        }
        if let Some(completion) = completion_tx.as_ref().filter(|c| c.launch.is_some())
            && let Some(destination) = &completion.agent_tab
        {
            client_or_tab_index = ClientTabIndexOrPaneId::TabIndexNoFocus(destination.tab_id);
            if self
                .core
                .tabs
                .get(&destination.tab_id)
                .is_some_and(|tab| tab.is_pending())
            {
                pending
                    .waiting_for_tab
                    .push(ScreenInstruction::NewPane(Box::new(NewPaneRequest {
                        pane_id: pid,
                        initial_pane_title,
                        hold_for_command,
                        invoked_with,
                        new_pane_placement,
                        start_suppressed,
                        client_or_tab_index,
                        completion_tx,
                        set_blocking,
                    })));
                return Ok(());
            }
        }
        if let Some(completion) = &completion_tx
            && let (Some(gate), Some(destination)) = (&completion.launch, &completion.agent_tab)
        {
            gate.destination(destination.clone());
        }
        let stack_controller = completion_tx
            .as_ref()
            .and_then(|c| c.agent_tab.as_ref())
            .and_then(|target| target.stack_controller);
        let launch_metadata = completion_tx
            .as_mut()
            .map(|c| std::mem::take(&mut c.pane_metadata))
            .unwrap_or_default();
        let empty_launch_tab = completion_tx
            .as_ref()
            .and_then(|c| c.agent_tab.as_ref())
            .filter(|target| target.created)
            .and_then(|target| self.core.tabs.get(&target.tab_id))
            .filter(|tab| tab.agent_tab_cleanup_allowed() && tab.get_all_pane_ids().is_empty())
            .map(|tab| tab.id());
        let mut placed_in: Option<TabId> = None;
        let insertion = (|| -> Result<()> {
            // The new pane starts empty, so the launch's entries are its whole contribution to
            // the session budget. Refuse before placing rather than retain an untagged worker.
            if !launch_metadata.is_empty()
                && let Err(error) = yinz_types::data::pane_metadata_bytes(&launch_metadata)
                    .map_err(|e| anyhow!(e))
                    .and_then(|bytes| self.check_metadata_capacity(bytes))
            {
                if let Some(gate) = &managed_gate {
                    gate.revoke(yinz_types::agent::launch::LaunchReason::InvalidRequest);
                }
                return Err(error.context("agent placement rejected"));
            }
            match client_or_tab_index {
                ClientTabIndexOrPaneId::ClientId(client_id)
                | ClientTabIndexOrPaneId::ClientIdNoFocus(client_id) => {
                    let should_focus_pane =
                        matches!(client_or_tab_index, ClientTabIndexOrPaneId::ClientId(_));
                    let (connected_client, tab_id) =
                        client_destination.context("resolve client pane destination")?;
                    let tab = self
                        .core
                        .tabs
                        .get_mut(&tab_id)
                        .context("client pane destination disappeared before insertion")?;
                    insert_new_pane(
                        tab,
                        pid,
                        initial_pane_title,
                        invoked_with,
                        start_suppressed,
                        should_focus_pane,
                        leaves_focus_alone,
                        new_pane_placement,
                        connected_client,
                        &mut blocking_notification,
                        agent,
                        managed_gate.as_deref(),
                    )
                    .context("insert pane into the client's tab")?;
                    placed_in = Some(tab.id());
                    if should_focus_pane {
                        self.sync_scroll_mode_on_focus(client_id)?;
                    }
                },
                ClientTabIndexOrPaneId::TabIndex(tab_index)
                | ClientTabIndexOrPaneId::TabIndexNoFocus(tab_index)
                | ClientTabIndexOrPaneId::TabIndexForClient(tab_index, _) => {
                    let requesting_client = match client_or_tab_index {
                        ClientTabIndexOrPaneId::TabIndexForClient(_, client) => Some(client),
                        _ => None,
                    };
                    let should_focus_pane = requesting_client.map_or_else(
                        || matches!(client_or_tab_index, ClientTabIndexOrPaneId::TabIndex(_)),
                        |client| self.core.active_tab_ids.get(&client) == Some(&tab_index),
                    );
                    // Some placements (directional split, stacked without a
                    // target pane) need a client_id to know which pane to
                    // split relative to. Only resolve one when required.
                    let needs_client_id = matches!(
                        new_pane_placement,
                        NewPanePlacement::Tiled {
                            direction: Some(_),
                            ..
                        } | NewPanePlacement::Stacked {
                            pane_id_to_stack_under: None,
                            ..
                        }
                    );
                    let client_id = if requesting_client.is_some() {
                        requesting_client
                    } else if needs_client_id {
                        self.core
                            .active_tab_ids
                            .iter()
                            .find(|(_, tid)| **tid == tab_index)
                            .map(|(cid, _)| *cid)
                            .or_else(|| self.core.active_tab_ids.keys().next().copied())
                    } else {
                        None
                    };
                    if let Some(active_tab) = self.core.tabs.get_mut(&tab_index) {
                        if let Some(controller) = stack_controller {
                            if let Err(reason) = active_tab.admit_controller_worker(
                                controller,
                                pid,
                                initial_pane_title,
                                invoked_with,
                            ) {
                                if let Some(gate) = &managed_gate {
                                    gate.revoke(reason);
                                }
                                anyhow::bail!("worker placement rejected: {reason:?}");
                            }
                        } else {
                            insert_new_pane(
                                active_tab,
                                pid,
                                initial_pane_title,
                                invoked_with,
                                start_suppressed,
                                should_focus_pane,
                                leaves_focus_alone,
                                new_pane_placement,
                                client_id,
                                &mut blocking_notification,
                                agent,
                                managed_gate.as_deref(),
                            )
                            .context("insert pane into the requested tab")?;
                        }
                        placed_in = Some(tab_index);
                    } else {
                        anyhow::bail!("tab index {tab_index:?} not found");
                    }
                },
                ClientTabIndexOrPaneId::PaneId(pane_id)
                | ClientTabIndexOrPaneId::PaneIdNoFocus(pane_id)
                | ClientTabIndexOrPaneId::PaneIdOrClient(pane_id, _) => {
                    // The second spelling cannot reach here - it was resolved above - but
                    // an arm for it keeps the match exhaustive without a catch-all.
                    let mut found = false;
                    let all_tabs = self.get_tabs_mut();
                    let should_focus_pane = false;
                    for tab in all_tabs.values_mut() {
                        if tab.has_pane_with_pid(&pane_id) {
                            match new_pane_placement {
                                NewPanePlacement::Tiled {
                                    direction: Some(direction),
                                    borderless,
                                } => {
                                    if direction == Direction::Left || direction == Direction::Right
                                    {
                                        tab.vertical_split_of_pane_id(
                                            pid,
                                            initial_pane_title,
                                            invoked_with,
                                            pane_id,
                                            blocking_notification.take(),
                                            borderless,
                                        )?;
                                    } else {
                                        tab.horizontal_split_of_pane_id(
                                            pid,
                                            initial_pane_title,
                                            invoked_with,
                                            pane_id,
                                            blocking_notification.take(),
                                            borderless,
                                        )?;
                                    }
                                },
                                _ => {
                                    insert_new_pane(
                                        tab,
                                        pid,
                                        initial_pane_title,
                                        invoked_with,
                                        start_suppressed,
                                        should_focus_pane,
                                        leaves_focus_alone,
                                        new_pane_placement,
                                        None,
                                        &mut blocking_notification,
                                        agent,
                                        managed_gate.as_deref(),
                                    )
                                    .context("insert pane beside its target pane")?;
                                },
                            }
                            placed_in = Some(tab.id());
                            found = true;
                            break;
                        }
                    }
                    if !found {
                        anyhow::bail!("no tab contains pane {pane_id:?}");
                    }
                },
            };
            Ok(())
        })();
        if let Err(error) = insertion {
            if let Some(completion) = completion_tx.as_mut().or(blocking_notification.as_mut()) {
                completion.set_error_message(format!("cannot place pane: {error:#}"));
            }
            if !self
                .core
                .tabs
                .values()
                .any(|tab| tab.has_pane_with_pid(&pid))
            {
                pending.waiting_for_pane.remove(&pid);
                self.forget_unplaced_pane(pid, format!("cannot place pane: {error:#}"));
            }
            return Err(error);
        }
        if let Some(metadata) = self.warp.staged_metadata.remove(&pid) {
            self.with_pane(pid, |pane| *pane.metadata_mut() = metadata);
        }
        if !launch_metadata.is_empty() {
            self.with_pane(pid, |pane| pane.metadata_mut().extend(launch_metadata));
        }
        if let Some(tab) = empty_launch_tab.and_then(|id| self.core.tabs.get_mut(&id))
            && tab.get_all_pane_ids() == vec![pid]
        {
            // Only this admitted reservation touched the empty launch-created tab in this
            // Screen turn. Any later user/other-launch activity permanently retires cleanup.
            tab.set_agent_tab_cleanup_allowed(true);
        }
        if stack_controller.is_some()
            && !self
                .core
                .tabs
                .values()
                .any(|tab| tab.can_anchor_tiled_stack(pid))
            && let Some(completion) = completion_tx.as_mut()
        {
            completion
                .set_error_message("worker stack has no room; pane retained for inspection".into());
        }
        if let (Some(gate), Some(tab_id), PaneId::Terminal(terminal)) =
            (&managed_gate, placed_in, pid)
            && let Some(tab) = self.core.tabs.get(&tab_id)
        {
            gate.admit(yinz_types::agent::launch::LaunchSlot {
                pane_id: pid,
                process_generation: terminal.get() as u64,
                tab_id,
                tab_incarnation: tab.agent_tab_incarnation().to_owned(),
                controller: resolved_controller.or(stack_controller),
                worker_region: stack_controller
                    .and_then(|controller| tab.worker_region_id(controller).map(str::to_owned)),
                placement_generation: terminal.get() as u64,
            });
            if let Some(completion) = &completion_tx
                && let Some(placement) = &completion.agent_tab
            {
                self.core.managed_reservations.insert(
                    terminal,
                    super::ManagedReservation {
                        placement: placement.clone(),
                        source: completion.agent_source.clone(),
                    },
                );
            }
        }
        if let Some(completion) = completion_tx.take()
            && let Some(tab) = placed_in.and_then(|id| self.core.tabs.get_mut(&id))
        {
            if tab.has_pane_with_pid(&pid) {
                tab.complete_agent_placement(pid, completion);
            } else {
                self.forget_unplaced_pane(pid, "destination could not accept the pane".into());
            }
        }
        if let (Some(hold_for_command), Some(tab_id)) = (hold_for_command, placed_in)
            && let Some(tab) = self.core.tabs.get_mut(&tab_id)
        {
            let is_first_run = true;
            tab.hold_pane(pid, None, is_first_run, hold_for_command);
        }
        // Before the replay: a pane that exited before the screen created it starts,
        // and then exits, in that order.
        self.restore_staged_transfer_state(pid);
        self.refresh_agent_worktrees();
        self.sync_nested_guest_fullscreen_state();
        self.fire_agent_start_for_new_pane(pid);
        if let Some(pending_events) = pending.waiting_for_pane.remove(&pid) {
            for event in pending_events {
                replay_pending_pane_event(self, event, pending).non_fatal();
            }
        }
        Ok(())
    }

    /// Bytes arrived from a terminal: feed them to the pane that owns it, forwarding a copy to
    /// every plugin subscribed to that command's output. Bytes for a pane that does not exist yet
    /// wait in `pending` for it.
    pub(super) fn handle_pty_bytes(
        &mut self,
        pid: TerminalId,
        vte_bytes: VteBytes,
        pending: &mut PendingEvents,
    ) -> Result<()> {
        self.mark_subscriber_pane_dirty(PaneId::Terminal(pid));
        self.core
            .pane_output_activity
            .insert(PaneId::Terminal(pid), Instant::now());
        let mut vte_bytes = Some(vte_bytes);
        {
            for tab in self.core.tabs.values_mut() {
                if tab.has_terminal_pid(pid) {
                    if let Some(bytes) = vte_bytes.take() {
                        if let Some(yinz_types::input::layout::Run::Command(command)) = tab
                            .get_pane_with_id(PaneId::Terminal(pid))
                            .and_then(|p| p.invoked_with().as_ref())
                            && let Some(origin) = &command.originating_plugin
                        {
                            for ((plugin, client, generation), filter) in
                                &self.core.pane_output_subscriptions
                            {
                                if filter.iter().all(|(k, v)| origin.context.get(k) == Some(v)) {
                                    let _ = self.core.bus.senders.send_plugin_event(
                                        *plugin,
                                        *client,
                                        *generation,
                                        Event::PaneOutput {
                                            pane_id: pid.get(),
                                            data: bytes.clone(),
                                            context: origin.context.clone(),
                                        },
                                    );
                                }
                            }
                        }
                        tab.handle_pty_bytes(pid, bytes)
                            .context("failed to process pty bytes")?;
                    }
                    break;
                }
            }
        }
        if let Some(vte_bytes) = vte_bytes {
            pending
                .waiting_for_pane
                .entry(PaneId::Terminal(pid))
                .or_default()
                .push(ScreenInstruction::PtyBytes(pid, vte_bytes));
        }
        Ok(())
    }
}

fn insert_new_pane(
    tab: &mut Tab,
    pid: PaneId,
    title: Option<InitialTitle>,
    run: Option<Run>,
    start_suppressed: bool,
    should_focus: bool,
    leaves_focus_alone: bool,
    placement: NewPanePlacement,
    client: Option<ClientId>,
    blocking: &mut Option<NotificationEnd>,
    agent: bool,
    gate: Option<&yinz_bus::agent_launch::LaunchGate>,
) -> Result<()> {
    if agent && !start_suppressed {
        let tiled = match placement {
            NewPanePlacement::Tiled {
                direction: None,
                borderless,
            } => Some((borderless, true)),
            NewPanePlacement::NoPreference { borderless }
                if !tab.are_floating_panes_visible()
                    && !client
                        .and_then(|id| tab.get_active_pane_id(id))
                        .is_some_and(|id| tab.pane_id_is_floating(&id)) =>
            {
                Some((borderless, false))
            },
            _ => None,
        };
        if let Some((borderless, explicit_tiling)) = tiled {
            let replace_at_limit = gate.is_none()
                && !matches!(&run, Some(Run::Command(command)) if command
                    .originating_plugin.as_ref().is_some_and(|origin| origin.context
                        .contains_key(yinz_types::data::AGENT_PANE_CONTEXT)));
            return tab
                .new_tiled_agent_pane(
                    pid,
                    title,
                    run,
                    should_focus,
                    client,
                    blocking,
                    borderless,
                    explicit_tiling,
                    replace_at_limit,
                )
                .map_err(|reason| {
                    if let Some(gate) = gate {
                        gate.revoke(reason);
                    }
                    anyhow!("agent placement rejected: {reason:?}")
                });
        }
    }
    tab.new_pane_with_focus(
        pid,
        title,
        run,
        start_suppressed,
        should_focus,
        leaves_focus_alone,
        placement,
        client,
        blocking.take(),
    )
}
