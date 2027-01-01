//! PTY output buffering and terminal input delivery.

use super::BufferedTabInstruction;
use super::Tab;
use super::TerminalEvent;
use super::MAX_PENDING_VTE_BYTES;
use super::MAX_PENDING_VTE_EVENTS;
use crate::panes::terminal_pane::{BRACKETED_PASTE_BEGIN, BRACKETED_PASTE_END};
use crate::panes::PaneId;
use crate::plugins::PluginId;
use crate::plugins::PluginInstruction;
use crate::pty::PtyInstruction;
use crate::pty::VteBytes;
use crate::pty_writer::PtyWriteInstruction;
use crate::route::NotificationEnd;
use crate::screen::GuestModalOutcome;
use crate::screen::{PaneTarget, ScreenInstruction};
use crate::ui::loading_indication::LoadingIndication;
use crate::ClientId;
use std::time::Duration;
use std::time::Instant;
use yinz_panes::pane::AdjustedInput;
use yinz_panes::resize_pty;
use yinz_runtime::errors::prelude::*;
use yinz_types::agent::theme::{DetectedAgentTheme, DETECTED_LAUNCH_PREFIX};
use yinz_types::data::Event;
use yinz_types::internal_ids::TerminalId;
use yinz_types::keys::KeyWithModifier;

/// Whether a scrolled-up pane holds back as much output as it may.
fn backlog_is_full(pending: &[TerminalEvent]) -> bool {
    let bytes = pending.iter().map(|event| match event {
        TerminalEvent::Bytes(bytes) => bytes.len(),
        TerminalEvent::Detection(_) => 0,
    });
    pending.len() >= MAX_PENDING_VTE_EVENTS || bytes.sum::<usize>() >= MAX_PENDING_VTE_BYTES
}

impl Tab {
    pub fn terminal_output_paused(&self, pane_id: PaneId) -> bool {
        matches!(pane_id, PaneId::Terminal(pid) if self.pending_vte_events.contains_key(&pid))
            || self
                .get_terminal(pane_id)
                .is_some_and(|term| term.is_scrolled())
    }

    pub fn handle_pty_bytes(&mut self, pid: TerminalId, bytes: VteBytes) -> Result<()> {
        self.handle_terminal_event(pid, TerminalEvent::Bytes(bytes))
    }

    pub fn handle_detected_agent_theme(
        &mut self,
        pid: TerminalId,
        state: Option<DetectedAgentTheme>,
    ) -> Result<()> {
        // A managed reply only fills an existing palette. It can repaint
        // visible rows even while later output waits for the bottom.
        if state
            .as_ref()
            .is_some_and(|s| !s.launch_id.starts_with(DETECTED_LAUNCH_PREFIX))
        {
            return self.apply_detected_agent_theme(pid, state);
        }
        self.handle_terminal_event(pid, TerminalEvent::Detection(state.map(Box::new)))
    }

    fn apply_detected_agent_theme(
        &mut self,
        pid: TerminalId,
        state: Option<DetectedAgentTheme>,
    ) -> Result<()> {
        if let Some(terminal) = self.get_terminal_mut(PaneId::Terminal(pid)) {
            terminal.update_detected_agent_theme(state);
            for event in terminal.drain_agent_theme_updates() {
                self.senders
                    .send_to_pty_writer(PtyWriteInstruction::RetainAgentTheme(pid, event))
                    .context("retain detected agent theme")?;
            }
        }
        Ok(())
    }

    pub(super) fn handle_terminal_event(
        &mut self,
        pid: TerminalId,
        event: TerminalEvent,
    ) -> Result<()> {
        if self.is_pending {
            self.pending_instructions
                .push(BufferedTabInstruction::TerminalEvent(pid, event));
            return Ok(());
        }
        let pane_id = PaneId::Terminal(pid);
        let terminal = self.get_terminal(pane_id);
        let scrolled = terminal.is_some_and(|term| term.is_scrolled());
        let waiting = terminal.is_some_and(|term| term.is_forward_paused());
        // Ordinary bytes can wait inside the pane for a host reply. Once
        // a detection is queued, later bytes must stay behind it here.
        let hold = match event {
            TerminalEvent::Bytes(_) => scrolled,
            TerminalEvent::Detection(_) => waiting,
        };
        if hold || self.pending_vte_events.contains_key(&pid) {
            let pending = self.pending_vte_events.entry(pid).or_default();
            pending.push(event);
            if scrolled && backlog_is_full(pending) {
                if let Some(term) = self.get_terminal_mut(pane_id) {
                    term.clear_scroll();
                }
            } else if scrolled || waiting {
                return Ok(());
            }
            return self.process_pending_vte_events(pid);
        }
        self.process_terminal_event(pid, event)
    }

    fn process_terminal_event(&mut self, pid: TerminalId, event: TerminalEvent) -> Result<()> {
        match event {
            TerminalEvent::Bytes(bytes) => self.process_pty_bytes(pid, bytes),
            TerminalEvent::Detection(state) => {
                self.apply_detected_agent_theme(pid, state.map(|s| *s))
            },
        }
    }
    pub fn remote_pane_ready(&mut self, pid: TerminalId) -> Result<()> {
        // Anything buffered for this pane is loading-screen progress the clear
        // below erases. A user who scrolled the loading pane left it marked
        // scrolled with those frames queued; replaying them later would paint the
        // loading screen over the live terminal, and leaving the scroll set would
        // keep the command's own output buffering behind it.
        self.pending_vte_events.remove(&pid);
        if let Some(term) = self.get_terminal_mut(PaneId::Terminal(pid)) {
            term.clear_scroll();
        }
        self.pids_waiting_resize.insert(pid);
        self.process_pty_bytes(pid, b"\x1b[3J\x1b[2J\x1b[H".to_vec())
    }
    pub fn handle_plugin_bytes(
        &mut self,
        pid: PluginId,
        client_id: ClientId,
        bytes: VteBytes,
    ) -> Result<()> {
        let client_size = self
            .get_pane_with_id(PaneId::Plugin(pid))
            .and_then(|pane| pane.client_grid_size(client_id));
        self.handle_plugin_frame(pid, client_id, bytes, None, client_size)
            .map(|_| ())
    }

    /// Draw a frame that the plugin laid out for `client_size`, the client's own size, or for
    /// the pane's with `None`. A frame for another client size is stale and is not drawn. The
    /// host is told the current size again then: if it knows that size the right frame is on its
    /// way, and otherwise it draws one. Returns whether the frame was drawn and shows anything.
    pub fn handle_plugin_frame(
        &mut self,
        pid: PluginId,
        client_id: ClientId,
        bytes: VteBytes,
        ribbon_arrows: Option<bool>,
        client_size: Option<(usize, usize)>,
    ) -> Result<bool> {
        let Some(pane) = self.get_pane_with_id(PaneId::Plugin(pid)) else {
            return Ok(false);
        };
        let wanted = pane.client_grid_size(client_id);
        if wanted != client_size {
            self.send_client_size(pid, client_id, wanted);
            return Ok(false);
        }
        let shown = !bytes.is_empty();
        if let Some(control) = self
            .get_pane_with_id_mut(PaneId::Plugin(pid))
            .and_then(|pane| pane.plugin_control_mut())
        {
            let mut loading = LoadingIndication::default();
            loading.ended = true;
            control.update_loading_indication(loading);
            control.end_client_loading_indication(client_id);
            control.handle_plugin_frame(client_id, bytes, ribbon_arrows);
        }
        Ok(shown)
    }
    pub fn process_pending_vte_events(&mut self, pid: TerminalId) -> Result<()> {
        if let Some(vte_events) = self.pending_vte_events.remove(&pid) {
            let mut events = vte_events.into_iter();
            while let Some(event) = events.next() {
                // A query can stop a read midway. The pane must finish
                // that read before the next foreground observation.
                if matches!(event, TerminalEvent::Detection(_))
                    && self
                        .get_terminal(PaneId::Terminal(pid))
                        .is_some_and(|t| t.is_forward_paused())
                {
                    self.pending_vte_events
                        .insert(pid, std::iter::once(event).chain(events).collect());
                    break;
                }
                self.process_terminal_event(pid, event)
                    .context("failed to process pending vte events")?;
            }
        }
        Ok(())
    }
    /// Feed output queued while a pane was scrolled into its grid, if the pane is back at the
    /// bottom. Anything that can move a terminal's viewport down calls this afterwards. While the
    /// pane is still scrolled its output stays queued: parsed then, it would be drawn into the
    /// rows the user is reading.
    pub(super) fn feed_queue_at_bottom(&mut self, pane_id: PaneId) -> Result<()> {
        if let PaneId::Terminal(pid) = pane_id
            && self.pending_vte_events.contains_key(&pid)
            && self
                .get_terminal(pane_id)
                .is_some_and(|term| !term.is_scrolled())
        {
            self.process_pending_vte_events(pid)
                .with_context(|| format!("failed to feed queued output of pane {pid}"))?;
        }
        Ok(())
    }
    /// Feed the output queued for every pane that is back at the bottom. A pane that grew can be
    /// there without an action that scrolls: all of its text fits now.
    pub(super) fn feed_queues_at_bottom(&mut self) {
        let queued: Vec<_> = self.pending_vte_events.keys().copied().collect();
        for pid in queued {
            self.feed_queue_at_bottom(PaneId::Terminal(pid)).non_fatal();
        }
    }
    /// Feed output queued while a pane was scrolled into its grid, scrolling the pane to the
    /// bottom first, as an overflow of the queue would. A pane leaves the tab through here so
    /// its output goes with it: the queue is keyed by this tab and cannot follow the pane.
    /// An entry whose pane is already gone is dropped.
    pub(super) fn flush_pending_vte_events(&mut self, pid: TerminalId) -> Result<()> {
        if !self.pending_vte_events.contains_key(&pid) {
            return Ok(());
        }
        if let Some(term) = self.get_terminal_mut(PaneId::Terminal(pid)) {
            term.clear_scroll();
        }
        self.process_pending_vte_events(pid)
            .with_context(|| format!("failed to flush queued output of pane {pid}"))
    }
    /// Drop what this tab kept for a pane that is no longer in it: any client's drag that
    /// started there, and a terminal's output queue and pending resize. A pane that is still
    /// here keeps them all.
    pub(super) fn forget_departed_pane(&mut self, id: PaneId) {
        if self.has_pane_with_pid(&id) {
            return;
        }
        self.selecting_with_mouse_in_pane
            .retain(|_, pane_id| *pane_id != id);
        self.pending_command_respawns.remove(&id);
        if let PaneId::Terminal(pid) = id {
            self.pending_vte_events.remove(&pid);
            self.pids_waiting_resize.remove(&pid);
        }
    }
    /// Deliver a forwarded host reply (or cache-fallback synthesis,
    /// or a locally-answered query payload) to a pane that is currently
    /// forward-paused. The reply bytes are written to the pane's PTY
    /// first (so the app reads them on its stdin in the same stream
    /// position the original query occupied), then the pause flag is
    /// cleared and any PTY bytes that arrived while the pane was
    /// paused are re-fed through vte. The re-feed itself may produce
    /// another forward and re-arm the pause; the cycle bounds at the
    /// buffered byte count.
    pub fn resume_pane_after_forward(
        &mut self,
        pid: TerminalId,
        reply_bytes: Vec<u8>,
    ) -> Result<()> {
        let err_context = || format!("failed to resume pane {pid} after forward");
        // Forwarded replies can teach a color without producing any buffered
        // output. Retain that observation before letting the app use the reply.
        let updates = self
            .get_terminal_mut(PaneId::Terminal(pid))
            .map(|terminal| terminal.drain_agent_theme_updates())
            .unwrap_or_default();
        for event in updates {
            self.senders
                .send_to_pty_writer(PtyWriteInstruction::RetainAgentTheme(pid, event))
                .context("send learned agent palette to supervisor")
                .non_fatal();
        }
        // Write the reply first so the app sees it on stdin before
        // any subsequent (sync or async) reply that follows in the
        // buffered byte stream.
        if !reply_bytes.is_empty() {
            self.write_to_pane_id_without_preprocessing(reply_bytes, PaneId::Terminal(pid))
                .with_context(err_context)?;
        }
        // Clear the pause and pull out any bytes that were buffered
        // while it waited for the host reply.
        let Some(terminal_output) = self.get_terminal_mut(PaneId::Terminal(pid)) else {
            // Pane closed between forward dispatch and reply arrival.
            return Ok(());
        };
        terminal_output.clear_forward_pause();
        let buffered = terminal_output.drain_pending_pty_input();
        let pane_is_scrolled = terminal_output.is_scrolled();
        if !buffered.is_empty() && pane_is_scrolled {
            // The user scrolled the pane while it waited, so these bytes wait for the bottom as
            // well, ahead of those that arrived since.
            self.pending_vte_events
                .entry(pid)
                .or_default()
                .insert(0, TerminalEvent::Bytes(buffered));
        } else if !buffered.is_empty() {
            self.process_pty_bytes(pid, buffered)
                .with_context(err_context)?;
        }
        if !pane_is_scrolled {
            self.process_pending_vte_events(pid)
                .with_context(err_context)?;
        }
        Ok(())
    }
    fn process_pty_bytes(&mut self, pid: TerminalId, bytes: VteBytes) -> Result<()> {
        let err_context = || format!("failed to process pty bytes from pid {pid}");

        // Spelled out rather than `get_pane_with_id_mut`: the pane borrow has to live alongside
        // `self.senders` and `self.character_cell_size` for `resize_pty!` below
        if let Some(terminal_output) = self
            .tiled_panes
            .get_pane_mut(PaneId::Terminal(pid))
            .or_else(|| self.floating_panes.get_pane_mut(PaneId::Terminal(pid)))
            .or_else(|| self.overlay_panes.get_pane_mut(PaneId::Terminal(pid)))
            .or_else(|| {
                self.suppressed_panes
                    .get_mut(&PaneId::Terminal(pid))
                    .map(|s_p| &mut s_p.pane)
            })
        {
            if self.pids_waiting_resize.remove(&pid) {
                resize_pty!(terminal_output, self.senders, self.character_cell_size)
                    .with_context(err_context)?;
            }
            let Some(terminal_output) = terminal_output.terminal_mut() else {
                return Ok(());
            };
            let previous_status = terminal_output.program_status_revision();
            terminal_output.handle_pty_bytes(bytes);
            // All delivery paths, including scrollback and forwarded-query replay,
            // parse here. Arrival at the screen can precede parsing by any amount.
            if terminal_output.program_status_revision() != previous_status {
                self.senders
                    .send_to_screen(ScreenInstruction::RequestStateUpdateForPlugins)
                    .context("publish parsed program status")?;
            }
            let report_owed = terminal_output.in_band_resize().is_report_owed();
            let messages_to_pty = terminal_output.drain_messages_to_pty();
            let agent_theme_updates = terminal_output.drain_agent_theme_updates();
            let forwarded_queries = terminal_output.drain_forwarded_queries();
            // If at least one forward was produced, the pane stopped
            // processing its `pending_pty_input` queue at the byte
            // that produced the forward. Arm the pause so subsequent
            // PTY bytes accumulate in the same queue rather than
            // being processed; they will be drained in stream order
            // when the host reply (or cache-fallback synthesis, or
            // 500 ms timeout) lands via `resume_pane_after_forward`.
            // Pause arming is independent of which forward bears the
            // reply: resume is keyed by pane_id, not by token, so a
            // single flag suffices for any number of queued forwards.
            if !forwarded_queries.is_empty() {
                terminal_output.arm_forward_pause();
            }
            let nested_session_messages = terminal_output.drain_nested_session_messages();
            let clipboard_updates = terminal_output.drain_clipboard_updates();
            let desktop_notifications = terminal_output.drain_desktop_notifications();
            let osc7_cwd = terminal_output.drain_osc7_cwd();
            let screen_replaced = terminal_output.take_screen_replaced();
            let image_updated = terminal_output.take_image_update();
            for event in agent_theme_updates {
                self.senders
                    .send_to_pty_writer(PtyWriteInstruction::RetainAgentTheme(pid, event))
                    .context("send learned agent palette to supervisor")
                    .non_fatal();
            }
            // Ahead of the replies: a program may end its probing with a query that every terminal
            // answers.
            if report_owed && let Some(pane) = self.get_pane_with_id(PaneId::Terminal(pid)) {
                pane.report_pty_size(
                    pane.pty_size(*self.character_cell_size.borrow()),
                    &self.senders,
                )
                .with_context(err_context)?;
            }
            for message in messages_to_pty {
                self.write_to_pane_id_without_preprocessing(message, PaneId::Terminal(pid))
                    .with_context(err_context)?;
            }
            for query in forwarded_queries {
                let _ = self
                    .senders
                    .send_to_screen(ScreenInstruction::ForwardHostQuery {
                        pane_id: PaneId::Terminal(pid),
                        query,
                    });
            }
            for message in nested_session_messages {
                let _ =
                    self.senders
                        .send_to_screen(ScreenInstruction::NestedSessionMessageFromPane {
                            pane_id: PaneId::Terminal(pid),
                            message,
                        });
            }
            for string in clipboard_updates {
                self.write_selection_to_clipboard(&string)
                    .with_context(err_context)?;
            }
            if !desktop_notifications.is_empty() {
                // The screen knows which protocol each client's host speaks.
                self.senders
                    .send_to_screen(ScreenInstruction::ForwardDesktopNotifications {
                        pane_id: pid,
                        notifications: desktop_notifications,
                    })
                    .with_context(err_context)?;
            }
            if let Some(path) = osc7_cwd {
                let _ = self
                    .senders
                    .send_to_pty(PtyInstruction::NotifyCwdFromOsc7(pid, path));
            }
            if (screen_replaced || image_updated)
                && !self.has_no_connected_clients()
                && self
                    .kitty_visible_pane_ids()
                    .contains(&PaneId::Terminal(pid))
            {
                if screen_replaced {
                    self.senders.render_pacing.redraw_started();
                } else {
                    self.senders
                        .render_pacing
                        .image_updated(Instant::now().into());
                }
            }
        }
        Ok(())
    }

    pub fn write_to_terminals_on_current_tab(
        &mut self,
        key_with_modifier: &Option<KeyWithModifier>,
        raw_input_bytes: Vec<u8>,
        raw_input_bytes_are_kitty: bool,
        client_id: ClientId,
    ) -> Result<bool> {
        // returns true if a UI update should be triggered (eg. when closing a command pane with
        // ctrl-c)
        let mut should_trigger_ui_change = false;
        for pane_id in self.sync_input_pane_ids() {
            let ui_change_triggered = self
                .write_to_pane_id(
                    key_with_modifier,
                    raw_input_bytes.clone(),
                    raw_input_bytes_are_kitty,
                    pane_id,
                    Some(client_id),
                    None,
                )
                .context("failed to write to terminals on current tab")?;
            if ui_change_triggered {
                should_trigger_ui_change = true;
            }
        }
        Ok(should_trigger_ui_change)
    }

    fn sync_input_pane_ids(&self) -> Vec<PaneId> {
        let mut pane_ids = self.get_static_and_floating_pane_ids();
        pane_ids.extend(
            self.stack_list_of_member
                .keys()
                .filter(|member| self.pane_is_hidden_stack_list_member(member))
                .copied(),
        );
        pane_ids
    }

    /// Whether input this client just typed left something to draw. A terminal usually only
    /// passes keys on, and what it draws comes back as output with its own render.
    pub fn typed_input_needs_render(&self, client_id: ClientId) -> bool {
        let needs_render = |pane_id: PaneId| {
            matches!(pane_id, PaneId::Plugin(_))
                || self
                    .get_pane_with_id(pane_id)
                    .is_none_or(|pane| pane.should_render())
        };
        if self.is_sync_panes_active() {
            // Only panes on screen count. Nothing draws the others, so their flags stay set.
            self.kitty_visible_pane_ids().into_iter().any(needs_render)
        } else {
            self.get_active_pane_id(client_id).is_none_or(needs_render)
        }
    }

    pub fn write_to_active_terminal(
        &mut self,
        key_with_modifier: &Option<KeyWithModifier>,
        raw_input_bytes: Vec<u8>,
        raw_input_bytes_are_kitty: bool,
        client_id: ClientId,
        completion: Option<NotificationEnd>,
    ) -> Result<bool> {
        // returns true if a UI update should be triggered (eg. if a command pane
        // was closed with ctrl-c)
        let err_context = || {
            format!(
                "failed to write to active terminal for client {client_id} - msg: {raw_input_bytes:?}"
            )
        };

        self.clear_search(client_id);
        let help_text_was_visible = self.mouse_help_text_visible.drain().any(|(_, shown)| shown);
        let pane_id = self
            .get_active_pane_id(client_id)
            .ok_or_else(|| anyhow!("failed to find active pane id for client {client_id}"))
            .with_context(err_context)?;
        if help_text_was_visible && let Some(pane) = self.get_pane_with_id_mut(pane_id) {
            // The help text is part of the frames.
            pane.set_should_render(true);
        }
        // Can't use 'err_context' here since it borrows 'raw_input_bytes'
        self.write_to_pane_id(
            key_with_modifier,
            raw_input_bytes,
            raw_input_bytes_are_kitty,
            pane_id,
            Some(client_id),
            completion,
        )
        .with_context(|| format!("failed to write to active terminal for client {client_id}"))
    }

    pub fn paste_to_pane_id(
        &mut self,
        bytes: Vec<u8>,
        pane_id: PaneId,
        client_id: Option<ClientId>,
        completion: Option<NotificationEnd>,
    ) -> Result<bool> {
        self.write_pane_input(
            &None,
            [
                BRACKETED_PASTE_BEGIN.to_vec(),
                bytes,
                BRACKETED_PASTE_END.to_vec(),
            ],
            false,
            pane_id,
            client_id,
            completion,
            true,
        )
    }

    /// Deliver a typed command token and pasted arguments as one acknowledged PTY write.
    /// Preprocess the paste markers separately so terminal modes keep their usual behavior.
    pub fn write_agent_command_to_pane_id(
        &mut self,
        pane_id: PaneId,
        token: Vec<u8>,
        arguments: Vec<u8>,
        completion: Option<NotificationEnd>,
    ) -> Result<bool> {
        let chunks = if arguments.is_empty() {
            vec![token]
        } else {
            vec![
                token,
                BRACKETED_PASTE_BEGIN.to_vec(),
                arguments,
                BRACKETED_PASTE_END.to_vec(),
            ]
        };
        self.write_pane_input(&None, chunks, false, pane_id, None, completion, true)
    }

    pub fn paste_from_client(
        &mut self,
        bytes: Vec<u8>,
        client_id: ClientId,
        completion: Option<NotificationEnd>,
    ) -> Result<bool> {
        let pane_ids = if self.is_sync_panes_active() {
            self.sync_input_pane_ids()
        } else {
            self.clear_search(client_id);
            self.mouse_help_text_visible.clear();
            vec![self
                .get_active_pane_id(client_id)
                .ok_or_else(|| anyhow!("no active pane for client {client_id}"))?]
        };
        let mut completions = completion
            .map(|completion| completion.split_for_input(pane_ids.len()))
            .unwrap_or_default()
            .into_iter();
        let mut state_changed = false;
        for pane_id in pane_ids {
            state_changed |= self
                .paste_to_pane_id(bytes.clone(), pane_id, Some(client_id), completions.next())
                .context("failed to paste client input")?;
        }
        Ok(state_changed)
    }

    pub fn paste_to_active_terminal(
        &mut self,
        bytes: Vec<u8>,
        client_id: ClientId,
        completion: Option<NotificationEnd>,
    ) -> Result<()> {
        let err_context = || format!("failed to paste to active terminal for client {client_id}");
        let active_pane_id = self
            .get_active_pane_id(client_id)
            .ok_or_else(|| anyhow!("no active pane for client {client_id}"))
            .with_context(err_context)?;
        if self.pane_tabs_input(active_pane_id, &None, Some(client_id))? {
            return Ok(());
        }
        // Attribute the paste so a plugin pane buffers it per client, as the targeted path does.
        self.paste_to_pane_id(bytes, active_pane_id, Some(client_id), completion)
            .map(|_| ())
    }

    /// Changes only for input delivered to the terminal, not terminal query replies.
    pub fn agent_input_revision(&self, pane_id: PaneId) -> u64 {
        self.get_terminal(pane_id)
            .map(|terminal| terminal.agent_input_revision())
            .unwrap_or(0)
    }

    /// When the input counted by [`Tab::agent_input_revision`] last arrived.
    pub fn agent_input_at(&self, pane_id: PaneId) -> Option<Instant> {
        self.get_terminal(pane_id)
            .and_then(|pane| pane.agent_input_at())
    }

    pub fn write_key_to_pane_id(
        &mut self,
        pane_id: PaneId,
        key: KeyWithModifier,
        completion_tx: Option<NotificationEnd>,
    ) -> Result<()> {
        let (bytes, is_kitty) = yinz_key_codec::keys::serialize_non_kitty(&key)
            .map(|bytes| (bytes, false))
            .or_else(|| yinz_key_codec::keys::serialize_kitty(&key).map(|bytes| (bytes, true)))
            .context("key has no terminal encoding")?;
        let changed = self.write_to_pane_id(
            &Some(key),
            bytes.into_bytes(),
            is_kitty,
            pane_id,
            None,
            completion_tx,
        )?;
        if changed {
            self.senders
                .send_to_screen(ScreenInstruction::RequestStateUpdateForPlugins)
                .context("publish program status after key input")?;
        }
        Ok(())
    }

    pub fn write_to_pane_id(
        &mut self,
        key_with_modifier: &Option<KeyWithModifier>,
        raw_input_bytes: Vec<u8>,
        raw_input_bytes_are_kitty: bool,
        pane_id: PaneId,
        client_id: Option<ClientId>,
        completion_tx: Option<NotificationEnd>,
    ) -> Result<bool> {
        self.write_pane_input(
            key_with_modifier,
            [raw_input_bytes],
            raw_input_bytes_are_kitty,
            pane_id,
            client_id,
            completion_tx,
            true,
        )
    }

    pub(super) fn write_mouse_to_pane_id(
        &mut self,
        bytes: Vec<u8>,
        pane_id: PaneId,
        client_id: Option<ClientId>,
    ) -> Result<bool> {
        self.write_pane_input(&None, [bytes], false, pane_id, client_id, None, false)
    }

    fn write_pane_input(
        &mut self,
        key_with_modifier: &Option<KeyWithModifier>,
        input_chunks: impl IntoIterator<Item = Vec<u8>>,
        raw_input_bytes_are_kitty: bool,
        pane_id: PaneId,
        client_id: Option<ClientId>,
        mut completion_tx: Option<NotificationEnd>,
        count_input: bool,
    ) -> Result<bool> {
        // returns true if we need to update the UI (eg. when a command pane is closed with ctrl-c)
        if self.pane_tabs_input(pane_id, key_with_modifier, client_id)? {
            return Ok(true);
        }
        // Only client input may wait on the plugin executor: synchronous plugin writes
        // would otherwise wait for a barrier queued behind their own running event.
        let wait_for_plugin_input = completion_tx
            .as_ref()
            .is_some_and(NotificationEnd::requires_input_barrier);
        let err_context = || format!("failed to write to pane with id {pane_id:?}");

        let mut should_update_ui = false;
        let is_sync_panes_active = self.is_sync_panes_active();

        // Spelled out rather than `get_pane_with_id_mut`: the pane borrow spans the
        // `pending_agent_escapes` bookkeeping and the sends below
        let active_pane = self
            .floating_panes
            .get_mut(&pane_id)
            .or_else(|| self.overlay_panes.get_mut(&pane_id))
            .or_else(|| self.tiled_panes.get_pane_mut(pane_id))
            .or_else(|| self.suppressed_panes.get_mut(&pane_id).map(|p| &mut p.pane))
            .ok_or_else(|| anyhow!(format!("failed to find pane with id {pane_id:?}")))
            .with_context(err_context)?;

        // We always write for non-synced terminals.
        // However if the terminal is part of a tab-sync, we need to
        // check if the terminal should receive input or not (depending on its
        // 'exclude_from_sync' configuration).
        let should_not_write_to_terminal = is_sync_panes_active && active_pane.exclude_from_sync();

        if should_not_write_to_terminal {
            return Ok(should_update_ui);
        }

        if self.agent_double_escape
            && let Some(terminal) = active_pane.terminal()
            && let (Some(client_id), Some(key)) = (client_id, key_with_modifier)
        {
            let target = (client_id, pane_id);
            if terminal.agent_info().is_some()
                && !terminal.is_held()
                && !terminal.is_suspended()
                && terminal.guest_modal_selection(client_id).is_none()
                && key.bare_key == yinz_types::keys::BareKey::Esc
                && key.has_no_modifiers()
            {
                let now = Instant::now();
                if !self
                    .pending_agent_escapes
                    .remove(&target)
                    .is_some_and(|first| now.duration_since(first) < Duration::from_secs(1))
                {
                    self.pending_agent_escapes.insert(target, now);
                    return Ok(true);
                }
                should_update_ui = true;
            } else {
                should_update_ui |= self.pending_agent_escapes.remove(&target).is_some();
            }
        }

        // Preprocess paste markers separately, but keep their bytes and completion in one write.
        let mut terminal_input: Option<Vec<u8>> = None;
        for raw_input_bytes in input_chunks {
            match pane_id {
                PaneId::Terminal(active_terminal_id) => {
                    match active_pane
                        .terminal_mut()
                        .context("missing terminal input target")?
                        .adjust_input_to_terminal(
                            key_with_modifier,
                            raw_input_bytes,
                            raw_input_bytes_are_kitty,
                            client_id,
                        ) {
                        Some(AdjustedInput::WriteBytesToTerminal(adjusted_input)) => {
                            if let Some(input) = &mut terminal_input {
                                input.extend(adjusted_input);
                            } else {
                                terminal_input = Some(adjusted_input);
                            }
                        },
                        Some(AdjustedInput::UnencodableKey(key)) => {
                            // A targeted send-keys waits for each key before sending the next.
                            if client_id.is_none()
                                && let Some(completion) = completion_tx.as_mut()
                            {
                                completion.set_exit_status(1);
                                completion.set_error_message(format!(
                                    "Cannot encode {key} for {pane_id} in legacy keyboard mode"
                                ));
                            }
                        },
                        Some(AdjustedInput::ReRunCommandInThisPane) => {
                            // Through the screen, which re-runs it with
                            // `rerun_terminal_pane_with_id` and reads the agent record around the
                            // restart. The screen's channel is unbounded, so a tab may send to it
                            // from the screen thread.
                            self.senders
                                .send_to_screen(ScreenInstruction::RerunCommandPane(
                                    active_terminal_id,
                                    completion_tx.take(),
                                ))
                                .with_context(err_context)?;
                            should_update_ui = true;
                        },
                        Some(AdjustedInput::ResumeSuspendedProcessInThisPane) => {
                            self.senders
                                .send_to_pty(PtyInstruction::ResumeSuspendedPane(PaneId::Terminal(
                                    active_terminal_id,
                                )))
                                .with_context(err_context)?;
                        },
                        Some(AdjustedInput::CloseThisPane) => {
                            self.senders
                                .send_to_screen(ScreenInstruction::CloseFocus {
                                    target: PaneTarget::Pane(PaneId::Terminal(active_terminal_id)),
                                    completion: completion_tx.take(),
                                })
                                .with_context(err_context)?;
                            should_update_ui = true;
                        },
                        Some(AdjustedInput::DropToShellInThisPane { working_dir }) => {
                            self.pids_waiting_resize.insert(active_terminal_id);
                            // Queued by the command whose screen this erased.
                            self.pending_vte_events.remove(&active_terminal_id);
                            self.senders
                                .send_to_pty(PtyInstruction::DropToShellInPane {
                                    pane_id: PaneId::Terminal(active_terminal_id),
                                    shell: self.default_shell.clone(),
                                    working_dir,
                                    completion_tx: completion_tx.take(),
                                })
                                .with_context(err_context)?;
                            should_update_ui = true;
                        },
                        Some(AdjustedInput::GuestModalSelectionChanged) => {
                            should_update_ui = true;
                        },
                        Some(AdjustedInput::GuestModalZoom) => {
                            if let Some(client_id) = client_id {
                                let _ = self.senders.send_to_screen(
                                    ScreenInstruction::GuestModalChoice {
                                        client_id,
                                        pane_id: PaneId::Terminal(active_terminal_id),
                                        outcome: GuestModalOutcome::Zoom,
                                    },
                                );
                            }
                        },
                        Some(AdjustedInput::GuestModalDescend) => {
                            if let Some(client_id) = client_id {
                                let _ = self.senders.send_to_screen(
                                    ScreenInstruction::GuestModalChoice {
                                        client_id,
                                        pane_id: PaneId::Terminal(active_terminal_id),
                                        outcome: GuestModalOutcome::Descend,
                                    },
                                );
                            }
                        },
                        Some(_) => {},
                        None => {},
                    }
                },
                PaneId::Plugin(pid) => match active_pane
                    .plugin_control_mut()
                    .context("missing plugin input target")?
                    .adjust_input_to_plugin(key_with_modifier, raw_input_bytes, client_id)
                {
                    Some(AdjustedInput::WriteKeyToPlugin(key_with_modifier)) => {
                        self.senders
                            .send_to_plugin(PluginInstruction::Update(vec![(
                                Some(pid),
                                client_id,
                                Event::Key(key_with_modifier),
                            )]))
                            .with_context(err_context)?;
                        if wait_for_plugin_input
                            && active_pane.pane_tabs().is_some()
                            && let Some(completion) = completion_tx.take()
                        {
                            self.senders
                                .send_to_plugin(PluginInstruction::InputBarrier(pid, completion))
                                .with_context(err_context)?;
                        }
                    },
                    Some(AdjustedInput::WriteBytesToTerminal(adjusted_input)) => {
                        let mut plugin_updates = vec![];
                        for key in yinz_key_codec::keys::parse_keys(&adjusted_input) {
                            plugin_updates.push((Some(pid), client_id, Event::Key(key)));
                        }
                        self.senders
                            .send_to_plugin(PluginInstruction::Update(plugin_updates))
                            .with_context(err_context)?;
                        if wait_for_plugin_input
                            && active_pane.pane_tabs().is_some()
                            && let Some(completion) = completion_tx.take()
                        {
                            self.senders
                                .send_to_plugin(PluginInstruction::InputBarrier(pid, completion))
                                .with_context(err_context)?;
                        }
                    },
                    Some(_) => {},
                    None => {},
                },
            }
        }
        if let (PaneId::Terminal(terminal_id), Some(input)) = (pane_id, terminal_input) {
            let record_input = count_input && !input.is_empty();
            self.senders
                .send_to_pty_writer(PtyWriteInstruction::Write(
                    input,
                    terminal_id,
                    completion_tx,
                ))
                .with_context(err_context)?;
            if record_input {
                should_update_ui |= active_pane.terminal_mut().is_some_and(|term| {
                    term.record_agent_input(key_with_modifier.as_ref().is_some_and(|key| {
                        key.is_key_without_modifier(yinz_types::keys::BareKey::Enter)
                    }))
                });
            }
        }
        Ok(should_update_ui)
    }
    pub fn write_to_pane_id_without_preprocessing(
        &mut self,
        raw_input_bytes: Vec<u8>,
        pane_id: PaneId,
    ) -> Result<bool> {
        // returns true if we need to update the UI (eg. when a command pane is closed with ctrl-c)
        let err_context = || format!("failed to write to pane with id {pane_id:?}");

        let mut should_update_ui = false;

        match pane_id {
            PaneId::Terminal(active_terminal_id) => {
                self.senders
                    .send_to_pty_writer(PtyWriteInstruction::Write(
                        raw_input_bytes,
                        active_terminal_id,
                        None,
                    ))
                    .with_context(err_context)?;
                should_update_ui = true;
            },
            PaneId::Plugin(_pid) => {
                log::error!("Unsupported plugin action");
            },
        }
        Ok(should_update_ui)
    }
}
