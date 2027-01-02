//! Text selection, search, mouse targeting, and clipboard delivery.

use super::clipboard::ClipboardProvider;
use super::mouse_handler::{MouseButton, MouseEffect, MouseHandler};
use super::Tab;
use crate::background_jobs::BackgroundJob;
use crate::output::Output;
use crate::panes::PaneId;
use crate::plugins::PluginInstruction;
use crate::ClientId;
use crate::ServerInstruction;
use std::collections::{HashMap, HashSet};
use std::str;
use yinz_panes::pane::Pane;
use yinz_runtime::errors::prelude::*;
use yinz_types::data::Event;
use yinz_types::geometry::Direction;
use yinz_types::internal_ids::TerminalId;
use yinz_types::mouse::{MouseEvent, MouseEventType};
use yinz_types::pane_size::Viewport;
use yinz_types::pointer::PointerOffset;
use yinz_types::position::Position;

impl Tab {
    pub fn start_text_selection(&mut self, client_id: ClientId) {
        let Some(active_pane) = self.get_active_pane_or_floating_pane_mut(client_id) else {
            return;
        };
        let pane_id = active_pane.pid();
        active_pane.start_text_selection(client_id);
        self.keyboard_text_selection.insert(client_id, pane_id);
    }

    /// The pane a keyboard text selection is live on: the one it was started on, which is not
    /// necessarily the focused one any more.
    fn text_selection_pane_mut(&mut self, client_id: ClientId) -> Option<&mut Box<dyn Pane>> {
        match self.keyboard_text_selection.get(&client_id).copied() {
            Some(pane_id) => self.get_pane_with_id_mut(pane_id),
            None => self.get_active_pane_or_floating_pane_mut(client_id),
        }
    }

    pub fn move_text_selection(&mut self, direction: Direction, client_id: ClientId) {
        if let Some(pane) = self.text_selection_pane_mut(client_id) {
            let pane_id = pane.pid();
            pane.move_text_selection(direction, client_id);
            self.feed_queue_at_bottom(pane_id).non_fatal();
        }
    }

    pub fn swap_text_selection_ends(&mut self, client_id: ClientId) {
        if let Some(pane) = self.text_selection_pane_mut(client_id) {
            pane.swap_text_selection_ends(client_id);
        }
    }

    pub fn remember_copied_text_selection(&mut self, client_id: ClientId) {
        if let Some(pane) = self.text_selection_pane_mut(client_id) {
            pane.remember_copied_text_selection(client_id);
        }
    }

    pub fn finish_text_selection(&mut self, client_id: ClientId) {
        let Some(pane_id) = self.keyboard_text_selection.remove(&client_id) else {
            return;
        };
        if let Some(pane) = self.get_pane_with_id_mut(pane_id) {
            pane.finish_text_selection(client_id);
        }
    }

    /// Copies the last completed command's output and schedules the end of its flash.
    pub fn copy_last_command_output(&mut self, client_id: ClientId) -> Result<()> {
        let err_context = || format!("failed to copy last command output for client {client_id}");
        let Some(active_pane) = self.get_active_pane_or_floating_pane_mut(client_id) else {
            return Ok(());
        };
        let pane_id = active_pane.pid();
        let Some(output) = active_pane
            .terminal_mut()
            .and_then(|term| term.copy_last_command_output())
        else {
            return Ok(());
        };
        self.copy_text_to_clipboard(&output)
            .with_context(err_context)?;
        self.senders
            .send_to_background_jobs(BackgroundJob::ClearCommandOutputFlash { pane_id })
            .with_context(err_context)?;
        Ok(())
    }

    pub fn clear_command_output_flash(&mut self, pane_id: PaneId) {
        if let Some(term) = self.get_terminal_mut(pane_id) {
            term.clear_command_output_flash();
        }
    }

    pub fn scroll_active_terminal_to_top(&mut self, client_id: ClientId) -> Result<()> {
        match self.get_active_pane_id(client_id) {
            Some(pane_id) => self.scroll_to_top_by_pane_id(pane_id),
            None => Ok(()),
        }
    }

    pub fn scroll_terminal_to_top(&mut self, terminal_pane_id: TerminalId) {
        self.scroll_to_top_by_pane_id(PaneId::Terminal(terminal_pane_id))
            .non_fatal();
    }

    /// Handler for `ScreenInstruction::ClearScroll`. Returns whether anything was
    /// scrolled, so the caller can skip a render when nothing changed.
    pub fn clear_active_terminal_scroll(&mut self, client_id: ClientId) -> Result<bool> {
        match self.get_active_pane_id(client_id) {
            Some(pane_id) => self.clear_terminal_scroll(pane_id),
            None => Ok(false),
        }
    }

    /// Queued output is fed only once the viewport is back at the bottom. One reset moves a
    /// bounded number of rows, so deeply wrapped history can need more than one call; parsing
    /// the queue before then would draw into the scrolled viewport and consume it.
    pub fn clear_terminal_scroll(&mut self, pane_id: PaneId) -> Result<bool> {
        let err_context = || format!("failed to clear scroll in pane {pane_id}");

        let Some(terminal) = self.get_terminal_mut(pane_id) else {
            return Ok(false);
        };
        let was_scrolled = terminal.is_scrolled();
        terminal.clear_scroll();
        if !terminal.is_scrolled()
            && let PaneId::Terminal(pid) = pane_id
        {
            self.process_pending_vte_events(pid)
                .with_context(err_context)?;
        }
        Ok(was_scrolled)
    }

    pub fn handle_scrollwheel_up(
        &mut self,
        point: &Position,
        lines: usize,
        client_id: ClientId,
    ) -> Result<MouseEffect> {
        MouseHandler::handle_scrollwheel_up(self, point, (lines, 1), client_id, None, None)
    }

    pub fn handle_scrollwheel_down(
        &mut self,
        point: &Position,
        lines: usize,
        client_id: ClientId,
    ) -> Result<MouseEffect> {
        MouseHandler::handle_scrollwheel_down(self, point, (lines, 1), client_id, None, None)
    }

    pub(super) fn get_pane_id_at(
        &mut self,
        point: &Position,
        search_selectable: bool,
    ) -> Result<Option<PaneId>> {
        let err_context = || format!("failed to get id of pane at position {point:?}");

        if self.tiled_panes.fullscreen_is_active() {
            if !Viewport::from(self.get_display_area()).contains(point) {
                return Ok(None);
            }
            if self.tiled_panes.fullscreen_covers_ui() || self.get_viewport().contains(point) {
                return Ok(self.tiled_panes.fullscreen_pane_id());
            }
        }
        let (stacked_pane_ids_under_flexible_pane, _stacked_pane_ids_over_flexible_pane) = {
            self.tiled_panes
                .stacked_pane_ids_under_and_over_flexible_panes()
                .with_context(err_context)?
        };
        let pane_contains_point = |p: &dyn Pane,
                                   point: &Position,
                                   stacked_pane_ids_under_flexible_pane: &HashSet<PaneId>|
         -> bool {
            let is_flexible_in_stack = p.render_geom().is_expanded_in_stack();
            let is_stacked_under = stacked_pane_ids_under_flexible_pane.contains(&p.pid());
            let geom_to_compare_against =
                if is_stacked_under && !self.pane_frame_style.draws_full_frames() {
                    // these sort of panes are one-liner panes under a flexible pane in a stack when we
                    // don't draw pane frames - because the whole stack's content is offset to allow
                    // room for the boundary between panes, they are actually drawn 1 line above where
                    // they are
                    let mut geom = p.render_geom();
                    geom.y = geom.y.saturating_sub(p.get_content_offset().bottom);
                    geom
                } else if is_flexible_in_stack && !self.pane_frame_style.draws_full_frames() {
                    // these sorts of panes are flexible panes inside a stack when we don't draw pane
                    // frames - because the whole stack's content is offset to give room for the
                    // boundary between panes, we need to take this offset into account when figuring
                    // out whether the position is inside them
                    let mut geom = p.render_geom();
                    geom.rows.decrease_inner(p.get_content_offset().bottom);
                    geom
                } else {
                    p.render_geom()
                };
            geom_to_compare_against.contains(point)
        };

        let found_pane_id = if search_selectable {
            self.get_selectable_tiled_panes()
                .find(|(_, p)| {
                    pane_contains_point(p.as_ref(), point, &stacked_pane_ids_under_flexible_pane)
                })
                .map(|(&id, _)| id)
        } else {
            self.get_tiled_panes()
                .find(|(_, p)| {
                    pane_contains_point(p.as_ref(), point, &stacked_pane_ids_under_flexible_pane)
                })
                .map(|(&id, _)| id)
        };
        let resolved_pane_id = found_pane_id.map(|id| self.stack_list_member_at_point(id, point));
        if search_selectable {
            Ok(resolved_pane_id.filter(|id| {
                self.get_pane_with_id(*id)
                    .map(|p| p.selectable())
                    .unwrap_or(false)
            }))
        } else {
            Ok(resolved_pane_id)
        }
    }

    /// `handle_mouse_event_with_passthrough` for a client not descended into any pane.
    #[cfg(test)]
    pub fn handle_mouse_event(
        &mut self,
        event: &MouseEvent,
        client_id: ClientId,
    ) -> Result<MouseEffect> {
        self.handle_mouse_event_with_passthrough(event, client_id, None)
    }

    /// `passthrough_pane_id` is the pane the client is descended into, if any: alt+mouse over
    /// it is written to the pane when it tracks the mouse, instead of grouping host panes.
    pub fn handle_mouse_event_with_passthrough(
        &mut self,
        event: &MouseEvent,
        client_id: ClientId,
        passthrough_pane_id: Option<PaneId>,
    ) -> Result<MouseEffect> {
        self.handle_grid_mouse(event, client_id, passthrough_pane_id, None, None)
    }
    fn layout_drag_owner(&self) -> Option<ClientId> {
        if let Some(resize) = self.pane_being_resized_with_mouse {
            return Some(resize.client_id);
        }
        // The pane managers can also end a drag when its pane disappears.
        self.move_or_seam_owner
            .filter(|_| self.moving_or_dragging_seam())
    }

    fn moving_or_dragging_seam(&self) -> bool {
        self.overlay_panes.seam_is_being_dragged()
            || self.overlay_panes.pane_is_being_moved_with_mouse()
            || self.floating_panes.pane_is_being_moved_with_mouse()
    }

    /// Whether `client` is moving or resizing a pane with the mouse.
    pub(super) fn owns_layout_drag(&self, client: ClientId) -> bool {
        self.layout_drag_owner() == Some(client)
    }

    /// Whether `client` is selecting in this pane, or its program has a press of the client's.
    pub(super) fn holds_gesture_in(&self, client: ClientId, pane: PaneId) -> bool {
        self.selecting_with_mouse_in_pane.get(&client) == Some(&pane)
            || self
                .terminal_mouse_presses
                .iter()
                .any(|((holder, _), press)| *holder == client && press.pane == pane)
    }

    pub fn layout_drag_owned_by_other(&self, client: ClientId) -> bool {
        self.layout_drag_owner()
            .is_some_and(|owner| owner != client)
    }

    pub fn grid_stack_headers(&self) -> HashMap<PaneId, Vec<PaneId>> {
        self.stack_lists
            .values()
            .map(|list| (list.visible, list.members.clone()))
            .collect()
    }

    pub fn matches_grid_target(&mut self, point: &Position, target: Option<PaneId>) -> bool {
        let target = target.map(|id| self.stack_list_member_at_point(id, point));
        MouseHandler::get_pane_at(self, point, false)
            .is_ok_and(|hit| hit.map(|p| p.pid()) == target)
    }
    pub fn handle_grid_mouse(
        &mut self,
        event: &MouseEvent,
        client_id: ClientId,
        passthrough_pane_id: Option<PaneId>,
        local: Option<(PaneId, Position)>,
        offset: Option<PointerOffset>,
    ) -> Result<MouseEffect> {
        let mut released = None;
        let transition = MouseButton::transition(event);
        if let Some(button) = transition {
            if event.event_type != MouseEventType::Release {
                self.guest_modal_presses.remove(&client_id);
                self.terminal_mouse_presses.remove(&(client_id, button));
            } else if event.alt && passthrough_pane_id.is_none() {
                // Host Alt gestures consume releases before terminal dispatch.
                self.release_terminal_mouse(client_id, button)?;
            } else {
                released = Some(button);
            }
        }
        let result = self.dispatch_grid_mouse(event, client_id, passthrough_pane_id, local, offset);
        if transition.is_some() && event.event_type == MouseEventType::Release {
            self.guest_modal_presses.remove(&client_id);
        }
        // The press is known until its release has been reported. One over another pane, or over
        // a frame, was reported to nobody, and the program would take the button for held.
        if let Some(button) = released {
            self.release_terminal_mouse(client_id, button)?;
        }
        result
    }

    fn dispatch_grid_mouse(
        &mut self,
        event: &MouseEvent,
        client_id: ClientId,
        passthrough_pane_id: Option<PaneId>,
        local: Option<(PaneId, Position)>,
        offset: Option<PointerOffset>,
    ) -> Result<MouseEffect> {
        // A drag belongs to the pane it started in, across a pane-tab bar as across a toast.
        // The bar would otherwise take its motion and release, and the release with it would
        // leave the drag open.
        if !self.is_dragging(client_id) && self.pane_tabs_mouse(event, client_id)? {
            return Ok(MouseEffect::state_changed());
        }
        if self.layout_drag_owned_by_other(client_id) {
            return Ok(MouseEffect::default());
        }
        let result = MouseHandler::handle_mouse_event(
            self,
            event,
            client_id,
            local,
            offset,
            passthrough_pane_id,
        );
        self.move_or_seam_owner = self.moving_or_dragging_seam().then_some(client_id);
        result
    }

    pub(super) fn is_dragging(&self, client: ClientId) -> bool {
        self.owns_layout_drag(client) || self.selecting_with_mouse_in_pane.contains_key(&client)
    }

    /// Report motion inside a cell to the program that ordinary motion there would reach, if it
    /// asked for pixels. `event` is that motion.
    pub fn pixel_motion(
        &mut self,
        event: &MouseEvent,
        client: ClientId,
        passthrough_pane_id: Option<PaneId>,
        local: Option<(PaneId, Position)>,
        offset: Option<PointerOffset>,
    ) -> Result<()> {
        if self.is_dragging(client)
            || self.layout_drag_owned_by_other(client)
            || self.pane_tabs_mouse(event, client)?
        {
            return Ok(());
        }
        MouseHandler::report_pixel_motion(self, event, client, local, offset, passthrough_pane_id)
    }

    /// The pane whose content holds this client's drag or terminal press. Its motion and release
    /// belong to that pane wherever the pointer goes.
    pub fn grid_gesture_pane(&self, client: ClientId, event: &MouseEvent) -> Option<PaneId> {
        if event.event_type == MouseEventType::Press {
            return None;
        }
        let selecting = self
            .selecting_with_mouse_in_pane
            .get(&client)
            .filter(|_| event.left)
            .copied();
        selecting.or_else(|| {
            [
                (event.left, MouseButton::Left),
                (event.middle, MouseButton::Middle),
                (event.right, MouseButton::Right),
            ]
            .into_iter()
            .filter(|(held, _)| *held)
            .find_map(|(_, button)| self.terminal_mouse_owner(client, button))
        })
    }

    /// Whether this client is dragging a text selection, which each motion past the edge scrolls.
    pub fn is_dragging_selection(&self, client: ClientId) -> bool {
        self.selecting_with_mouse_in_pane
            .get(&client)
            .and_then(|id| self.get_pane_with_id(*id))
            .is_some_and(|pane| pane.terminal().is_some())
    }

    /// Whether the pane that holds this client's drag, or else the focused one under its pointer,
    /// wants motion inside a cell. Programs in other panes hear of no motion.
    pub fn pointer_wants_pixels(&mut self, event: &MouseEvent, client: ClientId) -> Result<bool> {
        if self.layout_drag_owner().is_some() {
            return Ok(false);
        }
        let pane = match self.grid_gesture_pane(client, event) {
            Some(id) => Some(id),
            None => MouseHandler::get_pane_at(self, &event.position, false)
                .context("find the pane under the pointer")?
                .map(|pane| pane.pid())
                .filter(|id| self.get_active_pane_id(client) == Some(*id)),
        };
        Ok(pane
            .and_then(|id| self.get_pane_with_id(id))
            .and_then(|pane| pane.terminal())
            .is_some_and(|terminal| terminal.wants_pixel_motion()))
    }

    pub fn terminal_mouse_owner(&self, client: ClientId, button: MouseButton) -> Option<PaneId> {
        self.terminal_mouse_presses
            .get(&(client, button))
            .map(|press| press.pane)
    }

    /// A program's held press goes where the pointer is now in its pane, even if the program did
    /// not ask for motion. `event` is that motion in the pane's grid.
    pub(super) fn move_terminal_press(
        &mut self,
        client: ClientId,
        pane: PaneId,
        event: &MouseEvent,
        offset: Option<PointerOffset>,
    ) {
        for (held, button) in [
            (event.left, MouseButton::Left),
            (event.middle, MouseButton::Middle),
            (event.right, MouseButton::Right),
        ] {
            if held
                && let Some(press) = self.terminal_mouse_presses.get_mut(&(client, button))
                && press.pane == pane
            {
                press.event.position = event.position;
                press.offset = offset;
            }
        }
    }

    /// Complete a program's press whose release does not reach its pane. The program is told of
    /// it where the pointer was last seen in that pane, so that the release moves nothing.
    pub fn release_terminal_mouse(
        &mut self,
        client_id: ClientId,
        button: MouseButton,
    ) -> Result<()> {
        if let Some(mut press) = self.terminal_mouse_presses.remove(&(client_id, button)) {
            press.event.event_type = MouseEventType::Release;
            if let Some(report) = self
                .get_pane_with_id(press.pane)
                .and_then(|pane| pane.terminal())
                .and_then(|term| term.mouse_event(&press.event, press.offset, client_id))
            {
                self.write_mouse_to_pane_id(report.into_bytes(), press.pane, Some(client_id))
                    .context("release interrupted terminal mouse")?;
            }
        }
        Ok(())
    }

    /// End the drag `client_id` started in this tab, whose release will never arrive here:
    /// the client left the tab or disconnected, or a Screen surface took the release.
    ///
    /// Its capture goes, so other clients' border presses no longer defer to it. The selection
    /// it was making keeps its extent but stops following the pointer and the output, so it
    /// does not keep growing over new lines. Nothing is copied and the pane's program hears
    /// nothing: the release went elsewhere, and this tab never saw it.
    pub fn interrupt_mouse_gesture(&mut self, client_id: ClientId) {
        self.terminal_mouse_presses
            .retain(|(client, _), _| *client != client_id);
        self.interrupt_left_gesture(client_id);
    }

    pub fn interrupt_left_gesture(&mut self, client_id: ClientId) {
        self.guest_modal_presses.remove(&client_id);
        self.terminal_mouse_presses
            .remove(&(client_id, MouseButton::Left));
        if self.owns_layout_drag(client_id) {
            self.pane_being_resized_with_mouse = None;
            self.move_or_seam_owner = None;
            self.overlay_panes.cancel_mouse_drag();
            self.floating_panes.cancel_mouse_drag();
        }
        let Some(pane_id) = self.selecting_with_mouse_in_pane.remove(&client_id) else {
            return;
        };
        // A terminal has one selection for every client. While another client is dragging in
        // the same pane, that selection is the other client's.
        let another_drag_in_pane = self
            .selecting_with_mouse_in_pane
            .values()
            .any(|captured| *captured == pane_id);
        if let Some(pane) = self.get_pane_with_id_mut(pane_id)
            && !(another_drag_in_pane && pane.terminal().is_some())
        {
            pane.finalize_selection(client_id);
        }
    }

    pub fn copy_selection(&self, client_id: ClientId) -> Result<()> {
        // a keyboard selection is copied from the pane it was started on, which is not
        // necessarily the focused one any more
        let selected_text = match self.keyboard_text_selection.get(&client_id).copied() {
            Some(pane_id) => self.get_pane_with_id(pane_id),
            None => self.get_active_pane(client_id),
        }
        .and_then(|p| p.get_selected_text(client_id));
        if let Some(selected_text) = selected_text {
            // `write_selection_to_clipboard` already tells the plugins how it went - and says
            // `SystemClipboardFailure` when it went badly, which a second unconditional
            // `CopyToClipboard` from here used to paper over.
            self.write_selection_to_clipboard(&selected_text)
                .with_context(|| {
                    format!("failed to write selection to clipboard for client {client_id}")
                })?;
        }
        Ok(())
    }
    pub fn copy_text_to_clipboard(&self, text: &str) -> Result<()> {
        self.write_selection_to_clipboard(text)
            .with_context(|| "failed to write text to clipboard".to_string())
    }

    /// A private palette action sends OSC 52 only to the requesting terminal.
    pub fn copy_text_to_client_clipboard(&self, client: ClientId, text: &str) -> Result<()> {
        if !self.connected_clients.contains(&client) {
            return Err(anyhow!("Clipboard client is no longer on this tab"));
        }
        self.write_clipboard(text, HashSet::from([client]))
            .context("failed to copy text for client")
    }

    pub fn write_selection_to_clipboard(&self, selection: &str) -> Result<()> {
        self.write_clipboard(selection, self.connected_clients.to_set())
            .context("failed to copy selection for tab")
    }

    fn write_clipboard(&self, selection: &str, connected_clients: HashSet<ClientId>) -> Result<()> {
        let err_context = || "failed to write selection to clipboard";

        let mut output = Output::default();
        output.add_clients(&connected_clients, self.link_handler.clone(), None);
        let client_ids = connected_clients.iter().copied();
        let record = yinz_bus::plugins::ClipboardHistoryEntry {
            content: selection.to_owned(),
            copied_at_ms: i64::try_from(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis(),
            )
            .unwrap_or(i64::MAX),
            host_id: self
                .senders
                .context()
                .with_context(err_context)?
                .host_id
                .clone(),
            yinz_session_name: self.senders.session.current(),
            destination: self.clipboard_provider.as_copy_destination(),
        };
        let command_record = matches!(self.clipboard_provider, ClipboardProvider::Command(_))
            .then(|| record.clone());
        let senders = self.senders.clone();
        let on_command_complete = move |result: Result<()>| {
            let event = match result {
                Ok(()) => {
                    if let Some(record) = command_record {
                        senders
                            .send_to_plugin(PluginInstruction::RecordClipboard(record))
                            .context("failed to enqueue clipboard history")
                            .non_fatal();
                    }
                    Event::CopyToClipboard(yinz_types::data::CopyDestination::Command)
                },
                Err(error) => {
                    Err::<(), _>(error)
                        .context("failed to write selection to clipboard")
                        .non_fatal();
                    Event::SystemClipboardFailure
                },
            };
            senders
                .send_to_plugin(PluginInstruction::Update(vec![(None, None, event)]))
                .context("failed to notify plugins about new clipboard event")
                .non_fatal();
        };
        let clipboard_event = match self.clipboard_provider.set_content(
            selection,
            &mut output,
            client_ids,
            on_command_complete,
        ) {
            Ok(()) if matches!(self.clipboard_provider, ClipboardProvider::Command(_)) => {
                return Ok(());
            },
            Ok(()) => output
                .serialize()
                .and_then(|serialized_output| {
                    if serialized_output.is_empty() {
                        return Ok(());
                    }
                    self.senders
                        .send_to_server(ServerInstruction::ClipboardUpdate(serialized_output))
                })
                .map(|_| Event::CopyToClipboard(self.clipboard_provider.as_copy_destination()))
                .with_context(err_context)?,
            Err(err) => {
                Err::<(), _>(err).with_context(err_context).non_fatal();
                Event::SystemClipboardFailure
            },
        };
        if matches!(clipboard_event, Event::CopyToClipboard(_)) {
            self.senders
                .send_to_plugin(PluginInstruction::RecordClipboard(record))
                .context("failed to enqueue clipboard history")
                .non_fatal();
        }
        self.senders
            .send_to_plugin(PluginInstruction::Update(vec![(
                None,
                None,
                clipboard_event,
            )]))
            .context("failed to notify plugins about new clipboard event")
            .non_fatal();

        Ok(())
    }

    /// Input that is not text is dropped, the same as a control sequence: a keystroke is never a
    /// reason to fail the screen thread, so this cannot error.
    pub fn update_search_term(&mut self, buf: Vec<u8>, client_id: ClientId) {
        if let Some(active_pane) = self.get_active_pane_or_floating_pane_mut(client_id) {
            let Ok(s) = str::from_utf8(&buf) else {
                return;
            };
            // Accept text plus the existing reset, backspace and delete commands.
            let is_updatable = s
                .chars()
                .all(|c| !c.is_control() || matches!(c, '\0' | '\u{8}' | '\u{7f}'));
            if is_updatable && let Some(term) = active_pane.terminal_mut() {
                term.update_search_term(s);
            }
        }
    }

    pub fn search_down(&mut self, client_id: ClientId) {
        self.move_active_viewport(client_id, |term| term.search_down());
    }

    pub fn search_up(&mut self, client_id: ClientId) {
        // A search that wraps goes on from the bottom.
        self.move_active_viewport(client_id, |term| term.search_up());
    }

    pub fn toggle_search_case_sensitivity(&mut self, client_id: ClientId) {
        if let Some(term) = self
            .get_active_pane_or_floating_pane_mut(client_id)
            .and_then(|active_pane| active_pane.terminal_mut())
        {
            term.toggle_search_case_sensitivity();
        }
    }

    pub fn toggle_search_wrap(&mut self, client_id: ClientId) {
        if let Some(term) = self
            .get_active_pane_or_floating_pane_mut(client_id)
            .and_then(|active_pane| active_pane.terminal_mut())
        {
            term.toggle_search_wrap();
        }
    }

    pub fn toggle_search_whole_words(&mut self, client_id: ClientId) {
        if let Some(term) = self
            .get_active_pane_or_floating_pane_mut(client_id)
            .and_then(|active_pane| active_pane.terminal_mut())
        {
            term.toggle_search_whole_words();
        }
    }

    pub fn clear_search(&mut self, client_id: ClientId) {
        if let Some(term) = self
            .get_active_pane_or_floating_pane_mut(client_id)
            .and_then(|active_pane| active_pane.terminal_mut())
        {
            term.clear_search();
        }
    }
}
