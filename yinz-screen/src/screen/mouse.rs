use yinz_runtime::errors::prelude::*;

use super::Screen;
use crate::plugins::PluginInstruction;
use crate::tab::MouseButton;
use crate::ClientId;
use yinz_types::mouse::{MouseEvent, MouseEventType};
use {yinz_types::data::Event, yinz_types::data::EventType};

use crate::ui::damage::CellRect;

#[derive(PartialEq, Eq)]
pub(super) struct GridSurfaces {
    tab: Option<yinz_types::internal_ids::TabId>,
    headers: std::collections::HashMap<crate::panes::PaneId, Vec<crate::panes::PaneId>>,
    pane_tabs: crate::tab::PaneTabHits,
    notifications: Vec<CellRect>,
    browser: bool,
    menu: Option<Vec<CellRect>>,
    palette: bool,
    permission: bool,
}
impl Screen {
    /// Copy this client's selection.
    pub(super) fn copy_selection(&mut self, client_id: ClientId) -> Result<()> {
        if self.copy_palette_selection(client_id) {
            return Ok(());
        }
        self.get_active_tab(client_id)?.copy_selection(client_id)
    }
    /// Tell the plugins this client did something. The status bar uses this to drop its "copied to
    /// clipboard" message, so the event that *caused* a copy must not send it.
    pub(super) fn notify_plugins_of_input(&mut self, client_id: ClientId) {
        let plugin_updates: Vec<_> = self
            .targeted_plugin_ids(client_id, EventType::InputReceived)
            .into_iter()
            .map(|pid| (Some(pid), Some(client_id), Event::InputReceived))
            .collect();
        if !plugin_updates.is_empty() {
            let _ = self
                .core
                .bus
                .senders
                .send_to_plugin(PluginInstruction::Update(plugin_updates));
        }
    }
    pub(super) fn grid_surfaces(&self, client: ClientId, now: std::time::Instant) -> GridSurfaces {
        let surface = self.client_surface(client);
        GridSurfaces {
            tab: self.core.active_tab_ids.get(&client).copied(),
            headers: self
                .get_active_tab(client)
                .map(|tab| tab.grid_stack_headers())
                .unwrap_or_default(),
            pane_tabs: self
                .get_active_tab(client)
                .map(|tab| tab.grid_pane_tab_hits(client))
                .unwrap_or_default(),
            notifications: surface
                .map(|s| self.notification_occlusion_rects(s, now, client))
                .unwrap_or_default(),
            browser: self.notification_browser_is_visible(client),
            menu: surface
                .and_then(|s| self.menus.context_menu_cell_rect(client, s).map(|(_, r)| r)),
            palette: self.palette.command_palette_is_open(client),
            permission: self.permissions.permission_modal_open(client),
        }
    }
    pub(super) fn interrupt_grid_gesture(&mut self, client: ClientId) {
        if let Some(presses) = self.core.grid_press_epochs.remove(&client) {
            if let Ok(tab) = self.get_active_tab_mut(client) {
                for button in presses.into_keys() {
                    tab.release_terminal_mouse(client, button).non_fatal();
                }
            }
            self.palette.cancel_mouse_capture(client);
        }
        self.notices.notification_mouse_captures.remove(&client);
        if let Ok(tab) = self.get_active_tab_mut(client) {
            tab.interrupt_mouse_gesture(client);
        }
    }

    fn grid_hit(
        &mut self,
        client: ClientId,
        m: yinz_types::structured_render::PaneMouse,
    ) -> Option<crate::output::PaneHit> {
        let state = self.core.native_render_clients.get(&client)?;
        if self.core.grid_surfaces.get(&client)
            != Some(&self.grid_surfaces(client, self.frame_now()))
        {
            return None;
        }
        let tab = self.get_active_tab(client).ok()?;
        // A peer can still click a screen surface or pane-tab bar during a layout drag.
        let peer_drag = tab.layout_drag_owned_by_other(client);
        if peer_drag && !(m.event.left && m.event.event_type == MouseEventType::Press) {
            return None;
        }
        let (geometry, scroll) = tab.native_geometry_with_scroll(client, false);
        let size = *self.core.client_sizes.get(&client)?;
        let presentation = self.core.client_presentations.get(&client).map(|(_, p)| *p);
        let hit = state.pane_hit(
            m,
            tab.grid_gesture_pane(client, &m.event),
            &geometry,
            &scroll,
            size,
            presentation,
            self.cell_pixel_size(client),
        )?;
        let (x, y) = presentation.map_or((0, 0), |p| p.offset());
        let point = m.event.position.relative_to(y, x);
        let outside = m.event.position.column() < x
            || m.event.position.line() < y as isize
            || presentation.is_some_and(|p| {
                point.column() >= p.content.cols || point.line() >= p.content.rows as isize
            });
        if m.event.event_type != MouseEventType::Press {
            for (held, button) in [
                (m.event.left, MouseButton::Left),
                (m.event.middle, MouseButton::Middle),
                (m.event.right, MouseButton::Right),
            ] {
                if !held {
                    continue;
                }
                if m.event.event_type == MouseEventType::Motion {
                    self.core.grid_press_epochs.get(&client)?.get(&button)?;
                }
                // A fresh frame can point at a different terminal in the same tab.
                if let Some(owner) = tab.terminal_mouse_owner(client, button)
                    && (hit.target != Some(owner)
                        || tab.get_active_pane_id(client) != Some(owner)
                        || outside
                        || tab.get_pane_with_id(owner)?.position_is_on_frame(&point))
                {
                    return None;
                }
            }
        }
        if peer_drag && m.token != 0 {
            let id = hit.target?;
            tab.pane_tabs_of(id)?;
            let pane = tab.get_pane_with_id(id)?;
            if outside
                || point.line() != pane.get_content_y().saturating_sub(1) as isize
                || point.column().checked_sub(pane.get_content_x())? >= pane.get_content_columns()
            {
                return None;
            }
        }
        if !outside
            && !self
                .get_active_tab_mut(client)
                .is_ok_and(|tab| tab.matches_grid_target(&point, hit.target))
        {
            return None;
        }
        Some(hit)
    }

    fn take_grid_press(&mut self, client: ClientId, button: MouseButton, epoch: u64) -> bool {
        let Some(presses) = self.core.grid_press_epochs.get_mut(&client) else {
            return false;
        };
        // Ignore a release already completed by zoom or belonging to an older gesture.
        if presses.get(&button).is_none_or(|&start| epoch < start)
            || self
                .core
                .native_render_clients
                .get(&client)
                .is_none_or(|state| epoch > state.seq)
        {
            return false;
        }
        presses.remove(&button);
        if presses.is_empty() {
            self.core.grid_press_epochs.remove(&client);
        }
        true
    }

    pub(super) fn pane_mouse(
        &mut self,
        client: ClientId,
        m: yinz_types::structured_render::PaneMouse,
    ) {
        let button = MouseButton::transition(&m.event);
        let release = m.event.event_type == MouseEventType::Release;
        if release
            && let Some(button) = button
            && !self.take_grid_press(client, button, m.epoch)
        {
            return;
        }
        let Some(hit) = self.grid_hit(client, m) else {
            // Never replay the rejected release against the current target.
            if release && let Some(button) = button {
                if let Ok(tab) = self.get_active_tab_mut(client) {
                    tab.release_terminal_mouse(client, button).non_fatal();
                    if button == MouseButton::Left {
                        tab.interrupt_left_gesture(client);
                    }
                }
                if button == MouseButton::Left {
                    self.palette.cancel_mouse_capture(client);
                    self.notices.notification_mouse_captures.remove(&client);
                }
            }
            return;
        };
        self.core
            .bus
            .senders
            .send_to_plugin(PluginInstruction::UserInput {
                client_id: client,
                action: yinz_types::input::actions::Action::MouseEvent { event: m.event },
                terminal_id: None,
                cli_client_id: None,
            })
            .context("notify plugins of native mouse")
            .non_fatal();
        self.route_mouse(m.event, client, hit.local);
        // A notification press can switch tabs before it takes screen capture.
        if !release
            && let Some(button) = button
            && self
                .core
                .native_render_clients
                .get(&client)
                .is_some_and(|s| s.grid_bound())
        {
            self.core
                .grid_press_epochs
                .entry(client)
                .or_default()
                .insert(button, m.epoch);
        }
    }
    /// End the client's hover, because its pointer is over none of what it is shown. Gestures go on.
    pub(super) fn pointer_left(&mut self, client_id: ClientId) {
        if self
            .get_active_tab_mut(client_id)
            .is_ok_and(|tab| tab.mouse_leave(client_id))
        {
            self.render().non_fatal();
        }
    }
    pub fn handle_mouse_event(&mut self, event: MouseEvent, client_id: ClientId) {
        self.route_mouse(event, client_id, None)
    }
    fn route_mouse(
        &mut self,
        mut event: MouseEvent,
        client_id: ClientId,
        local: Option<(crate::panes::PaneId, yinz_types::position::Position)>,
    ) {
        let is_bare_motion = event.event_type == MouseEventType::Motion
            && !event.left
            && !event.right
            && !event.middle
            && !event.wheel_up
            && !event.wheel_down;
        let mut outside = false;
        if let Some((_, presentation)) = self.core.client_presentations.get(&client_id) {
            let (x, y) = presentation.offset();
            outside = event.position.column() < x
                || event.position.column() >= x + presentation.content.cols
                || event.position.line() < y as isize
                || event.position.line() >= (y + presentation.content.rows) as isize;
            event.position = event.position.relative_to(y, x);
        }
        // Columns cannot represent negative coordinates. Use an outside row for overlay
        // hit-testing so the left gutter cannot hit an overlay touching column zero.
        // Captured gestures still receive the actual translated position below.
        let mut overlay_event = event;
        if outside {
            overlay_event.position.change_line(-1);
        }
        // Read ahead of the surfaces. One that passes the event on leaves the client's focus
        // and scroll as they were.
        let active_pane_id_before = self.active_pane_id(client_id);
        let active_pane_was_scrolled = self.active_pane_is_scrolled(client_id);
        if self.screen_surface_takes_mouse_event(&event, &overlay_event, client_id) {
            // The surface owns the event and the Tab never sees it. A left release it took
            // was the end of whatever drag the client had going there, which must not stay
            // open waiting for a release that will not come.
            if event.event_type == MouseEventType::Release
                && let Some(button) = MouseButton::transition(&event)
                && let Ok(tab) = self.get_active_tab_mut(client_id)
            {
                tab.release_terminal_mouse(client_id, button).non_fatal();
                if button == MouseButton::Left {
                    tab.interrupt_left_gesture(client_id);
                }
            }
            return;
        }
        if outside && event.event_type == MouseEventType::Press {
            return;
        }
        if outside && is_bare_motion {
            // Relative columns saturate at zero, which would turn the left gutter
            // into a hit on the leftmost pane. Leave without disturbing gestures.
            self.pointer_left(client_id);
            return;
        }
        // A client descended into a nested guest has handed that pane its keys; alt+mouse
        // belongs to the guest too, rather than to the host's pane-grouping gestures.
        let passthrough_pane_id = active_pane_id_before
            .filter(|pane_id| self.should_route_keys_to_pane(client_id, *pane_id));
        match self
            .get_active_tab_mut(client_id)
            .and_then(|tab| tab.handle_grid_mouse(&event, client_id, passthrough_pane_id, local))
        {
            Ok(mouse_effect) => {
                let mut should_render = false;
                if let Some(context) = mouse_effect.open_context_menu.clone() {
                    self.request_context_menu(*context, client_id);
                    should_render = true;
                }
                if let Some(pane_id) = mouse_effect.group_toggle
                    && self.core.advanced_mouse_actions
                {
                    self.toggle_pane_id_in_group(pane_id, &client_id);
                    should_render = true;
                }
                if let Some(pane_id) = mouse_effect.group_add
                    && self.core.advanced_mouse_actions
                {
                    self.add_pane_id_to_group(pane_id, &client_id);
                    should_render = true;
                }
                if mouse_effect.ungroup && self.core.advanced_mouse_actions {
                    self.clear_pane_group(&client_id);
                    should_render = true;
                }
                if mouse_effect.state_changed {
                    if !is_bare_motion {
                        let _ = self.log_and_report_session_state();
                    }
                    let active_pane_id_after = self
                        .get_active_tab(client_id)
                        .ok()
                        .and_then(|tab| tab.get_active_pane_id(client_id));
                    if active_pane_id_before.is_some()
                        && active_pane_id_before != active_pane_id_after
                    {
                        self.clear_bell_for_focused_pane(client_id);
                        if let (Some(old), Some(new)) =
                            (active_pane_id_before, active_pane_id_after)
                        {
                            self.report_key_passthrough_state(client_id, old, new);
                        }
                        // A mouse focus change (click, click-through, focus-follows-mouse)
                        // syncs the scroll mode too, same as a keyboard focus move.
                        self.sync_scroll_mode_on_focus(client_id).non_fatal();
                    }
                    should_render = true;
                }
                if !mouse_effect.leave_clipboard_message && !is_bare_motion {
                    self.notify_plugins_of_input(client_id);
                    should_render = true;
                }
                // A focus change alone did not change the new pane's viewport
                // for its other viewers.
                if self.active_pane_id(client_id) == active_pane_id_before {
                    self.sync_scroll_mode_if_scroll_changed(client_id, active_pane_was_scrolled)
                        .non_fatal();
                }
                if should_render {
                    self.render().non_fatal();
                }
            },
            Err(e) => {
                log::error!("Failed to process MouseEvent: {}", e);
            },
        }
    }

    /// Whether a Screen-level surface (permission modal, command palette, notifications,
    /// context menu) takes this mouse event, ahead of the client's tab.
    fn screen_surface_takes_mouse_event(
        &mut self,
        event: &MouseEvent,
        overlay_event: &MouseEvent,
        client_id: ClientId,
    ) -> bool {
        if self.permission_modal_mouse(overlay_event, client_id) {
            return true;
        }
        // A gesture belongs to its press target, even when it crosses a toast or
        // leaves the palette. In particular its release must not reach a pane.
        if self.palette.palette_captures_mouse(client_id) {
            self.command_palette_handles_mouse(event, client_id);
            return true;
        }
        if self
            .notices
            .notification_mouse_captures
            .contains(&client_id)
        {
            if event.event_type == MouseEventType::Release && event.left {
                self.notices.notification_mouse_captures.remove(&client_id);
            }
            return true;
        }
        let surface = self.client_surface(client_id);
        // An open context menu owns the mouse outright - ahead of toasts and the tab. That is
        // what a menu is: while it is up, a click means "a row of this menu, or dismiss", and
        // never also "focus whatever happened to be underneath". The event is consumed either
        // way: with no surface there is nothing to hit-test against, but letting it fall through
        // to the pane under the menu is the one thing it must not do.
        if self.menus.context_menu_is_open(client_id) {
            if let Some(surface) = surface {
                self.handle_context_menu_mouse_event(overlay_event, surface, client_id);
            }
            return true;
        }
        // sampled here rather than taken from the last painted frame: a click should resolve
        // against where the toast is now, which is at most one frame ahead of what was drawn
        let now = self.frame_now();
        // A browsing client sees the browser in place of its toasts, so the browser is what gets
        // hit-tested - never the toasts it is covering.
        if self.notification_browser_is_visible(client_id) {
            if surface.is_some_and(|surface| {
                self.handle_notification_browser_mouse(overlay_event, surface, client_id, now)
            }) {
                if event.event_type == MouseEventType::Press && event.left {
                    self.notices.notification_mouse_captures.insert(client_id);
                }
                return true;
            }
        } else if surface.is_some_and(|surface| {
            self.handle_pane_notification_click(overlay_event, surface, client_id, now)
        }) {
            self.notices.notification_mouse_captures.insert(client_id);
            return true;
        }
        if self.palette.command_palettes.contains_key(&client_id)
            && surface.is_some_and(|surface| {
                usize::try_from(overlay_event.position.line())
                    .ok()
                    .is_some_and(|line| {
                        self.notification_cell_rects(surface, now, client_id)
                            .iter()
                            .any(|rect| rect.contains(overlay_event.position.column(), line))
                    })
            })
        {
            if event.event_type == MouseEventType::Press && event.left {
                self.notices.notification_mouse_captures.insert(client_id);
            }
            return true;
        }
        self.command_palette_handles_mouse(overlay_event, client_id)
    }
}
