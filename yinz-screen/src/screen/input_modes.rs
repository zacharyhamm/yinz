use yinz_runtime::errors::prelude::*;

use super::thread_main::is_typable_text;
use super::{active_tab, active_tab_and_connected_client_id, Screen};
use crate::panes::PaneId;
use crate::plugins::{PluginId, PluginInstruction};
use crate::route::NotificationEnd;
use crate::tab::Tab;
use crate::{ClientId, ServerInstruction};
use std::collections::HashMap;
use yinz_types::keys::KeyWithModifier;
use {
    yinz_types::data::Event, yinz_types::data::EventType, yinz_types::data::InputMode,
    yinz_types::data::ModeInfo,
};

impl Screen {
    pub(super) fn clear_scroll_for_pane_id(&mut self, pane_id: PaneId) -> Result<bool> {
        let cleared = match self.tab_containing_pane_mut(pane_id) {
            Some(tab) => tab.clear_terminal_scroll(pane_id)?,
            None => false,
        };
        if cleared {
            self.sync_scroll_mode_for_pane_id(pane_id)?;
        }
        Ok(cleared)
    }

    pub(super) fn text_from_client(
        &mut self,
        text: String,
        client_id: ClientId,
        completion: Option<NotificationEnd>,
    ) -> Result<()> {
        match self.get_client_input_mode(client_id) {
            Some(InputMode::Normal | InputMode::Locked) => {
                let was_scrolled = self.active_pane_is_scrolled(client_id);
                active_tab_and_connected_client_id!(
                    self, client_id, |tab: &mut Tab, client_id: ClientId| {
                        tab.clear_active_terminal_scroll(client_id)
                    }, ?
                );
                self.sync_scroll_mode_if_scroll_changed(client_id, was_scrolled)?;
                if self.write_character(
                    None,
                    text.into_bytes(),
                    false,
                    client_id,
                    &HashMap::new(),
                    completion,
                )? {
                    self.render()?;
                }
                Ok(())
            },
            Some(InputMode::RenameTab | InputMode::RenamePane | InputMode::EnterSearch) => {
                self.paste_from_client(text, client_id, completion)
            },
            _ => Ok(()),
        }
    }

    pub(super) fn paste_from_client(
        &mut self,
        text: String,
        client_id: ClientId,
        completion: Option<NotificationEnd>,
    ) -> Result<()> {
        self.expect_echo();
        let bytes = text.into_bytes();
        if self.command_palette_handles_input(&None, &bytes, false, client_id) {
            return Ok(());
        }
        match self.get_client_input_mode(client_id) {
            Some(InputMode::Normal | InputMode::Locked) => {
                let was_scrolled = self.active_pane_is_scrolled(client_id);
                active_tab_and_connected_client_id!(
                    self, client_id, |tab: &mut Tab, client_id: ClientId| {
                        tab.clear_active_terminal_scroll(client_id)
                    }, ?
                );
                self.sync_scroll_mode_if_scroll_changed(client_id, was_scrolled)?;
                // The render at the end of this function redraws without the menu.
                self.close_context_menu(client_id);
                let mut state_changed = false;
                active_tab_and_connected_client_id!(
                    self,
                    client_id,
                    |tab: &mut Tab, client_id: ClientId| {
                        tab.paste_from_client(bytes, client_id, completion)
                            .map(|changed| state_changed = changed)
                            .context("failed to paste client input")
                            .non_fatal();
                    }
                );
                if state_changed {
                    self.log_and_report_session_state()?;
                }
            },
            Some(InputMode::RenameTab) => self
                .update_active_tab_name(bytes, client_id)
                .context("failed to paste into the tab name")
                .non_fatal(),
            Some(InputMode::RenamePane) => {
                active_tab_and_connected_client_id!(
                    self,
                    client_id,
                    |tab: &mut Tab, client_id: ClientId| {
                        tab.update_active_pane_name(bytes, client_id)
                            .context("failed to paste into the pane name")
                            .non_fatal();
                    }
                );
                self.log_and_report_session_state()?;
            },
            Some(InputMode::EnterSearch) => {
                active_tab_and_connected_client_id!(
                    self,
                    client_id,
                    |tab: &mut Tab, client_id: ClientId| {
                        tab.update_search_term(bytes, client_id)
                    }
                );
            },
            _ => return Ok(()),
        }
        self.render()
    }

    /// Hands the key to the plugin intercepting this client's keys, if there is one.
    pub(super) fn intercepts_key(
        &self,
        key: &Option<KeyWithModifier>,
        client_id: ClientId,
        keybind_intercepts: &HashMap<ClientId, PluginId>,
    ) -> bool {
        let (Some(plugin_id), Some(key)) = (keybind_intercepts.get(&client_id), key) else {
            return false;
        };
        self.core
            .bus
            .senders
            .send_to_plugin(PluginInstruction::Update(vec![(
                Some(*plugin_id),
                Some(client_id),
                Event::InterceptedKeyPress(key.clone()),
            )]))
            .context("send intercepted key to plugin")
            .non_fatal();
        true
    }

    /// Drops this client's half-typed double Esc, and takes its hint off the screen: the input
    /// that ends it may change nothing else.
    pub(super) fn forget_agent_escapes_for(&mut self, client_id: ClientId) {
        let mut forgot = false;
        for tab in self.core.tabs.values_mut() {
            forgot |= tab.forget_agent_escapes_for(client_id);
        }
        if forgot {
            self.request_render_pass();
        }
    }

    /// Lets the next render pass run promptly: it draws what the input being handled changes.
    fn expect_echo(&self) {
        self.core
            .bus
            .senders
            .render_pacing
            .input_typed(tokio::time::Instant::now());
    }

    /// A key or text from a client: hands it to the plugin intercepting that client's keys, to an
    /// open context menu, to the tab or pane being renamed, to the search term, or to the active
    /// terminal(s), in that order of precedence.
    ///
    /// Returns whether the caller should render: an intercepted key and a key a context menu
    /// consumed change nothing on screen, nor does most input a terminal passes on. A pass for
    /// that input would delay the one its echo asks for.
    pub(super) fn write_character(
        &mut self,
        key_with_modifier: Option<KeyWithModifier>,
        raw_bytes: Vec<u8>,
        is_kitty_keyboard_protocol: bool,
        client_id: ClientId,
        keybind_intercepts: &HashMap<ClientId, PluginId>,
        completion: Option<NotificationEnd>,
    ) -> Result<bool> {
        self.expect_echo();
        if self.command_palette_handles_input(&key_with_modifier, &raw_bytes, false, client_id) {
            return Ok(false);
        }
        if self.intercepts_key(&key_with_modifier, client_id, keybind_intercepts) {
            return Ok(false);
        }
        // An open context menu takes the keys it uses - arrows, Enter, Esc - before any
        // pane sees them. Anything else falls through and reaches the pane as usual; the
        // focus or layout change it causes then closes the menu, which is what pressing an
        // unrelated key while a menu is up means anyway.
        if self.context_menu_handles_key(&key_with_modifier, client_id) {
            self.forget_agent_escapes_for(client_id);
            return Ok(false);
        }
        // A key the menu did not want is about to do something else - reach the pane, or
        // fire whatever the current mode binds it to. Either way the menu is answering a
        // question about a moment that has passed, so it gets out of the way. This is the
        // same discipline `defocus_dismissible_panes` applies to dismissible overlays.
        if self.close_context_menu(client_id) {
            self.render()?;
        }
        let mut state_changed = false;
        let mut needs_render = true;
        let client_input_mode = self.get_client_input_mode(client_id);
        match client_input_mode {
            Some(InputMode::RenameTab) => {
                if is_typable_text(&raw_bytes) {
                    self.update_active_tab_name(raw_bytes, client_id)
                        .context("failed to type into the tab name")
                        .non_fatal();
                    state_changed = true;
                }
            },
            _ => {
                active_tab_and_connected_client_id!(
                    self,
                    client_id,
                    |tab: &mut Tab, client_id: ClientId| {
                        match client_input_mode {
                            Some(InputMode::EnterSearch) => {
                                if is_typable_text(&raw_bytes) {
                                    tab.update_search_term(raw_bytes, client_id);
                                }
                                state_changed = true;
                            },
                            Some(InputMode::RenamePane) => {
                                if is_typable_text(&raw_bytes) {
                                    if let Err(e) =
                                        tab.update_active_pane_name(raw_bytes, client_id)
                                    {
                                        log::error!("{}", e);
                                    }
                                    state_changed = true;
                                }
                            },
                            _ => {
                                let write_result = match tab.is_sync_panes_active() {
                                    true => tab.write_to_terminals_on_current_tab(
                                        &key_with_modifier,
                                        raw_bytes,
                                        is_kitty_keyboard_protocol,
                                        client_id,
                                    ),
                                    false => tab.write_to_active_terminal(
                                        &key_with_modifier,
                                        raw_bytes,
                                        is_kitty_keyboard_protocol,
                                        client_id,
                                        completion,
                                    ),
                                };
                                match write_result {
                                    Ok(changed) => {
                                        state_changed = changed;
                                        needs_render =
                                            changed || tab.typed_input_needs_render(client_id);
                                    },
                                    Err(_) => needs_render = true,
                                }
                            },
                        }
                    }
                );
            },
        };
        if state_changed {
            self.log_and_report_session_state()?;
        }
        Ok(needs_render)
    }

    pub fn change_mode(
        &mut self,
        new_mode: InputMode,
        base_mode: Option<InputMode>,
        client_id: ClientId,
    ) -> Result<()> {
        self.change_mode_from(new_mode, base_mode, client_id, None)
    }

    pub(super) fn change_mode_from(
        &mut self,
        new_mode: InputMode,
        base_mode: Option<InputMode>,
        client_id: ClientId,
        previous_mode: Option<InputMode>,
    ) -> Result<()> {
        // Retire only the reply that arrived. A different mode (for example
        // a manual switch to Search) supersedes automatic scroll tracking.
        if let Some(pending) = self.core.pending_scroll_modes.get_mut(&client_id)
            && (pending.pop_front() != Some(new_mode) || pending.is_empty())
        {
            self.core.pending_scroll_modes.remove(&client_id);
        }
        let browser_owned_input = self.notification_browser_owns_input(client_id);
        let new_mode = if self.palette.command_palette_is_open(client_id) {
            InputMode::Locked
        } else {
            new_mode
        };
        let mut mode_info = self
            .core
            .mode_info
            .get(&client_id)
            .cloned()
            .unwrap_or_else(|| self.core.default_mode_info.clone());
        let previous_mode = previous_mode.unwrap_or(mode_info.mode);
        mode_info.mode = new_mode;
        mode_info.base_mode = base_mode;
        if mode_info.session_name.as_ref() != Some(&self.core.session_name) {
            mode_info.session_name = Some(self.core.session_name.clone());
        }

        if previous_mode != InputMode::Select && new_mode == InputMode::Select {
            active_tab!(self, client_id, |tab: &mut Tab| tab
                .start_text_selection(client_id));
        } else if previous_mode == InputMode::Select && new_mode != InputMode::Select {
            // every tab, not just the active one: the selection is finished on the tab it was
            // started on even if focus moved to another tab in the meantime (a tab with no
            // keyboard selection for this client is a no-op)
            for tab in self.core.tabs.values_mut() {
                tab.finish_text_selection(client_id);
            }
        }

        // If we leave the Search-related modes, we need to clear all previous searches
        let search_related_modes = [InputMode::EnterSearch, InputMode::Search, InputMode::Scroll];
        if search_related_modes.contains(&previous_mode)
            && !search_related_modes.contains(&mode_info.mode)
        {
            active_tab!(self, client_id, |tab: &mut Tab| tab.clear_search(client_id));
        }

        if !self.palette.command_palette_is_open(client_id) {
            if new_mode == InputMode::Notifications {
                if !self.notices.notification_browsers.contains_key(&client_id) {
                    self.notices.open_notification_browser(client_id);
                }
            } else {
                self.notices.close_notification_browser(client_id);
            }
        }

        if mode_info.mode == InputMode::RenameTab && previous_mode != InputMode::RenameTab {
            if let Ok(active_tab) = self.get_active_tab_mut(client_id) {
                active_tab.start_rename();
            }
        } else if previous_mode == InputMode::RenameTab
            && mode_info.mode != InputMode::RenameTab
            && let Ok(active_tab) = self.get_active_tab_mut(client_id)
        {
            active_tab.finish_rename();
        }

        if mode_info.mode == InputMode::RenamePane
            && let Ok(active_tab) = self.get_active_tab_mut(client_id)
            && let Some(active_pane) = active_tab.get_active_pane_or_floating_pane_mut(client_id)
        {
            active_pane.store_pane_name();
        }

        self.core.style = yinz_types::style::Style {
            agent_theme_mapping: self.core.style.agent_theme_mapping,
            terminal: self.core.style.terminal,
            plugin_terminal: self.core.style.plugin_terminal,
            application: self.core.style.application,
            ..mode_info.style
        };
        self.core.mode_info.insert(client_id, mode_info.clone());
        for tab in self.core.tabs.values_mut() {
            tab.change_mode_info(mode_info.clone(), client_id);
            tab.mark_active_pane_for_rerender(client_id);
            tab.update_input_modes()?;
        }
        self.update_background_modes(client_id, &mode_info)?;
        // Passthrough updates the dimming and shortcut hints in the new mode. Publish it
        // after the mode update so the original ModeInfo cannot overwrite those hints.
        if browser_owned_input != self.notification_browser_owns_input(client_id)
            && let Some(pane_id) = self.get_active_pane_id(&client_id)
            && self.nested.passthrough_panes.contains_key(&client_id)
                != self.should_route_keys_to_pane(client_id, pane_id)
        {
            self.report_key_passthrough_state(client_id, pane_id, pane_id);
        }
        Ok(())
    }
    // Keep the client's mode in sync with the pane it just focused: entering a scrolled pane
    // switches to Scroll so its position is navigable, leaving it
    // returns to the default mode. Only the default<->Scroll pair is touched (Normal by
    // default, Locked under unlock-first), so a client in another mode (Pane, Tab, Search,
    // ...) is never pulled out of it.
    pub(super) fn sync_scroll_mode_on_focus(&mut self, client_id: ClientId) -> Result<()> {
        if self.core.restoring_attachment_mode == Some(client_id)
            || self.core.focus_before_web_mutation.contains_key(&client_id)
            || self.palette.palette_owns_input(client_id)
            || self.permissions.permission_modal_open(client_id)
        {
            return Ok(());
        }
        let Some(mode_info) = self.core.mode_info.get(&client_id) else {
            return Ok(());
        };
        let default_mode = mode_info
            .base_mode
            .unwrap_or_else(|| self.base_input_mode());
        if default_mode == InputMode::Scroll {
            return Ok(());
        }
        // A second viewport change can precede the server's first reply.
        let current_mode = self
            .core
            .pending_scroll_modes
            .get(&client_id)
            .and_then(|pending| pending.back())
            .copied()
            .unwrap_or(mode_info.mode);
        let active_pane_is_scrolled = self.active_pane_is_scrolled(client_id);
        let new_mode = match (current_mode, active_pane_is_scrolled) {
            (mode, true) if mode == default_mode => InputMode::Scroll,
            (InputMode::Scroll, false) => default_mode,
            _ => return Ok(()),
        };
        // Route through the server like SwitchToMode does, so the client's authoritative
        // input mode (current_input_modes, used for keybind resolution) is updated and not
        // just the mode_info used for rendering. A direct change_mode() would desync the two:
        // the status line would show Scroll while keys still resolved in the old mode.
        self.core
            .bus
            .senders
            .send_to_server(ServerInstruction::ChangeMode(client_id, new_mode, None))
            .with_context(|| {
                format!("failed to sync scroll mode on focus for client {client_id}")
            })?;
        self.core
            .pending_scroll_modes
            .entry(client_id)
            .or_default()
            .push_back(new_mode);
        Ok(())
    }

    // A floating focus cycle can move several clients, and a wheel event can
    // scroll a pane focused by a different client. Leave unchanged views alone.
    pub(super) fn scroll_viewers(&self) -> Vec<(ClientId, Option<PaneId>, bool)> {
        self.core
            .active_tab_ids
            .keys()
            .map(|&client| {
                (
                    client,
                    self.active_pane_id(client),
                    self.active_pane_is_scrolled(client),
                )
            })
            .collect()
    }

    pub(super) fn sync_changed_viewers(
        &mut self,
        before: Vec<(ClientId, Option<PaneId>, bool)>,
    ) -> Result<()> {
        for (client, old, scrolled) in before {
            let new = self.active_pane_id(client);
            if old != new {
                // Hover focus can change without a session report. A queued
                // menu callback must not act on the newly focused pane.
                self.menus.menu_choices.remove(&client);
                if let (Some(old), Some(new)) = (old, new) {
                    self.report_key_passthrough_state(client, old, new);
                }
            } else if self.active_pane_is_scrolled(client) == scrolled {
                continue;
            }
            self.sync_scroll_mode_on_focus(client)?;
        }
        Ok(())
    }
    // Whether the client's currently focused pane is scrolled.
    pub(super) fn active_pane_is_scrolled(&self, client_id: ClientId) -> bool {
        self.get_active_tab(client_id)
            .map(|tab| tab.active_pane_is_scrolled(client_id))
            .unwrap_or(false)
    }
    pub(super) fn sync_scroll_mode_if_scroll_changed(
        &mut self,
        client_id: ClientId,
        was_scrolled: bool,
    ) -> Result<()> {
        if self.active_pane_is_scrolled(client_id) == was_scrolled {
            return Ok(());
        }
        if let Some(id) = self.active_pane_id(client_id) {
            self.sync_scroll_mode_for_pane_id(id)?;
        }
        Ok(())
    }
    // Sync the scroll mode for every connected client currently focused on `pane_id`, used when
    // a pane's scroll position changed by pane id rather than by the acting client's own focus
    // (e.g. ScrollUpInPaneId, used by plugins).
    pub(super) fn sync_scroll_mode_for_pane_id(&mut self, pane_id: PaneId) -> Result<()> {
        let client_ids: Vec<ClientId> = self.core.active_tab_ids.keys().copied().collect();
        for client_id in client_ids {
            if self.active_pane_id(client_id) == Some(pane_id) {
                self.sync_scroll_mode_on_focus(client_id)?;
            }
        }
        Ok(())
    }
    pub fn change_mode_for_all_clients(&mut self, new_mode: InputMode) -> Result<()> {
        let err_context = || {
            format!(
                "failed to change input mode to {:?} for all clients",
                new_mode
            )
        };

        let connected_client_ids: Vec<ClientId> =
            self.core.active_tab_ids.keys().copied().collect();
        for client_id in connected_client_ids {
            let base_mode = self
                .core
                .mode_info
                .get(&client_id)
                .unwrap_or(&self.core.default_mode_info)
                .base_mode;
            self.change_mode(new_mode, base_mode, client_id)
                .with_context(err_context)?;
        }
        Ok(())
    }
    /// Collect plugin IDs that should receive a broadcast event for a given client.
    /// Returns plugin IDs from the client's active tab plus background plugins
    /// subscribed to the given event type.
    pub(super) fn targeted_plugin_ids(
        &self,
        client_id: ClientId,
        event_type: EventType,
    ) -> Vec<PluginId> {
        let mut plugin_ids = Vec::new();
        // Active-tab plugins
        if let Some(active_tab_id) = self.core.active_tab_ids.get(&client_id)
            && let Some(tab) = self.core.tabs.get(active_tab_id)
        {
            plugin_ids.extend(tab.get_plugin_ids_including_suppressed());
        }
        // An overlay follows the client between tabs under its own steam - agent moves itself on
        // `TabUpdate` - so a client's active tab is not necessarily where the overlay is right
        // now, and the active-tab walk above would leave it deaf to the very event it moves on.
        //
        // **The two state events only.** Those two are what an
        // overlay acts on from a tab nobody is looking at: `TabUpdate` is what it moves on, and
        // `PaneUpdate` is how it learns it was hidden or revealed. An input event is one client's
        // keystroke on one tab, and handing it to an overlay sitting somewhere else would have it
        // clear or otherwise mutate its UI on behalf of input the user never sent it - a
        // background overlay subscribed to `InputReceived` would hear every other tab's typing.
        // An overlay on the client's *active* tab is untouched by this: `Tab::get_plugin_ids`
        // already walks `overlay_panes`, hidden ones included, so it keeps the ordinary routing
        // for every event type.
        if matches!(event_type, EventType::TabUpdate | EventType::PaneUpdate) {
            for tab in self.core.tabs.values() {
                // Retained pane-tab children keep their state subscriptions while hidden.
                for plugin_id in tab.overlay_plugin_ids().into_iter().chain(
                    tab.pane_tabs_infos()
                        .flat_map(|tabs| tabs.tabs.into_iter().filter_map(|slot| slot.plugin_id)),
                ) {
                    if !plugin_ids.contains(&plugin_id) {
                        plugin_ids.push(plugin_id);
                    }
                }
            }
        }
        // Background plugins subscribed to this event type
        for ((bg_pid, bg_cid), subs) in &self.core.background_plugin_subscriptions {
            if subs.contains(&event_type) && *bg_cid == client_id && !plugin_ids.contains(bg_pid) {
                plugin_ids.push(*bg_pid);
            }
        }
        for (id, owner) in self.core.tabs.values().flat_map(|tab| tab.owned_tooltips()) {
            if owner != client_id || !self.core.active_tab_ids.contains_key(&client_id) {
                plugin_ids.retain(|p| *p != id);
            } else if event_type == EventType::TabUpdate && !plugin_ids.contains(&id) {
                plugin_ids.push(id);
            }
        }
        plugin_ids
    }
    /// Send a client's mode info to its background plugins that subscribed to `ModeUpdate`.
    pub(super) fn update_background_modes(
        &self,
        client_id: ClientId,
        mode_info: &ModeInfo,
    ) -> Result<()> {
        let subscribers = self.core.background_plugin_subscriptions.iter().filter_map(
            |(&(id, owner), events)| {
                (owner == client_id && events.contains(&EventType::ModeUpdate)).then_some(id)
            },
        );
        self.send_background_modes(client_id, mode_info, subscribers)
    }

    pub(super) fn send_background_modes(
        &self,
        client_id: ClientId,
        mode_info: &ModeInfo,
        subscribers: impl IntoIterator<Item = PluginId>,
    ) -> Result<()> {
        let updates: Vec<_> = subscribers
            .into_iter()
            .map(|plugin_id| {
                // A background plugin has no row of its own to avoid a cutout in.
                let mode = ModeInfo {
                    top_cutout: None,
                    ..mode_info.clone()
                };
                (Some(plugin_id), Some(client_id), Event::ModeUpdate(mode))
            })
            .collect();
        if !updates.is_empty() {
            self.core
                .bus
                .senders
                .send_to_plugin(PluginInstruction::Update(updates))
                .context("failed to update background plugins with mode info")?;
        }
        Ok(())
    }
    /// Broadcast a ModeUpdate event to active-tab plugins and subscribed background plugins.
    pub fn broadcast_mode_update(
        &mut self,
        mode_info: ModeInfo,
        target_client_id: Option<ClientId>,
    ) -> Result<()> {
        let mut plugin_updates = vec![];
        let client_ids: Vec<ClientId> = if let Some(cid) = target_client_id {
            vec![cid]
        } else {
            self.core.active_tab_ids.keys().copied().collect()
        };
        for client_id in client_ids {
            let plugin_ids = self.targeted_plugin_ids(client_id, EventType::ModeUpdate);
            let active_tab = self
                .core
                .active_tab_ids
                .get(&client_id)
                .and_then(|tab_id| self.core.tabs.get(tab_id));
            for plugin_id in plugin_ids {
                // Each plugin sees only the cutout in its own first row, as from
                // `Tab::update_input_modes`.
                let mode_info = ModeInfo {
                    top_cutout: active_tab
                        .and_then(|tab| tab.plugin_top_cutout(plugin_id, client_id)),
                    ..mode_info.clone()
                };
                plugin_updates.push((
                    Some(plugin_id),
                    Some(client_id),
                    Event::ModeUpdate(mode_info),
                ));
            }
        }
        if !plugin_updates.is_empty() {
            self.core
                .bus
                .senders
                .send_to_plugin(PluginInstruction::Update(plugin_updates))
                .context("failed to broadcast mode update")?;
        }
        Ok(())
    }
}
