use yinz_command_palette::command_palette::escape_literal;
#[path = "palette_agents.rs"]
pub(super) mod agents;
#[path = "palette_history.rs"]
pub(super) mod history;
#[path = "palette_plugins.rs"]
pub(super) mod plugins;

#[path = "palette_themes.rs"]
pub(super) mod themes;

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};
use yinz_bus::command_palette::{HistoryAction, ResumeScope};
use yinz_bus::screen::ScreenInstruction;
use yinz_bus::ServerInstruction;
use yinz_runtime::errors::prelude::*;
use yinz_types::data::{InputMode, KeybindsVec, NewPanePlacement, PaneId, PaneInfo};
use yinz_types::geometry::Direction;
use yinz_types::input::actions::Action;
use yinz_types::input::command::{ProjectDirectory, RunCommand, RunCommandAction, TerminalAction};
use yinz_types::input::keybinds::shortcut_for_action;
use yinz_types::internal_ids::{SessionName, TabId, TabNumber};
use yinz_types::keys::KeyWithModifier;
use yinz_types::mouse::{MouseEvent, MouseEventType};
use yinz_types::pane_size::Viewport;
use yinz_types::position::Position;

use super::Screen;
use crate::output::{Output, TranslucentOverlayBacking};
use crate::panes::terminal_pane::{BRACKETED_PASTE_BEGIN, BRACKETED_PASTE_END};
use crate::ui::command_palette::{
    CommandPalette, CommandPaletteLayout, Entry, EntryKind, Field, Form, FormAction, Outcome,
    PageId, PaletteSelection,
};
use crate::ui::damage::CellRect;
use crate::ClientId;

/// Why a click beside the palette did not close it.
const UNSAVED_CHANGES: &str = "This page has unsaved changes · Esc to go back";
/// The second press of a double click comes within this time. It must not act on the page that
/// the first one opened.
const DOUBLE_CLICK: Duration = Duration::from_millis(500);
/// The button that saves a theme permanently has the ID of the theme behind this.
const SAVE_THEME: &str = "save:";

#[derive(Default)]
pub(super) struct CommandPaletteController {
    peer_scan: u64,
    pending_agents: HashMap<ClientId, history::PendingAgents>,
    command_palettes: HashMap<ClientId, CommandPaletteState>,
    command_palette_mouse_captures: HashSet<ClientId>,
    palette_providers: plugins::Registry,
    theme_preview: Option<themes::Preview>,
    client_projects: HashMap<ClientId, ClientProject>,
}

impl CommandPaletteController {
    pub(super) fn on_client_added(&mut self, client: ClientId) {
        self.pending_agents.entry(client).or_default();
    }

    pub(super) fn note_peer_scan(&mut self) {
        self.peer_scan += 1;
    }

    pub(super) fn has_open_palettes(&self) -> bool {
        !self.command_palettes.is_empty()
    }

    pub(super) fn input_clients(&self) -> impl Iterator<Item = ClientId> + '_ {
        self.command_palettes
            .iter()
            .filter_map(|(&client, state)| (!state.suspended).then_some(client))
    }

    pub(super) fn take_mouse_capture(&mut self, client: ClientId) -> bool {
        self.command_palette_mouse_captures.remove(&client)
    }
}

#[cfg(test)]
impl CommandPaletteController {
    pub(super) fn palettes(&self) -> &HashMap<ClientId, CommandPaletteState> {
        &self.command_palettes
    }

    pub(super) fn state_mut(&mut self, client: ClientId) -> &mut CommandPaletteState {
        self.command_palettes.get_mut(&client).unwrap()
    }

    pub(super) fn client_projects(&self) -> &HashMap<ClientId, ClientProject> {
        &self.client_projects
    }

    pub(super) fn has_mouse_capture(&self, client: ClientId) -> bool {
        self.command_palette_mouse_captures.contains(&client)
    }
}

pub(super) struct CommandPaletteState {
    widget: CommandPalette,
    selection: PaletteSelection,
    /// The page that the last click was on, while that click can still open another one.
    clicked: Option<PageId>,
    /// When a click opened the page on screen.
    opened_by_click: Option<Instant>,
    suspended: bool,
    plugins: plugins::State,
    agents: agents::State,
    context: PaletteContext,
    actions: HashMap<String, Builtin>,
    warp_source: Option<SessionName>,
    painted: Option<CellRect>,
    backing: TranslucentOverlayBacking,
    watcher_backing: TranslucentOverlayBacking,
    backing_style: yinz_types::style::Style,
    quota_image: Option<crate::ui::command_palette::QuotaImage>,
    quota_view: u64,
    shortcut_keybinds: KeybindsVec,
    shortcuts: HashMap<String, CachedShortcut>,
    #[cfg(test)]
    pub(super) shortcut_lookups: usize,
    #[cfg(test)]
    pub(super) shortcut_keymap_filters: usize,
}

impl CommandPaletteState {
    pub(super) fn set_suspended(&mut self, suspended: bool) {
        self.suspended = suspended;
        self.selection.clear();
    }

    /// Say in the open palette why the action `label` failed. Only a palette that is closed or
    /// hidden needs a notification instead.
    pub(super) fn show_failure(&mut self, label: &str, error: &str) {
        self.widget.set_error(format!("{label}: {error}"));
    }

    /// Notice at `now` that the last click opened a page. Its rows can come much later than
    /// the click.
    fn note_page(&mut self, now: Instant) {
        if self
            .clicked
            .take_if(|page| *page != self.widget.page())
            .is_some()
        {
            self.opened_by_click = Some(now);
        }
    }

    /// Whether a click at `now` can still belong to the one that opened the page.
    fn repeats_click(&mut self, now: Instant) -> bool {
        self.note_page(now);
        self.opened_by_click
            .is_some_and(|opened| now.saturating_duration_since(opened) < DOUBLE_CLICK)
    }

    /// Return an open palette to a new root for an action that opens one of its views.
    fn restart(&mut self) {
        self.agents.cancel();
        self.set_suspended(false);
        self.plugins.end_launch();
        self.widget = CommandPalette::default();
    }

    fn open_picker(&mut self, kind: EntryKind) {
        if kind == EntryKind::Agent {
            self.agents.list_positions = None;
        }
        self.widget.open_picker(kind);
    }
}

#[cfg(test)]
impl CommandPaletteState {
    pub(super) fn widget(&self) -> &CommandPalette {
        &self.widget
    }

    pub(super) fn widget_mut(&mut self) -> &mut CommandPalette {
        &mut self.widget
    }
}

struct PaletteContext {
    tab_id: TabId,
    pane_id: PaneId,
    current_project: Option<String>,
}

#[derive(Default)]
pub(super) struct ClientProject {
    pub(super) current: Option<String>,
    focused: Option<PaneId>,
    focused_project: Option<String>,
}

struct CachedShortcut {
    original: Option<Action>,
    target: Option<Action>,
    hint: String,
}

fn pane_label(pane: &PaneInfo) -> String {
    let id = match pane.id {
        PaneId::Terminal(id) => id.to_string(),
        PaneId::Plugin(_) => pane.id.to_string(),
    };
    format!(
        "[{id}] {}",
        pane.display_title.as_deref().unwrap_or(&pane.title)
    )
}

impl Screen {
    pub(super) fn reconcile_project_contexts(&mut self) {
        for client in self.core.active_tab_ids.keys().copied().collect::<Vec<_>>() {
            let focused = self.get_active_pane_id(&client);
            let project = focused
                .and_then(|pane| self.core.pane_projects.get(&pane))
                .cloned();
            let state = self.palette.client_projects.entry(client).or_default();
            if (state.focused != focused || state.focused_project != project) && project.is_some() {
                if state.current != project
                    && let Some(name) = &project
                {
                    self.core.last_project.remember(name);
                }
                state.current.clone_from(&project);
            }
            if state
                .current
                .as_ref()
                .is_none_or(|name| !self.core.projects.contains(name))
            {
                state.current = project.clone().or_else(|| {
                    self.core
                        .last_project
                        .name()
                        .filter(|name| self.core.projects.contains(*name))
                        .cloned()
                        .or_else(|| self.core.projects.first().cloned())
                });
            }
            state.focused = focused;
            state.focused_project = project;
        }
    }

    pub(crate) fn toggle_command_palette(&mut self, client_id: ClientId) {
        if self.permissions.permission_modal_open(client_id) {
            return;
        }
        if self.close_command_palette(client_id) {
            return;
        }
        if self.create_command_palette(client_id) {
            self.palette
                .refresh_plugin_palette(&self.core, client_id, false);
        }
    }

    /// Open a closed palette without asking any provider for its actions. Returns whether it
    /// opened.
    fn create_command_palette(&mut self, client_id: ClientId) -> bool {
        let Some(tab_id) = self.core.active_tab_ids.get(&client_id).copied() else {
            return false;
        };
        let Some(pane_id) = self.get_active_pane_id(&client_id) else {
            return false;
        };
        let Some(source) = self
            .core
            .tabs
            .get(&tab_id)
            .and_then(|tab| tab.pane_infos().into_iter().find(|pane| pane.id == pane_id))
        else {
            return false;
        };
        self.close_context_menu(client_id);
        if let Some(tab) = self.core.tabs.get_mut(&tab_id) {
            self.palette
                .palette_providers
                .hold_status_bar_modes(tab, client_id);
        }
        self.core
            .bus
            .senders
            .send_to_server(ServerInstruction::SetCommandPaletteOpen(client_id, true))
            .context("failed to lock input when opening command palette")
            .non_fatal();
        self.palette.command_palettes.insert(
            client_id,
            CommandPaletteState {
                widget: CommandPalette::default(),
                selection: PaletteSelection::default(),
                clicked: None,
                opened_by_click: None,
                suspended: false,
                plugins: plugins::State::default(),
                agents: agents::State::new(source, self.core.terminal_source(pane_id)),
                context: PaletteContext {
                    tab_id,
                    pane_id,
                    current_project: None,
                },
                actions: HashMap::new(),
                warp_source: None,
                painted: None,
                backing: TranslucentOverlayBacking::default(),
                watcher_backing: TranslucentOverlayBacking::default(),
                backing_style: self.core.style,
                quota_image: None,
                quota_view: 0,
                shortcut_keybinds: Vec::new(),
                shortcuts: HashMap::new(),
                #[cfg(test)]
                shortcut_lookups: 0,
                #[cfg(test)]
                shortcut_keymap_filters: 0,
            },
        );
        self.refresh_command_palettes();
        self.schedule_palette_agent_labels_tick(client_id);
        self.palette.open_plugin_palette(client_id);
        if self.palette.command_palettes.len() == 1 {
            self.core
                .bus
                .senders
                .send_to_background_jobs(
                    yinz_bus::background_jobs::BackgroundJob::WatchCommandPaletteSessions(true),
                )
                .non_fatal();
        }
        true
    }

    pub(crate) fn open_agents(&mut self, client_id: ClientId) {
        if self.permissions.permission_modal_open(client_id) {
            return;
        }
        self.cancel_theme_preview(client_id);
        if !self.palette.command_palette_is_open(client_id) {
            self.toggle_command_palette(client_id);
        }
        if let Some(state) = self.palette.command_palettes.get_mut(&client_id) {
            state.restart();
            state.open_picker(EntryKind::Agent);
        }
        self.refresh_command_palettes();
        if let Some(state) = self.palette.command_palettes.get_mut(&client_id)
            && let Some(id) = state
                .widget
                .agent_presentations()
                .iter()
                .find_map(|(id, agent)| agent.focused.then(|| id.clone()))
        {
            state.widget.select_id(&id);
        }
        self.palette
            .refresh_plugin_palette(&self.core, client_id, false);
    }

    /// Open the palette at the session plugin's list, replacing whatever an open palette shows.
    /// The error says why no palette is open for the client.
    pub(crate) fn open_sessions(&mut self, client_id: ClientId) -> Result<(), &'static str> {
        if self.permissions.permission_modal_open(client_id) {
            return Err(
                "Cannot open the session list: a plugin permission request is open. \
                 Answer it first.",
            );
        }
        self.cancel_theme_preview(client_id);
        if !self.palette.command_palette_is_open(client_id)
            && !self.create_command_palette(client_id)
        {
            return Err(if self.has_no_client_to_act_for(client_id) {
                "Cannot open the session list: no client is attached to this session."
            } else {
                "Cannot open the session list: the client has no active pane."
            });
        }
        if let Some(state) = self.palette.command_palettes.get_mut(&client_id) {
            state.restart();
        }
        self.palette.launch_sessions(&self.core, client_id);
        Ok(())
    }

    pub(crate) fn close_command_palette(&mut self, client_id: ClientId) -> bool {
        self.take_command_palette(client_id).is_some()
    }

    fn take_command_palette(&mut self, client_id: ClientId) -> Option<CommandPaletteState> {
        self.palette.take_command_palette(&mut self.core, client_id)
    }

    pub(super) fn dismiss_stale_command_palettes(&mut self) {
        let stale: Vec<_> = self
            .palette
            .command_palettes
            .iter()
            .filter(|(client, state)| {
                self.core.active_tab_ids.get(client) != Some(&state.context.tab_id)
            })
            .map(|(client, _)| *client)
            .collect();
        for client in stale {
            self.close_command_palette(client);
        }
    }

    pub(super) fn command_palette_surface(&self, client_id: ClientId) -> Option<Viewport> {
        if self
            .palette
            .command_palettes
            .get(&client_id)
            .is_some_and(|s| s.suspended)
        {
            return None;
        }
        let tab_id = *self.core.active_tab_ids.get(&client_id)?;
        let mut surface = self.tab_surface(tab_id)?;
        if let Some(size) = self.core.client_sizes.get(&client_id) {
            surface.cols = surface.cols.min(size.cols);
            surface.rows = surface.rows.min(size.rows);
        }
        Some(surface)
    }

    /// This check runs before keybindings, plugin intercepts, writes, and paste delivery.
    pub(crate) fn command_palette_handles_input(
        &mut self,
        key: &Option<KeyWithModifier>,
        bytes: &[u8],
        toggle: bool,
        client_id: ClientId,
    ) -> bool {
        if self.permission_modal_input(key, client_id) {
            return true;
        }
        let copy_key = !toggle
            && key.as_ref().is_some_and(|key| {
                self.core.mode_info.get(&client_id).is_some_and(|mode| {
                    let binding_for_mode = |input_mode| {
                        mode.keybinds
                            .iter()
                            .filter(|(mode, _)| *mode == input_mode)
                            .flat_map(|(_, bindings)| bindings)
                            .find(|(binding, _)| binding == key)
                    };
                    binding_for_mode(mode.mode)
                        .or_else(|| {
                            // Opening the palette forces Locked mode. Keep Normal-mode
                            // Copy shortcuts available unless Locked explicitly binds the key.
                            if mode.mode == InputMode::Locked {
                                binding_for_mode(InputMode::Normal)
                            } else {
                                None
                            }
                        })
                        .is_some_and(|(_, actions)| actions.contains(&Action::Copy))
                })
            });
        if copy_key
            && self.palette.palette_owns_input(client_id)
            && self
                .palette
                .command_palettes
                .get(&client_id)
                .is_some_and(|state| state.selection.selected_text().is_some())
        {
            self.copy_selection(client_id).non_fatal();
            return true;
        }
        let Some(state) = self.palette.command_palettes.get_mut(&client_id) else {
            return false;
        };
        if state.suspended {
            return false;
        }
        state.selection.clear();
        state.clicked = None;
        self.apply_palette_input(client_id, |widget| {
            if toggle {
                Outcome::Dismiss
            } else if let Some(key) = key {
                widget.handle_key(key.clone())
            } else {
                // Explicit writes can still include bracketed-paste markers.
                if !matches!(bytes, BRACKETED_PASTE_BEGIN | BRACKETED_PASTE_END) {
                    widget.insert_text(&String::from_utf8_lossy(bytes));
                }
                Outcome::None
            }
        });
        self.forget_agent_escapes_for(client_id);
        self.render().non_fatal();
        true
    }

    /// Give the widget input, and follow the page or the query it changes to.
    pub(super) fn apply_palette_input(
        &mut self,
        client_id: ClientId,
        input: impl FnOnce(&mut CommandPalette) -> Outcome,
    ) {
        let Some(state) = self.palette.command_palettes.get_mut(&client_id) else {
            return;
        };
        state.agents.save_form(&state.widget);
        let before = (
            state.widget.view(),
            state.widget.query().to_owned(),
            state.widget.is_root(),
        );
        let outcome = input(&mut state.widget);
        if state.widget.view() < before.0 {
            state.agents.discard_view(before.0);
        }
        let changed = before
            != (
                state.widget.view(),
                state.widget.query().to_owned(),
                state.widget.is_root(),
            );
        let query_changed = before.1 != state.widget.query();
        let history_query_changed = query_changed && before.0 == state.widget.view();
        if changed {
            self.refresh_palette_history(client_id, history_query_changed);
            self.palette
                .refresh_plugin_palette(&self.core, client_id, query_changed);
            self.refresh_prompt_picker(client_id);
        }
        self.handle_palette_outcome(client_id, outcome);
        self.refresh_theme_preview(client_id);
    }

    fn click_palette(
        &mut self,
        client_id: ClientId,
        layout: &CommandPaletteLayout,
        position: Position,
    ) {
        let Some(state) = self.palette.command_palettes.get_mut(&client_id) else {
            return;
        };
        if !state.widget.busy() {
            state.clicked = Some(state.widget.page());
            self.apply_palette_input(client_id, |widget| widget.click(layout, position));
        }
    }

    pub(crate) fn command_palette_handles_mouse(
        &mut self,
        event: &MouseEvent,
        client_id: ClientId,
    ) -> bool {
        if self
            .palette
            .command_palette_mouse_captures
            .contains(&client_id)
        {
            if event.event_type == MouseEventType::Release {
                self.palette
                    .command_palette_mouse_captures
                    .remove(&client_id);
            }
            return true;
        }
        let Some(surface) = self.command_palette_surface(client_id) else {
            if event.event_type == MouseEventType::Release
                && let Some(state) = self.palette.command_palettes.get_mut(&client_id)
            {
                state.selection.release(event.position);
            }
            return self.palette.palette_owns_input(client_id);
        };
        let now = self.frame_now();
        let Some(state) = self.palette.command_palettes.get_mut(&client_id) else {
            return false;
        };
        if event.event_type == MouseEventType::Motion && !state.selection.captures_mouse() {
            return true;
        }
        let mut layout = state
            .widget
            .layout_with_arrow_fonts(surface, self.core.arrow_fonts);
        if state.quota_image.is_some() && state.quota_view == state.widget.view() {
            layout.use_quota_image();
        }
        let chunks = state.widget.chunks(&layout, &self.core.style);
        state
            .selection
            .reconcile(&layout, state.widget.view(), &chunks);
        if event.wheel_up || event.wheel_down {
            state.selection.clear();
            state.widget.scroll(event.wheel_down);
            self.refresh_theme_preview(client_id);
            self.render().non_fatal();
            return true;
        }
        // The page can be smaller than the one before it, so the second press can be beside it.
        if event.event_type != MouseEventType::Motion && state.repeats_click(now) {
            if event.event_type == MouseEventType::Release {
                state.selection.release(event.position);
            }
            return true;
        }
        if event.event_type == MouseEventType::Press && (event.left || event.right || event.middle)
        {
            let inside = usize::try_from(event.position.line())
                .ok()
                .is_some_and(|y| layout.rect.contains(event.position.column(), y));
            if !inside {
                if !state.widget.holds_edits() {
                    self.close_command_palette(client_id);
                } else if !state.widget.busy() {
                    state.selection.clear();
                    state.widget.set_notice(UNSAVED_CHANGES.into());
                }
                self.palette
                    .command_palette_mouse_captures
                    .insert(client_id);
            } else if event.left {
                if state.widget.mouse_control(&layout, event.position) {
                    state.selection.capture_control();
                    self.click_palette(client_id, &layout, event.position);
                } else {
                    state
                        .selection
                        .start(&layout, state.widget.view(), &chunks, event.position);
                }
                if !self.palette.command_palettes.contains_key(&client_id) {
                    self.palette
                        .command_palette_mouse_captures
                        .insert(client_id);
                }
            }
            self.refresh_theme_preview(client_id);
            self.render().non_fatal();
        } else if event.event_type == MouseEventType::Motion
            && event.left
            && state.selection.captures_mouse()
        {
            state.selection.extend(event.position);
            self.render().non_fatal();
        } else if event.event_type == MouseEventType::Release && state.selection.captures_mouse() {
            let click = state.selection.release(event.position);
            if let Some(position) = click {
                self.click_palette(client_id, &layout, position);
            } else if self.core.copy_options.copy_on_select {
                self.copy_selection(client_id).non_fatal();
            }
            self.refresh_theme_preview(client_id);
            self.render().non_fatal();
        }
        true
    }

    pub(super) fn copy_palette_selection(&mut self, client_id: ClientId) -> bool {
        let Some(surface) = self.command_palette_surface(client_id) else {
            return false;
        };
        let Some(state) = self.palette.command_palettes.get_mut(&client_id) else {
            return false;
        };
        let mut layout = state
            .widget
            .layout_with_arrow_fonts(surface, self.core.arrow_fonts);
        if state.quota_image.is_some() && state.quota_view == state.widget.view() {
            layout.use_quota_image();
        }
        let chunks = state.widget.chunks(&layout, &self.core.style);
        state
            .selection
            .reconcile(&layout, state.widget.view(), &chunks);
        let text = state.selection.selected_text();
        let tab_id = state.context.tab_id;
        if let Some(text) = text
            && let Some(tab) = self.core.tabs.get(&tab_id)
        {
            tab.copy_text_to_clipboard(&text).non_fatal();
        }
        true
    }

    pub(super) fn prepare_command_palette_render(&mut self) {
        self.palette
            .remove_unavailable_palette_providers(&self.core);
        self.refresh_command_palettes();
        self.refresh_palette_history_titles();
        // Surfaces come from the screen; laying a palette out then updates its paging memo.
        let surfaces: Vec<_> = self
            .palette
            .command_palettes
            .keys()
            .filter_map(|client| Some((*client, self.command_palette_surface(*client)?)))
            .collect();
        let now = self.frame_now();
        for (client, surface) in surfaces {
            let Some(state) = self.palette.command_palettes.get_mut(&client) else {
                continue;
            };
            state.note_page(now);
            let rect = state
                .widget
                .layout_with_arrow_fonts(surface, self.core.arrow_fonts)
                .rect;
            let geometry_changed = state
                .painted
                .replace(rect)
                .is_some_and(|previous| previous != rect);
            if state.backing_style != self.core.style {
                state.backing = TranslucentOverlayBacking::default();
                state.watcher_backing = TranslucentOverlayBacking::default();
                state.backing_style = self.core.style;
            }
            let mut needs_backing = state.backing.prepare(
                rect,
                self.core.background_opacity,
                *self.core.terminal_emulator_colors.borrow(),
                self.core.style.colors.text_unselected.background,
                &self.core.terminal_emulator_color_codes.borrow(),
            );
            if self.core.followed_client_id == Some(client) && !self.core.watcher_clients.is_empty()
            {
                needs_backing |= state.watcher_backing.prepare(
                    rect,
                    self.core.background_opacity,
                    *self.core.terminal_emulator_colors.borrow(),
                    self.core.style.colors.text_unselected.background,
                    &self.core.terminal_emulator_color_codes.borrow(),
                );
            }
            if let Some(tab) = self.core.tabs.get_mut(&state.context.tab_id) {
                if geometry_changed {
                    tab.set_should_clear_display_before_rendering();
                    tab.set_force_render();
                } else if needs_backing {
                    tab.force_render_panes_intersecting(&[rect]);
                }
            }
        }
    }

    /// Called after pane cursors: the palette's input cursor is the final instruction.
    pub(super) fn render_command_palettes(
        &mut self,
        output: &mut Output,
        clients: impl Iterator<Item = ClientId>,
        watcher: bool,
    ) -> Result<()> {
        for client in clients {
            let Some(surface) = self.command_palette_surface(client) else {
                continue;
            };
            let native_geometry = self
                .core
                .native_render_clients
                .get(&client)
                .filter(|s| s.negotiated)
                .and_then(|_| {
                    self.core
                        .active_tab_ids
                        .get(&client)
                        .and_then(|id| self.core.tabs.get(id))
                })
                .map(|tab| tab.native_geometry(client));
            let owns_input = self.palette.palette_owns_input(client);
            let Some(state) = self.palette.command_palettes.get_mut(&client) else {
                continue;
            };
            let mut layout = state
                .widget
                .layout_with_arrow_fonts(surface, self.core.arrow_fonts);
            let cell = if !watcher
                && self
                    .core
                    .kitty_host_capabilities
                    .borrow()
                    .get(&client)
                    .copied()
                    .unwrap_or(false)
            {
                self.core
                    .client_cell_pixel_sizes
                    .get(&client)
                    .copied()
                    .flatten()
            } else {
                None
            };
            if state.quota_view != state.widget.view() {
                state.quota_image = None;
                state.quota_view = state.widget.view();
            }
            // The codec places rasters within one pane. Use the palette's text meter
            // when its tab-level placement crosses a pane frame.
            let cell = cell.filter(|_| {
                native_geometry.as_ref().is_none_or(|geometry| {
                    layout.quota_image().is_some_and(|quota| {
                        let rect = quota.rect;
                        u16::try_from(rect.x)
                            .ok()
                            .zip(u16::try_from(rect.y).ok())
                            .and_then(|(x, y)| geometry.content_pane_at(x, y))
                            .is_some_and(|pane| {
                                rect.x + rect.cols
                                    <= usize::from(pane.content_x())
                                        + usize::from(pane.content_cols())
                                    && rect.y + rect.rows
                                        <= usize::from(pane.content_y())
                                            + usize::from(pane.content_rows())
                            })
                    })
                })
            });
            let quota = if watcher {
                None
            } else {
                crate::ui::command_palette::QuotaImage::prepare(
                    &mut state.quota_image,
                    layout.quota_image(),
                    self.core.style,
                    cell,
                    self.core.kitty_image_store.clone(),
                )
                .context("preparing palette quota image")
                .unwrap_or_else(|error| {
                    Err::<(), _>(error).non_fatal();
                    None
                })
            };
            if quota.is_some() {
                layout.use_quota_image();
            }
            if layout.rect.is_empty() {
                continue;
            }
            let mut chunks = state.widget.chunks(&layout, &self.core.style);
            if !watcher {
                state
                    .selection
                    .reconcile(&layout, state.widget.view(), &chunks);
            }
            state.selection.highlight(&mut chunks, &self.core.style);
            let cursor = state
                .widget
                .cursor(&layout)
                .filter(|(x, y)| !output.cursor_is_covered_by_notification(*x, *y, client));
            output
                .add_translucent_overlay(
                    client,
                    layout.rect,
                    self.core.background_opacity,
                    chunks,
                    cursor,
                    *self.core.terminal_emulator_colors.borrow(),
                    self.core.style.colors.text_unselected.background,
                    &self.core.terminal_emulator_color_codes.borrow(),
                    if watcher {
                        &mut state.watcher_backing
                    } else {
                        &mut state.backing
                    },
                )
                .context("failed to render command palette")?;
            // Watchers get no native frames; their output is ANSI.
            if !watcher {
                state.widget.mark_drawn(&layout);
                output.add_native_popup(client, layout.rect, owns_input);
            }
            if let Some((quota, cell)) = quota.zip(cell) {
                output.add_overlay_kitty_image(client, state.context.pane_id, quota, cell);
            }
            if let Some((x, y)) = cursor {
                output.add_post_vte_instruction_to_client(
                    client,
                    &format!("\u{1b}[{};{}H\u{1b}[0m\u{1b}[2 q\u{1b}[?25h", y + 1, x + 1),
                );
                output.set_cursor_coordinates(client, x, y);
            } else {
                output.add_post_vte_instruction_to_client(client, "\u{1b}[?25l");
            }
        }
        Ok(())
    }
}

#[derive(Clone)]
enum Builtin {
    Theme(String),
    Inspect(history::LiveAgent),
    Archive(Option<ResumeScope>),
    AgentFilters,
    Agent(yinz_bus::command_palette::AgentAction),
    Action(Action),
    Picker(EntryKind),
    Project(String),
    Form(FormKind),
    WarpSource(SessionName, EntryKind),
    Warp(SessionName, WarpTarget),
}

#[derive(Clone)]
enum WarpTarget {
    Pane(PaneId),
    Tab(TabId),
    AllTabs,
}

#[derive(Clone, Copy)]
enum FormKind {
    NewPane,
    NewTab,
    RenameTabGroup(u32),
    CloseTabGroup(u32),
    RenamePane,
    RenameTab,
    ClosePane,
    CloseTab,
}

impl Screen {
    fn palette_entries(
        &self,
        pane_id: PaneId,
        tab_id: TabId,
        client: ClientId,
        state: &mut CommandPaletteState,
    ) -> Vec<(Entry, Builtin)> {
        use yinz_bus::command_palette::{AgentAction, AgentSpawn};
        use yinz_types::agent::control::AgentPlacement;
        use Action::*;
        let mut entries = Vec::new();
        let mut command = |id: &str, label: &str, aliases: &[&str], activation: Builtin| {
            entries.push((
                Entry {
                    id: id.into(),
                    label: label.into(),
                    shortcut: String::new(),
                    description: String::new(),
                    aliases: aliases.iter().map(|s| (*s).into()).collect(),
                    kind: EntryKind::Command,
                },
                activation,
            ));
        };
        command(
            "new-pane",
            "New pane",
            &["create terminal"],
            Builtin::Action(new_pane(
                None,
                None,
                None,
                self.core
                    .tabs
                    .get(&tab_id)
                    .is_some_and(|tab| tab.are_floating_panes_visible()),
            )),
        );
        command(
            "new-tab",
            "New tab",
            &["create tab"],
            Builtin::Action(new_tab(None, None)),
        );
        command(
            "switch-project",
            "Switch current project…",
            &["project context"],
            Builtin::Picker(EntryKind::Project),
        );
        let project_actions = [
            (
                "create-project",
                "Create new project…",
                "new init git repository folder",
                AgentAction::CreateProject,
            ),
            (
                "adopt-project",
                "Adopt existing project…",
                "remember project add existing folder directory repository",
                AgentAction::AdoptProject(None),
            ),
        ];
        for (id, label, alias, action) in &project_actions {
            command(id, label, &[alias], Builtin::Agent(action.clone()));
        }
        command(
            "agents",
            "Agents…",
            &["find live agents"],
            Builtin::Picker(EntryKind::Agent),
        );
        command(
            "archived-agents",
            "Archived agents…",
            &["history resume"],
            Builtin::Archive(None),
        );
        command(
            "resume-past-agent",
            "Resume past agent…",
            &[
                "resume agent",
                "search agent history",
                "continue conversation",
            ],
            Builtin::Archive(Some(ResumeScope::All)),
        );
        command(
            "resume-agent-by-worktree",
            "Resume agent by worktree…",
            &["resume past agent by directory", "checkout folder"],
            Builtin::Archive(Some(ResumeScope::Worktrees)),
        );
        command(
            "agent-filters",
            "Agent filters…",
            &["filter agents"],
            Builtin::AgentFilters,
        );
        command(
            "floating",
            "New floating pane",
            &["create floating terminal"],
            Builtin::Action(new_pane(None, None, None, true)),
        );
        command(
            "split-right",
            "Split right",
            &["vertical split"],
            Builtin::Action(new_pane(Some(Direction::Right), None, None, false)),
        );
        command(
            "split-down",
            "Split down",
            &["horizontal split"],
            Builtin::Action(new_pane(Some(Direction::Down), None, None, false)),
        );
        for (id, label, form) in [
            ("new-pane-form", "New pane…", FormKind::NewPane),
            ("new-tab-form", "New tab…", FormKind::NewTab),
            ("rename-pane", "Rename pane…", FormKind::RenamePane),
            ("rename-tab", "Rename tab…", FormKind::RenameTab),
            ("close-pane", "Close pane…", FormKind::ClosePane),
            ("close-tab", "Close tab…", FormKind::CloseTab),
        ] {
            command(id, label, &[], Builtin::Form(form));
        }
        if self.tab_groups_enabled() {
            command(
                "new-tab-group",
                "New tab group",
                &["create group workspace"],
                Builtin::Action(NewTabGroup),
            );
            command(
                "switch-tab-group",
                "Switch tab group…",
                &["workspace"],
                Builtin::Picker(EntryKind::TabGroup),
            );
            if let Some(group) = self.core.tab_group_ids.get(&tab_id) {
                command(
                    "rename-tab-group",
                    "Rename tab group…",
                    &[],
                    Builtin::Form(FormKind::RenameTabGroup(*group)),
                );
                command(
                    "close-tab-group",
                    "Close tab group…",
                    &[],
                    Builtin::Form(FormKind::CloseTabGroup(*group)),
                );
            }
        }
        for (id, label, action) in [
            (
                "fullscreen",
                "Fullscreen/restore pane",
                ToggleFocusFullscreenByPaneId { pane_id },
            ),
            (
                "float",
                "Float/embed pane",
                TogglePaneEmbedOrFloatingByPaneId { pane_id },
            ),
            (
                "floating-visible",
                "Show/hide floating panes",
                ToggleFloatingPanesByTabId { id: tab_id },
            ),
            ("move-pane-new", "Move pane to new tab", BreakPane),
            (
                "move-pane-previous",
                "Move pane to previous tab",
                BreakPaneLeft,
            ),
            ("move-pane-next", "Move pane to next tab", BreakPaneRight),
            (
                "move-tab-left",
                "Move tab left",
                MoveTabByTabId {
                    id: tab_id,
                    direction: Direction::Left,
                },
            ),
            (
                "move-tab-right",
                "Move tab right",
                MoveTabByTabId {
                    id: tab_id,
                    direction: Direction::Right,
                },
            ),
            ("detach", "Detach", Detach),
        ] {
            command(id, label, &[], Builtin::Action(action));
        }
        let offered_agents = yinz_agent_runtime::launch::offered();
        for kind in &offered_agents {
            let projects = |placement| {
                AgentAction::Projects(AgentSpawn {
                    kind: kind.clone(),
                    placement,
                })
            };
            for (suffix, label, aliases, action) in [
                (
                    "project",
                    format!("Spawn {kind} agent in project…"),
                    format!("{kind} project"),
                    projects(AgentPlacement::Automatic),
                ),
                (
                    "worktree",
                    format!("Spawn {kind} agent in worktree…"),
                    format!("{kind} worktree"),
                    AgentAction::Start {
                        spawn: AgentSpawn::automatic(kind),
                        project: state.context.current_project.clone(),
                    },
                ),
                (
                    "directory",
                    format!("Spawn {kind} agent in current directory"),
                    format!("{kind} current directory cwd"),
                    AgentAction::Current(AgentSpawn::automatic(kind)),
                ),
                (
                    "new-tab",
                    format!("Spawn {kind} agent in new tab…"),
                    format!("{kind} new tab"),
                    projects(AgentPlacement::NewTab(None)),
                ),
            ] {
                command(
                    &format!("agent:{kind}:{suffix}"),
                    &escape_literal(&label),
                    &[&aliases],
                    Builtin::Agent(action),
                );
            }
            if self.tab_groups_enabled() {
                command(
                    &format!("agent:{kind}:new-tab-group"),
                    &escape_literal(&format!("Spawn {kind} agent in new tab group…")),
                    &[&format!("{kind} new tab group")],
                    Builtin::Agent(projects(AgentPlacement::NewTabGroup)),
                );
            }
        }
        command(
            "agent:duplicate",
            "Duplicate focused agent",
            &["duplicate agent"],
            Builtin::Agent(AgentAction::Duplicate { kind: None }),
        );
        command(
            "agent:fork",
            "Fork focused agent…",
            &["fork agent"],
            Builtin::Agent(AgentAction::Fork),
        );
        command(
            "change-theme",
            "Change theme…",
            &["colors appearance"],
            Builtin::Picker(EntryKind::Theme),
        );
        for (id, label, kind) in [
            ("warp-tab", "Warp tab…", EntryKind::WarpTabSession),
            ("warp-pane", "Warp pane…", EntryKind::WarpPaneSession),
        ] {
            entries.push((
                Entry {
                    id: id.into(),
                    label: label.into(),
                    description: "Bring from another session into this session".into(),
                    shortcut: String::new(),
                    aliases: vec![],
                    kind: EntryKind::Command,
                },
                Builtin::Picker(kind),
            ));
        }
        for id in self
            .core
            .tab_groups
            .keys()
            .filter(|_| self.tab_groups_enabled())
        {
            entries.push((
                Entry {
                    id: format!("tab-group:{id}"),
                    label: escape_literal(&self.tab_group_name(*id).unwrap_or_default()),
                    description: if self.core.tab_group_ids.get(&tab_id) == Some(id) {
                        "Current".into()
                    } else {
                        String::new()
                    },
                    shortcut: String::new(),
                    aliases: vec![],
                    kind: EntryKind::TabGroup,
                },
                Builtin::Action(Action::SwitchTabGroup { id: *id }),
            ));
        }
        entries.extend(self.warp_palette_entries(state.warp_source.as_ref()));
        for name in &self.core.projects {
            let source = self
                .core
                .project_sources
                .get(name)
                .map(String::as_str)
                .unwrap_or_default();
            let description = if state.context.current_project.as_ref() == Some(name) {
                if source.is_empty() {
                    "Current".into()
                } else {
                    format!("Current · {source}")
                }
            } else {
                source.to_owned()
            };
            entries.push((
                Entry {
                    id: format!("project:{name}"),
                    label: escape_literal(name),
                    description: escape_literal(&description),
                    shortcut: String::new(),
                    aliases: vec![],
                    kind: EntryKind::Project,
                },
                Builtin::Project(name.clone()),
            ));
        }
        for (id, label, alias, action) in project_actions {
            entries.push((
                Entry {
                    id: format!("picker:{id}"),
                    label: label.into(),
                    description: String::new(),
                    shortcut: String::new(),
                    aliases: vec![alias.into()],
                    kind: EntryKind::Project,
                },
                Builtin::Agent(action),
            ));
        }
        let mut live = self.live_palette_agents();
        state.agents.refresh_labels(
            live.iter()
                .map(|agent| agent.label_source(agent.palette_id()))
                .collect(),
            client,
            &self.core.bus.senders,
        );
        for agent in &mut live {
            if let Some(labels) = state.agents.labels.get(&agent.palette_id()) {
                agent.apply_labels(labels);
            }
        }
        state.widget.set_agent_metadata(
            live.iter()
                .map(|a| (a.entry_id(), a.metadata.clone()))
                .collect(),
        );
        let focused_pane = self.get_active_pane_id(&client);
        state.widget.set_agent_presentations(
            live.iter()
                .filter_map(|agent| {
                    agent.presentation().map(|mut presentation| {
                        presentation.peer_session =
                            (!agent.current_session).then(|| agent.session.to_string());
                        presentation.focused = agent.session == self.core.session_name
                            && Some(agent.pane.id) == focused_pane;
                        presentation.finished =
                            !presentation.focused
                                && self.palette.pending_agents.get(&client).is_some_and(
                                    |pending| {
                                        agent.idle_key().is_some_and(|key| pending.contains(&key))
                                    },
                                );
                        presentation.hook_flash = agent.session == self.core.session_name
                            && self
                                .agents
                                .agent_hook_is_flashing(&agent.pane, self.frame_now());
                        if let Some(labels) = state.agents.labels.get(&agent.palette_id()) {
                            presentation.project.clone_from(&labels.project);
                            presentation.branch.clone_from(&labels.branch);
                            presentation.last_reply.clone_from(&labels.last_reply);
                        }
                        (agent.entry_id(), presentation)
                    })
                })
                .collect(),
        );
        state
            .agents
            .order_live(&mut live, state.widget.agent_presentations());
        entries.extend(live.into_iter().map(|agent| {
            let id = agent.entry_id();
            let presentation = state.widget.agent_presentations().get(&id);
            (
                Entry {
                    id,
                    label: escape_literal(&pane_label(&agent.pane)),
                    description: escape_literal(&agent.description()),
                    shortcut: String::new(),
                    aliases: vec![
                        agent.pane.title.clone(),
                        agent.pane.id.to_string(),
                        agent.pane.id.legacy_parts().0.to_string(),
                        agent
                            .metadata
                            .values()
                            .cloned()
                            .collect::<Vec<_>>()
                            .join(" "),
                        // Rendered text can change without a pane metadata change.
                        presentation.map(|p| p.project.clone()).unwrap_or_default(),
                        presentation.map(|p| p.branch.clone()).unwrap_or_default(),
                        presentation.map(|p| p.activity.clone()).unwrap_or_default(),
                        presentation
                            .and_then(|p| p.last_reply.as_ref())
                            .map(|reply| reply.text.clone())
                            .unwrap_or_default(),
                    ],
                    kind: EntryKind::Agent,
                },
                Builtin::Inspect(agent),
            )
        }));
        for name in self.core.themes.keys() {
            entries.push((
                Entry {
                    id: format!("theme:{name}"),
                    label: escape_literal(name),
                    description: String::new(),
                    shortcut: String::new(),
                    aliases: vec![],
                    kind: EntryKind::Theme,
                },
                Builtin::Theme(name.clone()),
            ));
        }
        let mode_info = self
            .core
            .mode_info
            .get(&client)
            .unwrap_or(&self.core.default_mode_info);
        if state.shortcut_keybinds != mode_info.keybinds {
            state.shortcuts.clear();
            state.shortcut_keybinds.clone_from(&mode_info.keybinds);
        }
        let mut regular_keybinds = None;
        for (entry, builtin) in &mut entries {
            let builtin = &*builtin;
            let target = match builtin {
                Builtin::Action(ToggleFocusFullscreenByPaneId { .. }) => {
                    Some(ToggleFocusFullscreen)
                },
                Builtin::Action(TogglePaneEmbedOrFloatingByPaneId { .. }) => {
                    Some(TogglePaneEmbedOrFloating)
                },
                Builtin::Action(ToggleFloatingPanesByTabId { .. }) => Some(ToggleFloatingPanes),
                Builtin::Action(MoveTabByTabId { direction, .. }) => Some(MoveTab {
                    direction: *direction,
                }),
                Builtin::Action(GoToTabById { id }) => self
                    .core
                    .tabs
                    .get(id)
                    .and_then(|tab| TabNumber::try_from(tab.position()).ok())
                    .map(|index| GoToTab { index }),
                Builtin::Action(NewTiledPane {
                    direction,
                    command: None,
                    pane_name,
                    ..
                }) => Some(NewPane {
                    direction: *direction,
                    pane_name: pane_name.clone(),
                    start_suppressed: false,
                }),
                Builtin::Action(NewFloatingPane {
                    command: None,
                    pane_name,
                    ..
                }) if self
                    .core
                    .tabs
                    .get(&tab_id)
                    .is_some_and(|tab| tab.are_floating_panes_visible()) =>
                {
                    Some(NewPane {
                        direction: None,
                        pane_name: pane_name.clone(),
                        start_suppressed: false,
                    })
                },
                Builtin::Action(action) => Some(action.clone()),
                Builtin::Form(FormKind::ClosePane) => Some(CloseFocus),
                Builtin::Form(FormKind::CloseTab) => Some(CloseTab),
                Builtin::Form(FormKind::RenamePane) => Some(SwitchToMode {
                    input_mode: InputMode::RenamePane,
                }),
                Builtin::Form(FormKind::RenameTab) => Some(SwitchToMode {
                    input_mode: InputMode::RenameTab,
                }),
                _ => None,
            };
            let original = match builtin {
                Builtin::Action(action) => Some(action.clone()),
                _ => None,
            };
            if original.is_none() && target.is_none() {
                continue;
            }
            if let Some(cached) = state.shortcuts.get(&entry.id)
                && cached.original == original
                && cached.target == target
            {
                entry.shortcut.clone_from(&cached.hint);
                continue;
            }
            #[cfg(test)]
            {
                state.shortcut_lookups += 1;
            }
            // Prefer regular modes even when a Tmux route is shorter. Cache hits never
            // build this keymap, and all misses in this refresh share it.
            let regular_keybinds = regular_keybinds.get_or_insert_with(|| {
                #[cfg(test)]
                {
                    state.shortcut_keymap_filters += 1;
                }
                mode_info
                    .keybinds
                    .iter()
                    .filter(|(mode, _)| *mode != InputMode::Tmux)
                    .cloned()
                    .collect()
            });
            let is_target = |action: &Action| {
                target.as_ref() == Some(action) || original.as_ref() == Some(action)
            };
            entry.shortcut = shortcut_for_action(regular_keybinds, InputMode::Normal, is_target)
                .or_else(|| shortcut_for_action(&mode_info.keybinds, InputMode::Normal, is_target))
                .map(|keys| {
                    keys.iter()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                        .join(" → ")
                })
                .unwrap_or_default();
            state.shortcuts.insert(
                entry.id.clone(),
                CachedShortcut {
                    original,
                    target,
                    hint: entry.shortcut.clone(),
                },
            );
        }
        entries
    }

    fn warp_palette_entries(&self, source: Option<&SessionName>) -> Vec<(Entry, Builtin)> {
        let mut entries = Vec::new();
        let mut add = |id, label: String, description: String, kind, action| {
            let aliases = match &action {
                Builtin::Warp(_, WarpTarget::Pane(id)) => {
                    vec![id.to_string(), id.legacy_parts().0.to_string()]
                },
                _ => vec![],
            };
            entries.push((
                Entry {
                    id,
                    label: escape_literal(&label),
                    description: escape_literal(&description),
                    kind,
                    shortcut: String::new(),
                    aliases,
                },
                action,
            ));
        };
        for session in self
            .core
            .peer_sessions_cache
            .values()
            .filter(|s| s.name != self.core.session_name)
        {
            for (prefix, kind, target) in [
                ("warp-tab", EntryKind::WarpTabSession, EntryKind::WarpTab),
                ("warp-pane", EntryKind::WarpPaneSession, EntryKind::WarpPane),
            ] {
                add(
                    format!("{prefix}:session:{}", session.name),
                    session.name.to_string(),
                    String::new(),
                    kind,
                    Builtin::WarpSource(session.name.clone(), target),
                );
            }
            if source != Some(&session.name) {
                continue;
            }
            let mut tabs: Vec<_> = session.tabs.iter().collect();
            tabs.sort_by_key(|tab| tab.position);
            for tab in &tabs {
                add(
                    format!("warp-tab:tab:{}:{}", session.name, tab.tab_id),
                    format!("{} (tab {})", tab.name, tab.position.get() + 1),
                    session.name.to_string(),
                    EntryKind::WarpTab,
                    Builtin::Warp(session.name.clone(), WarpTarget::Tab(tab.tab_id)),
                );
                for pane in session
                    .panes
                    .panes
                    .get(&tab.position)
                    .into_iter()
                    .flatten()
                    .filter(|pane| pane.focus.is_selectable && !pane.focus.is_suppressed)
                {
                    add(
                        format!("warp-pane:pane:{}:{}", session.name, pane.id),
                        format!("{} · {}", pane_label(pane), tab.name),
                        session.name.to_string(),
                        EntryKind::WarpPane,
                        Builtin::Warp(session.name.clone(), WarpTarget::Pane(pane.id)),
                    );
                }
            }
            if !tabs.is_empty() {
                add(
                    format!("warp-tab:all:{}", session.name),
                    "All tabs".into(),
                    session.name.to_string(),
                    EntryKind::WarpTab,
                    Builtin::Warp(session.name.clone(), WarpTarget::AllTabs),
                );
            }
        }
        entries
    }

    fn run_palette_warp(&mut self, client: ClientId, source: SessionName, target: WarpTarget) {
        use yinz_bus::warp::{warp_pane_from_session, warp_tab_from_session, WARP_PULL_TIMEOUT};
        let Some(session) = self
            .core
            .peer_sessions_cache
            .get(&source)
            .filter(|s| s.name != self.core.session_name)
        else {
            if let Some(state) = self.palette.command_palettes.get_mut(&client) {
                state
                    .widget
                    .set_error("Source session no longer exists".into());
            }
            return;
        };
        let mut tabs: Vec<_> = session.tabs.iter().collect();
        tabs.sort_by_key(|tab| tab.position);
        let valid = match target {
            WarpTarget::Tab(id) => tabs.iter().any(|tab| tab.tab_id == id),
            WarpTarget::AllTabs => !tabs.is_empty(),
            WarpTarget::Pane(id) => tabs.iter().any(|tab| {
                session
                    .panes
                    .panes
                    .get(&tab.position)
                    .into_iter()
                    .flatten()
                    .any(|pane| {
                        pane.id == id && pane.focus.is_selectable && !pane.focus.is_suppressed
                    })
            }),
        };
        if !valid {
            if let Some(state) = self.palette.command_palettes.get_mut(&client) {
                state
                    .widget
                    .set_error("Warp target no longer exists".into());
            }
            return;
        }
        let tab_ids: Vec<_> = match target {
            WarpTarget::Tab(id) => vec![id],
            WarpTarget::AllTabs => tabs.iter().map(|tab| tab.tab_id).collect(),
            WarpTarget::Pane(_) => vec![],
        };
        let destination = self.core.session_name.clone();
        let senders = self.core.bus.senders.clone();
        let sockets = senders
            .context()
            .map(|context| context.paths.socket_dir().to_path_buf());
        self.close_command_palette(client);
        let spawned = std::thread::Builder::new()
            .name("palette_warp".into())
            .spawn(move || {
                let result = match sockets {
                    Err(error) => Err(format!("{error:#}")),
                    Ok(sockets) => if let WarpTarget::Pane(id) = target {
                    warp_pane_from_session(
                        &sockets,
                        &destination,
                        &source,
                        id,
                        yinz_types::data::WarpPlacement::NewTab,
                        WARP_PULL_TIMEOUT,
                    ).map(|_| format!("Brought pane from session ‘{source}’"))
                } else {
                    let total = tab_ids.len();
                    tab_ids
                        .into_iter()
                        .enumerate()
                        .try_for_each(|(completed, id)| {
                            warp_tab_from_session(&sockets, &destination, &source, id, WARP_PULL_TIMEOUT)
                                .map(|_| ())
                                .map_err(|error| {
                                    format!(
                                        "Warp tab {id} failed ({completed}/{total} completed): {error}"
                                    )
                                })
                        })
                        .map(|()| format!("Brought {total} tab(s) from session '{source}'"))
                    },
                };
                let message = result.unwrap_or_else(|error| error);
                senders
                    .send_to_screen(ScreenInstruction::Notify(message, None, None, None))
                    .context("failed to report palette warp result")
                    .non_fatal();
            });
        if let Err(error) = spawned {
            self.core
                .bus
                .senders
                .send_to_screen(ScreenInstruction::Notify(
                    format!("Failed to start palette warp: {error}"),
                    None,
                    None,
                    None,
                ))
                .context("failed to report palette warp worker failure")
                .non_fatal();
        }
    }

    fn refresh_command_palettes(&mut self) {
        self.reconcile_project_contexts();
        let clients: Vec<_> = self
            .palette
            .command_palettes
            .iter()
            .map(|(client, state)| (*client, state.context.pane_id, state.context.tab_id))
            .collect();
        for (client, pane, tab) in clients {
            if let Some(mut state) = self.palette.command_palettes.remove(&client) {
                state.context.current_project = self
                    .palette
                    .client_projects
                    .get(&client)
                    .and_then(|state| state.current.clone());
                state
                    .widget
                    .set_current_project(state.context.current_project.clone());
                let entries = self.palette_entries(pane, tab, client, &mut state);
                state
                    .widget
                    .set_entries(entries.iter().map(|(entry, _)| entry.clone()).collect());
                state.actions = entries
                    .into_iter()
                    .map(|(entry, action)| (entry.id, action))
                    .collect();
                state
                    .shortcuts
                    .retain(|id, _| state.actions.contains_key(id));
                self.palette.command_palettes.insert(client, state);
            }
        }
    }

    pub(super) fn palette_target_exists(&self, pane: PaneId, tab: TabId, action: &Action) -> bool {
        if !self.core.tabs.contains_key(&tab) || self.tab_containing_pane(pane).is_none() {
            return false;
        }
        match action {
            Action::FocusPaneByPaneId { pane_id } => self.tab_containing_pane(*pane_id).is_some(),
            Action::GoToTabById { id } => self.core.tabs.contains_key(id),
            Action::SwitchTabGroup { id }
            | Action::RenameTabGroup { id, .. }
            | Action::CloseTabGroup { id } => self.core.tab_groups.contains_key(id),
            _ => true,
        }
    }

    fn validate_palette_split(
        &self,
        pane: PaneId,
        tab: TabId,
        action: &Action,
    ) -> std::result::Result<(), String> {
        if matches!(
            action,
            Action::NewTiledPane {
                direction: Some(_),
                ..
            }
        ) && !self.core.tabs.get(&tab).is_some_and(|tab| {
            !tab.are_floating_panes_visible() && tab.get_tiled_pane_ids().contains(&pane)
        }) {
            return Err(
                "Directional splits require a tiled pane with floating panes hidden.".into(),
            );
        }
        Ok(())
    }

    pub(super) fn handle_palette_outcome(&mut self, client: ClientId, outcome: Outcome) {
        if outcome == Outcome::Cancel && self.palette.theme_preview_client() == Some(client) {
            self.close_command_palette(client);
            return;
        }
        if self.history_palette_outcome(client, &outcome) {
            return;
        }
        if self.agent_palette_outcome(client, &outcome) {
            return;
        }
        if self
            .palette
            .plugin_palette_outcome(&self.core, client, &outcome)
        {
            return;
        }
        if outcome == Outcome::Dismiss {
            self.close_command_palette(client);
            return;
        }
        let Some(state) = self.palette.command_palettes.get(&client) else {
            return;
        };
        let pane = state.context.pane_id;
        let tab = state.context.tab_id;
        let (id, values) = match outcome {
            Outcome::Activate(id) => (id, None),
            Outcome::Submit { id, values } => (id, Some(values)),
            _ => return,
        };
        let label = state.widget.action_label(&id);
        let saved_theme = id
            .strip_prefix(SAVE_THEME)
            .filter(|id| state.actions.contains_key(*id));
        let permanent = saved_theme.is_some();
        let id = saved_theme.unwrap_or(&id).to_owned();
        let Some(builtin) = state.actions.get(&id).cloned() else {
            if let Some(state) = self.palette.command_palettes.get_mut(&client) {
                state.show_failure(&label, "destination no longer exists");
            }
            return;
        };
        let result = match builtin {
            Builtin::Theme(name) => {
                if values.is_some() {
                    self.save_palette_theme(client, name, permanent);
                } else if let Some(state) = self.palette.command_palettes.get_mut(&client) {
                    let save = FormAction {
                        id: format!("{SAVE_THEME}{id}"),
                        label: "Save permanently".into(),
                        description: String::new(),
                    };
                    let title = escape_literal(&format!("Apply theme {name}"));
                    let mut form = Form::new(id, title, vec![], "Apply to this session", false);
                    form.actions = vec![save];
                    state.widget.open_form(form);
                }
                return;
            },
            Builtin::Picker(EntryKind::Theme) => {
                self.open_theme_picker(client);
                return;
            },
            Builtin::Inspect(agent) => {
                self.open_palette_history(client, Some(agent), None);
                return;
            },
            Builtin::Archive(scope) => {
                let action = scope.map(|scope| HistoryAction::ResumeSearch {
                    scope,
                    query: Default::default(),
                });
                self.open_palette_history(client, None, action);
                return;
            },
            Builtin::AgentFilters => {
                self.palette.open_agent_filters(client);
                return;
            },
            Builtin::Agent(action) => {
                self.request_palette_agent(client, action, values.unwrap_or_default());
                return;
            },
            Builtin::WarpSource(source, kind) => {
                let valid = source != self.core.session_name
                    && self.core.peer_sessions_cache.contains_key(&source);
                if let Some(state) = self.palette.command_palettes.get_mut(&client) {
                    if valid {
                        state.warp_source = Some(source);
                        state.widget.open_picker(kind);
                    } else {
                        state
                            .widget
                            .set_error("Source session no longer exists".into());
                    }
                }
                self.refresh_command_palettes();
                self.palette
                    .refresh_plugin_palette(&self.core, client, false);
                return;
            },
            Builtin::Warp(source, target) => {
                self.run_palette_warp(client, source, target);
                return;
            },
            Builtin::Project(name) => {
                if self.core.projects.contains(&name) {
                    notify(&self.core.bus.senders, format!("Current project: {name}"));
                    self.core.last_project.remember(&name);
                    self.palette
                        .client_projects
                        .entry(client)
                        .or_default()
                        .current = Some(name);
                    if let Some(state) = self.palette.command_palettes.get_mut(&client) {
                        state.widget.back();
                        state.widget.clear_searches();
                    }
                } else if let Some(state) = self.palette.command_palettes.get_mut(&client) {
                    state.widget.set_error("Project no longer exists".into());
                }
                self.palette
                    .refresh_plugin_palette(&self.core, client, false);
                return;
            },
            Builtin::Picker(kind) => {
                if let Some(state) = self.palette.command_palettes.get_mut(&client) {
                    state.open_picker(kind);
                }
                self.palette
                    .refresh_plugin_palette(&self.core, client, false);
                return;
            },
            Builtin::Form(kind) => {
                if let Some(values) = values {
                    self.palette_form_action(kind, pane, tab, values)
                } else {
                    match self.palette_form(id, kind, pane, tab) {
                        Ok(form) => {
                            if let Some(state) = self.palette.command_palettes.get_mut(&client) {
                                state.widget.open_form(form);
                            }
                        },
                        Err(error) => {
                            if let Some(state) = self.palette.command_palettes.get_mut(&client) {
                                state.show_failure(&label, &error);
                            }
                        },
                    }
                    self.palette
                        .refresh_plugin_palette(&self.core, client, false);
                    return;
                }
            },
            Builtin::Action(action) => {
                if self.palette_target_exists(pane, tab, &action) {
                    Ok(action)
                } else {
                    Err("Destination no longer exists".into())
                }
            },
        };
        match result.and_then(|action| {
            self.validate_palette_split(pane, tab, &action)?;
            Ok(action)
        }) {
            Ok(action) => {
                self.close_command_palette(client);
                self.core
                    .bus
                    .senders
                    .send_to_screen(ScreenInstruction::ActivateCommandPaletteAction {
                        label,
                        pane_id: pane,
                        tab_id: tab,
                        action,
                        client_id: client,
                    })
                    .non_fatal();
            },
            Err(error) => {
                if let Some(state) = self.palette.command_palettes.get_mut(&client) {
                    state.show_failure(&label, &error);
                }
            },
        }
    }

    fn palette_form(
        &self,
        id: String,
        kind: FormKind,
        pane: PaneId,
        tab: TabId,
    ) -> std::result::Result<Form, String> {
        let tab = self.core.tabs.get(&tab).ok_or("Tab no longer exists")?;
        let pane = tab
            .pane_infos()
            .into_iter()
            .find(|info| info.id == pane)
            .ok_or("Pane no longer exists")?;
        let (title, fields, submit, confirmation) = match kind {
            FormKind::RenameTabGroup(id) => (
                "Rename tab group".into(),
                vec![Field::text(
                    "Name",
                    &self
                        .core
                        .tab_groups
                        .get(&id)
                        .ok_or("Group no longer exists")?
                        .name,
                )],
                "Rename",
                false,
            ),
            FormKind::CloseTabGroup(id) => {
                let name = self.tab_group_name(id).ok_or("Group no longer exists")?;
                let tabs = self.group_tabs(id);
                let panes: usize = tabs
                    .iter()
                    .filter_map(|id| self.core.tabs.get(id))
                    .map(|tab| tab.pane_infos().len())
                    .sum();
                (
                    format!("Close {name} ({} tabs, {panes} panes)?", tabs.len()),
                    vec![],
                    "Close group",
                    true,
                )
            },
            FormKind::NewPane => (
                "New pane".into(),
                vec![
                    Field::text("Name", ""),
                    Field::text("Directory", ""),
                    Field::choice(
                        "Placement",
                        &["Automatic tiled", "Right", "Down", "Floating"],
                    ),
                ],
                "Create",
                false,
            ),
            FormKind::NewTab => (
                "New tab".into(),
                vec![Field::text("Name", ""), Field::text("Directory", "")],
                "Create",
                false,
            ),
            FormKind::RenamePane => (
                "Rename pane".into(),
                vec![Field::text("Name", &pane.title)],
                "Rename",
                false,
            ),
            FormKind::RenameTab => (
                "Rename tab".into(),
                vec![Field::text("Name", tab.name())],
                "Rename",
                false,
            ),
            FormKind::ClosePane => (
                format!("Close {}?", pane_label(&pane)),
                vec![],
                "Close pane",
                true,
            ),
            FormKind::CloseTab => (
                format!(
                    "Close {} (tab {}, {} panes)?",
                    self.plugin_tab_names()[&tab.id()],
                    tab.position().get() + 1,
                    tab.pane_infos().len()
                ),
                vec![],
                "Close tab",
                true,
            ),
        };
        Ok(Form::new(
            id,
            escape_literal(&title),
            fields,
            submit,
            confirmation,
        ))
    }

    fn shell_command_in(&self, cwd: std::path::PathBuf) -> RunCommandAction {
        let mut command = match self.core.default_shell_action.clone() {
            Some(TerminalAction::RunCommand(command)) => RunCommandAction::from(command),
            _ => RunCommandAction {
                command: yinz_bus::pty::get_default_shell(),
                ..Default::default()
            },
        };
        command.cwd = Some(cwd);
        command
    }

    /// Opens a local shell in a registered project, whatever the palette was opened from.
    pub(super) fn open_palette_terminal(
        &mut self,
        client: ClientId,
        project: yinz_bus::command_palette::SavedProject,
    ) {
        let Some(state) = self.palette.command_palettes.get(&client) else {
            return;
        };
        let (pane, tab) = (state.context.pane_id, state.context.tab_id);
        let floating = self
            .core
            .tabs
            .get(&tab)
            .is_some_and(|tab| tab.are_floating_panes_visible());
        let action = new_pane(None, None, None, floating);
        if !self.core.active_tab_ids.contains_key(&client)
            || !self.palette_target_exists(pane, tab, &action)
        {
            if let Some(state) = self.palette.command_palettes.get_mut(&client) {
                state.show_failure("Open terminal", "destination no longer exists");
            }
            return;
        }
        // Route as the shell for this one action so RunCommandAction cannot drop require_cwd.
        let mut command = RunCommand::from(self.shell_command_in(project.root));
        command.project_directory = Some(ProjectDirectory(project.directory));
        command.target = yinz_types::command::PaneTarget::Local;
        command.require_cwd = true;
        self.close_command_palette(client);
        self.run_overlay_actions(
            pane,
            vec![action],
            client,
            Some((tab, "Open terminal".into())),
            Some(TerminalAction::RunCommand(command)),
        );
    }

    fn palette_form_action(
        &self,
        kind: FormKind,
        pane: PaneId,
        tab: TabId,
        values: Vec<String>,
    ) -> std::result::Result<Action, String> {
        if !self.core.tabs.contains_key(&tab) || self.tab_containing_pane(pane).is_none() {
            return Err("Target no longer exists".into());
        }
        let name = values.first().cloned().unwrap_or_default();
        let cwd = values
            .get(1)
            .filter(|value| !value.is_empty())
            .map(|value| yinz_runtime::shared::expand_path(value))
            .transpose()?;
        if cwd.as_ref().is_some_and(|directory| !directory.is_dir()) {
            return Err("Directory does not exist or is not accessible".into());
        }
        Ok(match kind {
            FormKind::RenameTabGroup(id) => {
                if !self.core.tab_groups.contains_key(&id) {
                    return Err("Group no longer exists".into());
                }
                Action::RenameTabGroup { id, name }
            },
            FormKind::CloseTabGroup(id) => {
                if !self.core.tab_groups.contains_key(&id) {
                    return Err("Group no longer exists".into());
                }
                Action::CloseTabGroup { id }
            },
            FormKind::NewPane => {
                let command = cwd.map(|cwd| self.shell_command_in(cwd));
                let placement = values.get(2).map(String::as_str).unwrap_or_default();
                let direction = match placement {
                    "Right" => Some(Direction::Right),
                    "Down" => Some(Direction::Down),
                    _ => None,
                };
                new_pane(
                    direction,
                    optional_name(name),
                    command,
                    placement == "Floating",
                )
            },
            FormKind::NewTab => new_tab(optional_name(name), cwd),
            FormKind::RenamePane => Action::RenamePaneByPaneId {
                pane_id: Some(pane),
                name: name.into_bytes(),
            },
            FormKind::RenameTab => Action::RenameTabById { id: tab, name },
            FormKind::ClosePane => Action::CloseFocusByPaneId { pane_id: pane },
            FormKind::CloseTab => Action::CloseTabById { id: tab },
        })
    }

    pub(crate) fn dispatch_command_palette_action(
        &mut self,
        pane: PaneId,
        tab: TabId,
        action: Action,
        client: ClientId,
        label: String,
    ) {
        let target_exists = self.palette_target_exists(pane, tab, &action);
        if !self.core.active_tab_ids.contains_key(&client) || !target_exists {
            notify(
                &self.core.bus.senders,
                format!("{label}: destination no longer exists"),
            );
            return;
        }
        if let Err(error) = self.validate_palette_split(pane, tab, &action) {
            notify(&self.core.bus.senders, format!("{label}: {error}"));
            return;
        }
        if matches!(&action, Action::MoveTabByTabId { .. }) && self.core.tabs.len() < 2 {
            notify(
                &self.core.bus.senders,
                "Tab was not moved: no other tab".into(),
            );
            return;
        }
        let departure = match &action {
            Action::Detach => Some("Detaching…".to_owned()),
            _ => None,
        };
        if let Some(message) = departure {
            notify(&self.core.bus.senders, message);
        }
        self.run_overlay_actions(
            pane,
            vec![action],
            client,
            Some((tab, label)),
            self.core.default_shell_action.clone(),
        );
    }

    pub(crate) fn move_command_palette_pane(
        &mut self,
        pane: PaneId,
        tab: TabId,
        direction: Option<Direction>,
        client: ClientId,
    ) -> Result<()> {
        if !self
            .core
            .tabs
            .get(&tab)
            .is_some_and(|tab| tab.has_pane_with_pid(&pane))
        {
            anyhow::bail!("Pane is no longer available");
        }
        if let Some(direction) = direction {
            let destination = self
                .adjacent_group_tab(tab, direction != Direction::Left)
                .and_then(|position| self.get_tab_id_at_position(position));
            let Some(destination) = destination.filter(|destination| *destination != tab) else {
                notify(
                    &self.core.bus.senders,
                    "Pane was not moved: no other tab".into(),
                );
                return Ok(());
            };
            let outcome = self
                .break_multiple_panes_to_tab_with_id(vec![pane], destination, true, client)
                .context("failed to move palette pane")?;
            if !outcome.moved.contains(&pane) {
                notify(&self.core.bus.senders, "Pane was not moved".into());
                return Ok(());
            }
            self.focus_pane_with_id(pane, false, false, client)
                .context("failed to focus moved palette pane")?;
            self.clear_bell_for_pane_id(pane, client);
            self.sync_scroll_mode_on_focus(client)
                .context("failed to sync scroll mode for moved palette pane")?;
            self.log_and_report_session_state()
                .context("failed to report moved palette pane focus")?;
        } else {
            let destination = self
                .break_multiple_panes_to_new_tab(
                    vec![pane],
                    self.core.default_shell_action.clone(),
                    true,
                    None,
                    client,
                )
                .context("failed to move palette pane to new tab")?;
            if !self
                .core
                .tabs
                .get(&destination)
                .is_some_and(|tab| tab.has_pane_with_pid(&pane))
            {
                notify(&self.core.bus.senders, "Pane was not moved".into());
                return Ok(());
            }
        }
        let label = match direction {
            Some(Direction::Left) => "Move pane to previous tab",
            Some(_) => "Move pane to next tab",
            None => "Move pane to new tab",
        };
        notify(&self.core.bus.senders, format!("Completed: {label}"));
        Ok(())
    }
}

pub(super) fn notify(senders: &yinz_bus::thread_bus::ThreadSenders, message: String) {
    senders
        .send_to_screen(ScreenInstruction::Notify(message, None, None, None))
        .context("notifying palette result")
        .non_fatal();
}

fn optional_name(name: String) -> Option<String> {
    (!name.is_empty()).then_some(name)
}

fn new_pane(
    direction: Option<Direction>,
    pane_name: Option<String>,
    command: Option<RunCommandAction>,
    floating: bool,
) -> Action {
    if floating {
        Action::NewFloatingPane {
            command,
            pane_name,
            placement: NewPanePlacement::Floating(None),
            near_current_pane: true,
            no_focus: false,
            tab_id: None,
        }
    } else {
        Action::NewTiledPane {
            direction,
            command,
            pane_name,
            near_current_pane: true,
            no_focus: false,
            borderless: None,
            tab_id: None,
        }
    }
}

fn new_tab(tab_name: Option<String>, cwd: Option<std::path::PathBuf>) -> Action {
    Action::NewTab {
        layout_source: None,
        unresolved_layout_dir: None,
        tiled_layout: None,
        floating_layouts: vec![],
        swap_tiled_layouts: None,
        swap_floating_layouts: None,
        tab_name,
        should_change_focus_to_new_tab: true,
        cwd,
        initial_panes: None,
        first_pane_unblock_condition: None,
    }
}

impl Screen {
    pub(super) fn flashing_palette_agent_ids(
        &self,
        now: std::time::Instant,
    ) -> std::collections::HashSet<String> {
        if self.agents.flash_panes().len() == 0 {
            return Default::default();
        }
        self.live_palette_agents()
            .iter()
            .filter(|agent| {
                agent.session == self.core.session_name
                    && self.agents.agent_hook_is_flashing(&agent.pane, now)
            })
            .map(|agent| agent.palette_id())
            .collect()
    }

    pub(super) fn palette_hook_flashes_are_visible(&self, now: std::time::Instant) -> bool {
        if self.palette.command_palettes.is_empty() || self.agents.flash_panes().len() == 0 {
            return false;
        }
        let flashing = self.flashing_palette_agent_ids(now);
        !flashing.is_empty()
            && self.palette.command_palettes.iter().any(|(client, state)| {
                self.command_palette_surface(*client)
                    .is_some_and(|surface| {
                        state.widget.has_visible_flashing_agent(
                            surface,
                            self.core.arrow_fonts,
                            &flashing,
                        )
                    })
            })
    }
}

impl CommandPaletteController {
    pub(in crate::screen) fn command_palette_is_open(&self, client_id: ClientId) -> bool {
        self.command_palettes.contains_key(&client_id)
    }
    pub(in crate::screen) fn palette_owns_input(&self, client_id: ClientId) -> bool {
        self.command_palettes
            .get(&client_id)
            .is_some_and(|s| !s.suspended)
    }
    pub(super) fn cancel_mouse_capture(&mut self, client: ClientId) {
        self.command_palette_mouse_captures.remove(&client);
        if let Some(state) = self.command_palettes.get_mut(&client)
            && state.selection.captures_mouse()
        {
            // clear() retains capture until release, which the grid has already discarded.
            state.selection = PaletteSelection::default();
        }
    }
    pub(in crate::screen) fn palette_captures_mouse(&self, client_id: ClientId) -> bool {
        self.command_palette_mouse_captures.contains(&client_id)
            || self
                .command_palettes
                .get(&client_id)
                .is_some_and(|state| state.selection.captures_mouse())
    }
    pub(in crate::screen) fn invalidate_command_palette_backing(
        &mut self,
        client: ClientId,
        damage: &[CellRect],
    ) {
        if let Some(state) = self.command_palettes.get_mut(&client) {
            state.backing.invalidate(damage);
        }
    }
    pub(in crate::screen) fn invalidate_palette_agent_labels(&mut self) {
        for state in self.command_palettes.values_mut() {
            state.agents.invalidate_labels();
        }
    }

    pub(super) fn on_client_removed(&mut self, core: &mut super::ScreenCore, client_id: ClientId) {
        self.take_command_palette(core, client_id);
        self.palette_providers
            .disconnect(&core.bus.senders, client_id);
        self.command_palette_mouse_captures.remove(&client_id);
        self.client_projects.remove(&client_id);
        self.pending_agents.remove(&client_id);
    }

    fn release_palette_input(
        &self,
        senders: &yinz_bus::thread_bus::ThreadSenders,
        client_id: ClientId,
    ) {
        if !self.command_palette_is_open(client_id) {
            senders
                .send_to_server(ServerInstruction::SetCommandPaletteOpen(client_id, false))
                .context("failed to restore input mode when closing command palette")
                .non_fatal();
        }
    }

    fn take_command_palette(
        &mut self,
        core: &mut super::ScreenCore,
        client_id: ClientId,
    ) -> Option<CommandPaletteState> {
        let mut state = self.command_palettes.remove(&client_id)?;
        if state.selection.captures_mouse() {
            self.command_palette_mouse_captures.insert(client_id);
        }
        state.selection.clear();
        self.cancel_theme_preview(core, client_id);
        state.backing = TranslucentOverlayBacking::default();
        state.watcher_backing = TranslucentOverlayBacking::default();
        state.painted = None;
        state.quota_image = None;
        state.agents.cancel();
        state.dismiss_plugin_palette(&core.bus.senders, client_id);
        self.release_palette_input(&core.bus.senders, client_id);
        if self.command_palettes.is_empty() {
            core.bus
                .senders
                .send_to_background_jobs(
                    yinz_bus::background_jobs::BackgroundJob::WatchCommandPaletteSessions(false),
                )
                .non_fatal();
        }
        // Also restores clipped graphics and any cells exposed by a tab switch.
        for tab in core.tabs.values_mut() {
            tab.release_palette_bar_modes(client_id);
            tab.set_should_clear_display_before_rendering();
            tab.set_force_render();
        }
        Some(state)
    }
}
