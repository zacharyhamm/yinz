//! Session-level instructions: a client attaching, the session being saved or renamed, and the
//! parts of `Reconfigure` that reach past `Screen::reconfigure`.
use yinz_runtime::errors::prelude::*;
use yinz_types::internal_ids::SessionName;
use yinz_types::internal_ids::TabNumber;

use super::thread_main::{replay_pending_pane_event, PendingEvents};
use super::Screen;
use crate::panes::PaneId;
use crate::pty::PtyInstruction;
use crate::route::NotificationEnd;
use crate::session_layout_metadata::SessionLayoutMetadata;
use crate::ClientId;
use crate::ServerInstruction;
use std::collections::HashMap;
use std::time::{Duration, Instant};
use yinz_bus::background_jobs::CheckpointBusy;
use yinz_bus::screen::InitialClientMode;
use yinz_ipc::ipc::ServerToClientMsg;
use yinz_types::data::SessionInfo;
use yinz_types::pane_size::Size;
use yinz_types::style::ThemeHue;

/// Why a session kept its name.
pub(super) struct RenameRefusal {
    pub(super) message: String,
    /// A checkpoint was still being written; nothing else stood in the way so far.
    pub(super) checkpoint_busy: bool,
}

impl Screen {
    /// Renames the session and tells every client the new name. A name another live or
    /// resurrectable session holds is refused, and so is a rename while the session cannot be
    /// saved. The refusal is reported on `completion` and shown to `client_id` if it is attached.
    pub(super) fn rename_session(
        &mut self,
        name: SessionName,
        client_id: ClientId,
        mut completion: Option<NotificationEnd>,
    ) -> Result<()> {
        if let Some(refusal) = self.rename_session_with_pty_relabel(name, true)? {
            let refusal = refusal.message;
            log::error!("{refusal}");
            if let Some(completion) = completion.as_mut() {
                completion.set_error_message(refusal.clone());
                completion.set_exit_status(1);
            }
            if self.core.active_tab_ids.contains_key(&client_id) {
                self.notify_of_refusal(&refusal);
            }
        }
        Ok(())
    }

    /// Returns why the rename was refused, if it was. The session then keeps its name.
    pub(super) fn rename_session_with_pty_relabel(
        &mut self,
        name: SessionName,
        relabel_supervisors: bool,
    ) -> Result<Option<RenameRefusal>> {
        if name == self.core.session_name {
            return Ok(None);
        }
        let context = self.core.bus.senders.context()?.clone();
        let sockets = context.paths.socket_dir();
        let ownership = self
            .core
            .bus
            .senders
            .session_ownership
            .as_ref()
            .and_then(std::sync::Weak::upgrade);
        let has_ownership = ownership.is_some();
        {
            let err_context = || "Failed to rename session".to_string();
            let old_session_name = self.core.session_name.clone();
            let epoch = self.transfer.native_epoch.clone();
            let transaction = || -> Result<()> {
                if !has_ownership
                    && (self.core.peer_sessions_cache.contains_key(&name)
                        || sockets
                            .join(&name)
                            .try_exists()
                            .context("check destination socket")?)
                {
                    return Err(anyhow!("A session by this name already exists."));
                }
                let folder = context.paths.session_info_folder(&name);
                // Only the ownership claims the name, which keeps other servers out of its folder.
                if has_ownership
                    && let Some(given_up) = &self.transfer.given_up_name
                    && given_up.name == name
                {
                    given_up.remove_leftovers(&folder)?;
                }
                if self.core.resurrectable_sessions_cache.contains_key(&name)
                    || folder
                        .try_exists()
                        .context("check destination session cache")?
                {
                    return Err(anyhow!(
                        "A resurrectable session by this name exists, cannot use this name."
                    ));
                }
                if relabel_supervisors && let Some(os_input) = &self.core.bus.os_input {
                    os_input.rename_pty_host_session(&old_session_name, &name)?;
                }
                let result = self.core.bus.senders.session_checkpoint.rename(
                    &old_session_name,
                    &name,
                    || {
                        if let Some(epoch) = &epoch {
                            epoch.revoke();
                        }
                        std::fs::rename(sockets.join(&old_session_name), sockets.join(&name))
                            .context("rename IPC socket")
                    },
                );
                if relabel_supervisors
                    && result.is_err()
                    && let Some(os_input) = &self.core.bus.os_input
                {
                    os_input
                        .rename_pty_host_session(&name, &old_session_name)
                        .context("restore session ownership after rename failed")
                        .non_fatal();
                }
                result
            };
            let renamed = match ownership {
                Some(ownership) => ownership.rename(&sockets.join(&name), transaction),
                None => transaction(),
            };
            if let Err(error) = renamed {
                if epoch.is_some_and(|epoch| !epoch.live()) {
                    self.revoke_provisional_epoch();
                }
                return Ok(Some(RenameRefusal {
                    message: format!("Failed to rename session: {error:#}"),
                    checkpoint_busy: error.is::<CheckpointBusy>(),
                }));
            }

            // update state
            self.core.bus.senders.session.set(name.clone());
            self.revoke_provisional_epoch();
            // Preserve the previous local observation for completion tracking on the first report.
            if let Some(mut local) = self
                .core
                .peer_sessions_cache
                .get(&old_session_name)
                .cloned()
            {
                local.name = name.clone();
                self.core.peer_sessions_cache.insert(name.clone(), local);
            }
            self.core.session_name = name.clone();
            self.core.default_mode_info.session_name = Some(name.clone());
            for mode_info in self.core.mode_info.values_mut() {
                mode_info.session_name = Some(name.clone());
            }
            for tab in self.core.tabs.values_mut() {
                tab.rename_session(name.clone()).with_context(err_context)?;
            }

            // report
            self.log_and_report_session_state()
                .with_context(err_context)?;

            let connected_client_ids: Vec<ClientId> =
                self.core.active_tab_ids.keys().copied().collect();
            for client_id in connected_client_ids {
                if let Some(os_input) = &mut self.core.bus.os_input {
                    let _ = os_input.send_to_client(
                        client_id,
                        ServerToClientMsg::RenamedSession { name: name.clone() },
                    );
                }
            }
        }
        Ok(None)
    }

    /// Saves the layout the session ends with, so that restoring it brings back what was open
    /// rather than what the last periodic save found.
    ///
    /// Skipped, leaving any earlier save as it is, when the panes here do not make up the
    /// session: a live update has moved them to another server, which now saves under this name,
    /// or some tabs have yet to open.
    pub(super) fn save_ending_session(&mut self, completion: NotificationEnd) -> Result<()> {
        if !self.core.session_serialization
            || self.transfer.migration.is_some()
            || self.migration_blocks_normal_work()
            || self.core.tabs.is_empty()
            || self.has_pending_tabs()
            || self
                .core
                .bus
                .senders
                .initial_tabs_pending
                .load(std::sync::atomic::Ordering::Acquire)
        {
            return Ok(());
        }
        self.send_session_save(Some(completion), true)
    }

    /// Collects the session's current shape and hands it to the pty thread to write to disk.
    pub(super) fn save_session(&mut self, completion_tx: Option<NotificationEnd>) -> Result<()> {
        self.send_session_save(completion_tx, false)
    }

    fn send_session_save(
        &mut self,
        completion_tx: Option<NotificationEnd>,
        ending: bool,
    ) -> Result<()> {
        let err_context = || "Failed to save session";
        let context = self
            .core
            .bus
            .senders
            .context()
            .with_context(err_context)?
            .clone();

        self.update_active_pane_ids();
        let pane_manifest = self.generate_and_report_pane_state()?;
        let tab_infos = self.generate_and_report_tab_state()?;

        #[cfg(not(test))]
        let (available_layouts, _layout_errors) = yinz_config::layout::list_available_layouts(
            self.core.layout_dir.clone(),
            &self.core.default_layout_name,
        );
        #[cfg(test)]
        let available_layouts = vec![];

        let creation_time = {
            let sock_path = context.paths.socket_dir().join(&self.core.session_name);
            std::fs::metadata(&sock_path)
                .ok()
                .and_then(|f| f.created().ok().or_else(|| f.modified().ok()))
                .and_then(|d| d.elapsed().ok())
                .map(|d| Duration::from_secs(d.as_secs()))
                .unwrap_or_default()
        };
        let session_info = SessionInfo {
            name: self.core.session_name.clone(),
            web_peer_instance: Some(self.core.instance_id.to_string()),
            agent_finished_at_us: self.agent_finish_times(&pane_manifest),
            host_id: Some(context.host_id.clone()),
            tabs: tab_infos,
            panes: pane_manifest,
            connected_clients: self.core.active_tab_ids.keys().len(),
            is_current_session: true,
            available_layouts,
            plugins: Default::default(),
            tab_history: self
                .core
                .tab_history
                .iter()
                .map(|(id, history)| (*id, history.clone()))
                .collect(),
            pane_history: self
                .core
                .pane_history
                .iter()
                .map(|(k, v)| (*k, v.clone()))
                .collect(),
            creation_time,
        };

        let session_layout_metadata = if self.core.session_serialization {
            self.session_save_layout_metadata(Some(self.core.default_shell.clone()))
        } else {
            // Create empty metadata if serialization is disabled
            SessionLayoutMetadata::new(self.core.default_layout.clone())
        };

        self.core
            .bus
            .senders
            .send_to_pty(PtyInstruction::SaveSessionToDisk {
                session_name: self.core.session_name.clone(),
                session_info,
                session_layout_metadata,
                ending,
                completion_tx,
            })
            .with_context(err_context)?;
        Ok(())
    }

    /// Register a client, restore its requested focus, and size its destination before replaying
    /// what was waiting for a client, reporting, and rendering. Reject a failed move or sizing
    /// through normal client removal; both follow the registration commit.
    ///
    /// The trace lines around each step feed `attach_traces_waiting_for_first_render`, which
    /// the first render after this closes.
    pub(super) fn attach_client(
        &mut self,
        client_id: ClientId,
        client_size: Size,
        tab_number_to_focus: Option<TabNumber>,
        pane_id_to_focus: Option<PaneId>,
        initial_mode: Option<InitialClientMode>,
        attach_traces_waiting_for_first_render: &mut HashMap<ClientId, Instant>,
        pending: &mut PendingEvents,
    ) -> Result<()> {
        let attach_started_at = Instant::now();
        attach_traces_waiting_for_first_render.insert(client_id, attach_started_at);
        log::info!(
            "attach trace: screen client_id={client_id} AddClient begin size={client_size:?}"
        );
        let departed = self.departed_follow_source();
        // Registering joins a tab another client may be viewing. A client only passing through it
        // on the way to the tab it named must not lay that tab out at its own size and back, so
        // its size counts from its destination.
        let passing_through = pane_id_to_focus.is_some() || tab_number_to_focus.is_some();
        // A resize can overtake this instruction and record a size for the unattached client. The
        // client sent it after the size this instruction carries, so it is the current one.
        let client_size = self
            .core
            .client_sizes
            .remove(&client_id)
            .unwrap_or(client_size);
        let size_at_registration = (!passing_through).then_some(client_size);
        // Registration and focus restoration both carry this record into plugin ModeUpdates.
        let mode_change = initial_mode.map(|initial| {
            let mode_info = self
                .core
                .mode_info
                .entry(client_id)
                .or_insert_with(|| self.core.default_mode_info.clone());
            let previous_mode = mode_info.mode;
            mode_info.mode = initial.mode;
            mode_info.update_default_mode(initial.base_mode);
            mode_info.update_keybinds(initial.keybinds);
            (previous_mode, initial.mode, initial.base_mode)
        });
        let retired_source =
            match self.register_client_transaction(client_id, departed, size_at_registration, true)
            {
                Ok(source) => source,
                Err(error) => {
                    Err::<(), _>(error)
                        .context("failed to attach client at its reported size")
                        .non_fatal();
                    attach_traces_waiting_for_first_render.remove(&client_id);
                    return Ok(());
                },
            };
        if let Some(source) = retired_source {
            pending.remove_client_plugin_output(source);
        }
        // Recorded before moving, with nothing reflowing the tab it is leaving in between:
        // navigation judges parked work at the room this client will really have. Moving and
        // sizing reject the client the same way rather than taking the session down.
        let sized = if passing_through {
            self.set_client_size(client_id, client_size)
        } else {
            Ok(())
        };
        self.core.restoring_attachment_mode = mode_change.map(|_| client_id);
        let focused = sized.and_then(|()| {
            if let Some(pane_id) = pane_id_to_focus {
                log::info!(
                    "attach trace: screen client_id={client_id} restoring pane focus {pane_id:?}"
                );
                self.focus_pane_with_id(pane_id, true, false, client_id)
            } else if let Some(tab_number_to_focus) = tab_number_to_focus {
                log::info!(
                    "attach trace: screen client_id={client_id} restoring tab focus number={tab_number_to_focus}"
                );
                self.go_to_tab(tab_number_to_focus, client_id)
            } else {
                Ok(())
            }
        });
        self.core.restoring_attachment_mode = None;
        if passing_through
            && let Err(error) = focused.and_then(|()| self.reflow_tabs_for_arrival(client_id))
        {
            Err::<(), _>(error)
                .context("placing the attaching client at its destination")
                .non_fatal();
            attach_traces_waiting_for_first_render.remove(&client_id);
            self.core
                .bus
                .senders
                .send_to_server(ServerInstruction::ClientAttachFailed(client_id))
                .context("disconnecting client after failed destination sizing")
                .non_fatal();
            return Ok(());
        }
        log::info!(
            "attach trace: screen client_id={client_id} focus restoration complete after {:?}",
            attach_started_at.elapsed()
        );
        self.show_guest_modals_for_new_client(client_id);
        let focused_pane_id = self.get_active_pane_id(&client_id);
        if let Some(focused) = focused_pane_id {
            self.report_key_passthrough_state(client_id, focused, focused);
        }
        if let Some((previous, mode, base_mode)) = mode_change {
            // Apply mode-entry effects to the destination pane, once its focus is restored.
            self.change_mode_from(mode, Some(base_mode), client_id, Some(previous))?;
        }
        // A client arriving in its base mode can inherit a scrolled viewport.
        if mode_change.is_none_or(|(_, mode, base_mode)| mode == base_mode) {
            log::info!(
                "attach trace: screen client_id={client_id} sync_scroll_mode_on_focus begin"
            );
            self.sync_scroll_mode_on_focus(client_id)?;
        }
        log::info!(
            "attach trace: screen client_id={client_id} pending events drain begin after {:?}",
            attach_started_at.elapsed()
        );
        for event in std::mem::take(&mut pending.waiting_for_client) {
            replay_pending_pane_event(self, event, pending).non_fatal();
        }
        log::info!("attach trace: screen client_id={client_id} log_and_report_session_state begin");
        self.log_and_report_session_state()?;

        log::info!(
            "attach trace: screen client_id={client_id} scheduling first render after {:?}",
            attach_started_at.elapsed()
        );
        self.render()?;
        log::info!(
            "attach trace: screen client_id={client_id} AddClient handler complete after {:?}",
            attach_started_at.elapsed()
        );
        Ok(())
    }

    /// `Reconfigure` changed `agent_double_escape`: every tab takes the new value and forgets
    /// the half-typed escapes it was counting under the old one.
    pub(super) fn set_agent_double_escape(&mut self, enabled: bool) {
        self.core.agent_double_escape = enabled;
        for tab in self.core.tabs.values_mut() {
            tab.set_agent_double_escape(enabled);
        }
    }

    /// `reconfigure` painted the static theme; put the session's effective hue back on top of
    /// it, against the possibly changed dark/light definitions.
    pub(super) fn reapply_theme_after_reconfigure(&mut self, explicit_theme_hue: Option<ThemeHue>) {
        if explicit_theme_hue != self.core.configured_explicit_theme_hue {
            self.apply_configured_explicit_theme_hue(explicit_theme_hue)
                .non_fatal();
        } else {
            self.reapply_effective_theme_mode().non_fatal();
        }
        self.resolve_default_theme_mode().non_fatal();
    }
}
