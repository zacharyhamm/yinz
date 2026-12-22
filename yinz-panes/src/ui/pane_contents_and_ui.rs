use crate::output::{
    crop_to_rect, pad_to_rect, pan_to_rect, CharacterChunk, Output, PanePass, PaneTitle,
};
use crate::pane::{ClientView, Pane, RenderedPane};
use crate::panes::terminal_character::{AnsiCode, EMPTY_TERMINAL_CHARACTER};
use crate::panes::PaneId;
use crate::ui::boundaries::Boundaries;
use crate::ui::damage::CellRect;
use crate::ui::pane_boundaries_frame::{FrameParams, OpeningRipple, StackListEntry};
use crate::ClientId;
use std::collections::{HashMap, HashSet};
use yinz_runtime::errors::prelude::*;
use yinz_types::animation::blend;
use yinz_types::data::{InputMode, PaletteColor};
use yinz_types::internal_ids::SessionName;
use yinz_types::multiplayer::{ColorSlot, MultiplayerSlots};
use yinz_types::pane_size::PaneGeom;
use yinz_types::style::Style;

pub fn dim_character_chunks(character_chunks: &mut [CharacterChunk]) {
    for chunk in character_chunks.iter_mut() {
        for terminal_character in chunk.terminal_characters.iter_mut() {
            terminal_character.styles.update(|styles| {
                styles.dim = Some(AnsiCode::On);
            });
        }
    }
}

/// Whether a pane render emitted anything, so a watcher replay has to repeat it.
fn rendered_anything((character_chunks, raw_vte_output, sixel, kitty): &RenderedPane) -> bool {
    !character_chunks.is_empty()
        || !sixel.is_empty()
        || !kitty.is_empty()
        || raw_vte_output.as_ref().is_some_and(|s| !s.is_empty())
}

#[derive(Clone, Copy)]
pub struct PaneHover<'a> {
    pub panes: &'a HashMap<ClientId, PaneId>,
    pub effects: yinz_types::input::options::MouseHoverEffects,
}

pub struct PaneContentsAndUi<'a> {
    pane: &'a mut Box<dyn Pane>,
    output: &'a mut Output,
    style: Style,
    focused_clients: Vec<ClientId>,
    multiplayer: MultiplayerSlots,
    z_index: Option<usize>,
    pane_is_stacked_under: bool,
    pane_is_stacked_over: bool,
    should_draw_pane_frames: bool,
    titles_style: bool,
    hover: PaneHover<'a>,
    current_pane_group: HashMap<ClientId, Vec<PaneId>>,
    show_help_text: bool,
    omit_title: bool,
    frame_geom_override: Option<PaneGeom>,
    stack_list_entry_width: Option<usize>,
    stack_list_entry_is_selected: bool,
    stack_list_entry_stack_is_focused: bool,
    blank_title: bool,
    same_worktree: bool,
    mouse_scroll_resize: bool,
    dimmed_for_clients: HashSet<ClientId>,
    opening_ripple: Option<OpeningRipple>,
    title_owner: Option<PaneId>,
}

impl<'a> PaneContentsAndUi<'a> {
    pub fn new(
        pane: &'a mut Box<dyn Pane>,
        output: &'a mut Output,
        style: Style,
        active_panes: &HashMap<ClientId, PaneId>,
        multiplayer: MultiplayerSlots,
        z_index: Option<usize>,
        pane_is_stacked_under: bool,
        pane_is_stacked_over: bool,
        should_draw_pane_frames: bool,
        hover: PaneHover<'a>,
        current_pane_group: HashMap<ClientId, Vec<PaneId>>,
        show_help_text: bool,
        omit_title: bool,
        mouse_scroll_resize: bool,
        dimmed_for_clients: HashSet<ClientId>,
    ) -> Self {
        let mut focused_clients: Vec<ClientId> = active_panes
            .iter()
            .filter(|(_c_id, p_id)| **p_id == pane.pid())
            .map(|(c_id, _p_id)| *c_id)
            .collect();
        focused_clients.sort_unstable();
        PaneContentsAndUi {
            pane,
            output,
            style,
            focused_clients,
            multiplayer,
            z_index,
            pane_is_stacked_under,
            pane_is_stacked_over,
            should_draw_pane_frames,
            titles_style: false,
            hover,
            current_pane_group,
            show_help_text,
            omit_title,
            frame_geom_override: None,
            stack_list_entry_width: None,
            stack_list_entry_is_selected: false,
            stack_list_entry_stack_is_focused: false,
            blank_title: false,
            same_worktree: false,
            mouse_scroll_resize,
            dimmed_for_clients,
            opening_ripple: None,
            title_owner: None,
        }
    }
    fn frame_is_dimmed_for_client(&self, client_id: ClientId) -> bool {
        self.dimmed_for_clients.contains(&client_id) && !self.focused_clients.contains(&client_id)
    }
    pub fn set_titles_style(&mut self, titles_style: bool) {
        self.titles_style = titles_style;
    }
    pub fn set_same_worktree(&mut self, same_worktree: bool) {
        self.same_worktree = same_worktree;
    }
    pub fn set_opening_ripple(&mut self, ripple: Option<OpeningRipple>) {
        self.opening_ripple = ripple;
    }
    /// The visible pane that the title of this one is drawn in, for a stack header.
    pub fn set_title_owner(&mut self, owner: PaneId) {
        self.title_owner = Some(owner);
    }
    pub fn set_frame_geom_override(&mut self, frame_geom_override: Option<PaneGeom>) {
        self.frame_geom_override = frame_geom_override;
    }
    pub fn set_blank_title(&mut self, blank_title: bool) {
        self.blank_title = blank_title;
    }
    pub fn set_stack_list_entry(
        &mut self,
        stack_list_entry_width: Option<usize>,
        stack_list_entry_is_selected: bool,
        stack_list_entry_stack_is_focused: bool,
    ) {
        self.stack_list_entry_width = stack_list_entry_width;
        self.stack_list_entry_is_selected = stack_list_entry_is_selected;
        self.stack_list_entry_stack_is_focused = stack_list_entry_stack_is_focused;
    }
    pub fn render_pane_contents_to_multiple_clients(
        &mut self,
        clients: impl Iterator<Item = ClientId>,
    ) -> Result<()> {
        let err_context = "failed to render pane contents to multiple clients";

        let clients: Vec<ClientId> = clients.collect();
        // A replay shows what the client's own pass drew, so it neither moves nor records views.
        let replay = self.output.pane_pass == PanePass::Replay;
        let mut stale: Vec<ClientId> = clients
            .iter()
            .copied()
            .filter(|client| !replay && self.pane.client_view_is_stale(*client))
            .collect();
        // With no damage in the shared grid, only the clients whose view changed are drawn.
        // Draining the fake cursors would damage their rows for everyone, so they stay for the
        // next ordinary render to clear.
        let only_views_changed = !stale.is_empty() && !self.pane.should_render();
        let drawn = if only_views_changed {
            stale.clone()
        } else {
            clients.clone()
        };
        if !only_views_changed {
            self.drain_fake_cursors();
            // When everyone needs the whole grid, the one full render below is enough.
            if stale.len() < clients.len()
                && let Some(rendered) = self.pane.render(None).context(err_context)?
            {
                let whole = self.covers_grid(&rendered);
                let recipients: Vec<_> = clients
                    .iter()
                    .copied()
                    .filter(|client| whole || !stale.contains(client))
                    .collect();
                self.add_grid_contents(rendered, &recipients, whole, &stale)
                    .context(err_context)?;
                if whole {
                    stale.clear();
                }
            }
        }
        if !stale.is_empty() {
            // Watchers replay the last render of the client they follow, so its rows must not be
            // replaced by a render that client did not get.
            let kept_replay = self
                .output
                .pane_change_client
                .filter(|followed| !stale.contains(followed))
                .and_then(|_| self.pane.take_rendered_lines());
            self.pane.set_should_render(true);
            if let Some(terminal) = self.pane.terminal_mut() {
                if only_views_changed {
                    // An earlier pass can have drained a fake cursor without rendering its row.
                    terminal.keep_unsent_fake_cursors();
                }
                terminal.render_whole_grid();
            }
            let rendered = self.pane.render(None);
            if let Some(kept_replay) = kept_replay {
                self.pane.restore_rendered_lines(kept_replay);
            }
            if let Some(rendered) = rendered.context(err_context)? {
                self.add_grid_contents(rendered, &stale, true, &stale)
                    .context(err_context)?;
            }
        }
        if let Some(tabs) = self
            .pane
            .pane_tabs()
            .filter(|_| matches!(self.pane.pid(), PaneId::Terminal(_)))
            && self.pane.get_content_y() > self.pane.y()
            && self.pane.get_content_rows() > 0
        {
            for client in drawn.iter().copied() {
                let characters = crate::pane_tabs::render_bar(
                    tabs,
                    self.pane.pane_tabs_view(client),
                    tabs.bar_focused.contains(&client),
                    self.pane.get_content_columns(),
                    &self.style,
                    self.pane.pane_tab_titles(),
                );
                self.output
                    .add_character_chunks_to_client(
                        client,
                        vec![CharacterChunk::new(
                            characters,
                            self.pane.get_content_x(),
                            self.pane.get_content_y() - 1,
                        )],
                        self.z_index,
                    )
                    .context("render terminal pane tabs")?;
            }
        }
        // Clear old cursor cells with the contents above before painting new cursors.
        // Structured cells obey chunk order just like the ANSI output does.
        for client in drawn {
            self.render_fake_cursor_if_needed(client)
                .context(err_context)?;
        }
        Ok(())
    }
    /// Drop the fake cursors so that their lines are rendered again, without them. Only a pass
    /// that reaches every client may: another would clear them for its own client alone.
    fn drain_fake_cursors(&mut self) {
        if self.output.pane_pass == PanePass::Everyone {
            drop(
                self.pane
                    .terminal_mut()
                    .and_then(|term| term.drain_fake_cursors()),
            );
        }
    }
    /// Whether a render holds every row of the shared grid, not only its changed ones.
    fn covers_grid(&self, (text, ..): &RenderedPane) -> bool {
        let rows: HashSet<_> = text.iter().map(|chunk| chunk.y).collect();
        rows.len() >= self.pane.logical_size().1
    }
    /// Hand one render of the shared grid to `clients`, each the part it sees. `whole` renders
    /// complete every view; the `stale` clients among them hold other rows than a row shift
    /// expects.
    fn add_grid_contents(
        &mut self,
        rendered: RenderedPane,
        clients: &[ClientId],
        whole: bool,
        stale: &[ClientId],
    ) -> Result<()> {
        if self
            .output
            .pane_change_client
            .is_some_and(|client| clients.contains(&client))
            && rendered_anything(&rendered)
        {
            self.output.rendered_pane_contents.insert(self.pane.pid());
        }
        let (shared, separate): (Vec<ClientId>, Vec<ClientId>) =
            clients.iter().copied().partition(|client| {
                !stale.contains(client) && self.pane.client_view(*client).is_none()
            });
        for client in separate {
            let mut rendered = rendered.clone();
            for chunk in &mut rendered.0 {
                chunk.row_shift = None;
            }
            let rendered = match self.pane.client_view(client) {
                Some(view) => self.crop_to_view(client, view, rendered, whole),
                None => rendered,
            };
            self.add_rendered_contents(rendered, &[client])?;
            if whole && self.output.pane_pass != PanePass::Replay {
                self.pane.record_client_paint(client, true);
            }
        }
        if !shared.is_empty() {
            self.add_rendered_contents(rendered, &shared)?;
        }
        Ok(())
    }
    /// The part of a grid render that `client`'s frame shows. The part its own grid shows goes
    /// to the output here.
    fn crop_to_view(
        &mut self,
        client: ClientId,
        view: ClientView,
        (mut text, raw_vte_output, mut sixel, mut kitty): RenderedPane,
        whole: bool,
    ) -> RenderedPane {
        let cell = self.output.character_cell_size();
        let content = CellRect {
            x: self.pane.get_content_x(),
            y: self.pane.get_content_y(),
            cols: view.frame_size.0,
            rows: view.frame_size.1,
        };
        if let Some(own) = view.own {
            let mut local = text.clone();
            let bounds = CellRect {
                cols: own.size.0,
                rows: own.size.1,
                ..content
            };
            // Images are drawn on the frame alone; a pane that has any gets no own grid.
            let (mut no_sixel, mut no_kitty) = (vec![], vec![]);
            pan_to_rect(
                &mut local,
                &mut no_sixel,
                &mut no_kitty,
                bounds,
                own.offset,
                cell,
            );
            // The client shows its grid once every cell was written, blanks included.
            pad_to_rect(&mut local, bounds, view.logical, whole);
            self.output.add_pane_local_content(
                client,
                self.pane.pid(),
                (content.x, content.y),
                local,
            );
        }
        pan_to_rect(&mut text, &mut sixel, &mut kitty, content, view.frame, cell);
        // Larger text can leave the shared grid smaller than the pane. A placeholder is drawn at
        // the pane's size already.
        if !view.placeholder {
            pad_to_rect(&mut text, content, view.logical, whole);
        }
        (text, raw_vte_output, sixel, kitty)
    }
    fn add_rendered_contents(
        &mut self,
        (character_chunks, raw_vte_output, sixel_image_chunks, kitty_image_chunks): RenderedPane,
        clients: &[ClientId],
    ) -> Result<()> {
        self.output
            .add_character_chunks_to_multiple_clients(
                character_chunks,
                clients.iter().copied(),
                self.z_index,
            )
            .context("failed to add pane text")?;
        self.output.add_sixel_image_chunks_to_multiple_clients(
            self.pane.pid(),
            sixel_image_chunks,
            clients.iter().copied(),
            self.z_index,
        );
        self.output.add_kitty_image_chunks_to_multiple_clients(
            self.pane.pid(),
            kitty_image_chunks,
            clients.iter().copied(),
            self.z_index,
        );
        if let Some(raw_vte_output) = raw_vte_output
            && !raw_vte_output.is_empty()
        {
            self.output.add_post_vte_instruction_to_multiple_clients(
                clients.iter().copied(),
                &format!(
                    "\u{1b}[{};{}H\u{1b}[m{}",
                    self.pane.y() + 1,
                    self.pane.render_geom().x + 1,
                    raw_vte_output
                ),
            );
        }
        Ok(())
    }
    pub fn render_pane_contents_for_client(&mut self, client_id: ClientId) -> Result<()> {
        let err_context = || format!("failed to render pane contents for client {client_id}");

        if let Some(rendered) = self
            .pane
            .render(Some(client_id))
            .with_context(err_context)?
        {
            let rendered = self.split_pane_local_content(client_id, rendered);
            if self.output.pane_change_client == Some(client_id) && rendered_anything(&rendered) {
                self.output.rendered_pane_contents.insert(self.pane.pid());
            }
            let (character_chunks, raw_vte_output, sixel_image_chunks, kitty_image_chunks) =
                rendered;
            self.output
                .add_character_chunks_to_client(client_id, character_chunks, self.z_index)
                .with_context(err_context)?;
            self.output.add_sixel_image_chunks_to_client(
                client_id,
                self.pane.pid(),
                sixel_image_chunks,
                self.z_index,
            );
            self.output.add_kitty_image_chunks_to_client(
                client_id,
                self.pane.pid(),
                kitty_image_chunks,
                self.z_index,
            );
            if let Some(raw_vte_output) = raw_vte_output
                && !raw_vte_output.is_empty()
            {
                self.output.add_post_vte_instruction_to_client(
                    client_id,
                    &format!(
                        "\u{1b}[{};{}H\u{1b}[m{}",
                        self.pane.y() + 1,
                        self.pane.render_geom().x + 1,
                        raw_vte_output
                    ),
                );
            }
        }
        Ok(())
    }
    /// For a client whose content has its own grid, hand that grid's rows to the output whole
    /// and leave the part that fits the content rect for the frame. Rows above the content
    /// (the pane tab bar) belong to the frame alone.
    fn split_pane_local_content(
        &mut self,
        client_id: ClientId,
        (chunks, raw_vte_output, mut sixel, mut kitty): RenderedPane,
    ) -> RenderedPane {
        let Some(size) = self.pane.client_grid_size(client_id) else {
            return (chunks, raw_vte_output, sixel, kitty);
        };
        let origin = (self.pane.get_content_x(), self.pane.get_content_y());
        let (mut outer, local): (Vec<_>, Vec<_>) =
            chunks.into_iter().partition(|chunk| chunk.y < origin.1);
        let content = CellRect {
            x: origin.0,
            y: origin.1,
            cols: self.pane.get_content_columns(),
            rows: self.pane.get_content_rows(),
        };
        let mut cropped = local.clone();
        crop_to_rect(
            &mut cropped,
            &mut sixel,
            &mut kitty,
            content,
            self.output.character_cell_size(),
        );
        // Larger text leaves the client's grid smaller than the pane.
        let rows: HashSet<_> = local.iter().map(|chunk| chunk.y).collect();
        pad_to_rect(&mut cropped, content, size, rows.len() >= size.1);
        outer.extend(cropped);
        outer.extend(self.pane.cropped_content_overlay(client_id));
        self.output
            .add_pane_local_content(client_id, self.pane.pid(), origin, local);
        (outer, raw_vte_output, sixel, kitty)
    }
    pub fn client_has_guest_modal(&self, client_id: ClientId) -> bool {
        self.pane
            .terminal()
            .and_then(|term| term.guest_modal_selection(client_id))
            .is_some()
    }
    pub fn drain_pane_render_state(&mut self) {
        self.drain_fake_cursors();
        let _ = self.pane.render(None);
    }
    pub fn render_guest_modal_for_client(&mut self, client_id: ClientId) -> Result<()> {
        let err_context = || format!("failed to render guest modal for client {client_id}");
        let Some(terminal) = self.pane.terminal() else {
            return Ok(());
        };
        let selection = terminal.guest_modal_selection(client_id).unwrap_or(0);
        let session_name = terminal
            .guest_session_name()
            .unwrap_or_else(|| String::from("unknown").into());
        let columns = self.pane.get_content_columns();
        let rows = self.pane.get_content_rows();
        let content_x = self.pane.get_content_x();
        let content_y = self.pane.get_content_y();
        let shortcuts = terminal.guest_modal_shortcuts();
        let chunks = crate::panes::nested_session_modal::guest_modal_chunks(
            columns,
            rows,
            content_x,
            content_y,
            &self.style,
            session_name.as_str(),
            selection,
            &shortcuts,
        );
        self.output
            .add_character_chunks_to_client(client_id, chunks, self.z_index)
            .with_context(err_context)?;
        if self.output.pane_pass != PanePass::Replay {
            // The shell comes back whole once the modal ends.
            self.pane.record_client_paint(client_id, false);
        }
        Ok(())
    }
    pub fn render_fake_cursor_if_needed(&mut self, client_id: ClientId) -> Result<()> {
        let pane_focused_for_client_id = self.focused_clients.contains(&client_id);
        let pane_focused_for_different_client = self
            .focused_clients
            .iter()
            .filter(|&&c_id| c_id != client_id)
            .count()
            > 0;
        if pane_focused_for_different_client && !pane_focused_for_client_id {
            let fake_cursor_client_id = self
                .focused_clients
                .iter()
                .find(|&&c_id| c_id != client_id)
                .with_context(|| {
                    format!("failed to render fake cursor if needed for client {client_id}")
                })?;
            if let Some(colors) = self
                .multiplayer
                .color_slot(*fake_cursor_client_id)
                .map(|slot| slot.colors(self.style.colors.multiplayer_user_colors))
            {
                let Some(cells) = self
                    .pane
                    .terminal()
                    .map(|term| term.fake_cursor_cells(client_id, *fake_cursor_client_id))
                else {
                    return Ok(());
                };
                let (x, y) = (self.pane.get_content_x(), self.pane.get_content_y());
                let frame = cells.frame.filter(|cell| {
                    self.output.cursor_is_visible(
                        x + cell.0,
                        y + cell.1,
                        self.z_index,
                        // the client being drawn for, not the one whose cursor this is:
                        // the menu that could hide it is the viewer's own
                        client_id,
                    )
                });
                if (frame.is_some() || cells.own.is_some())
                    && let Some(cursor) = self
                        .pane
                        .terminal_mut()
                        .and_then(|term| term.render_fake_cursor(colors.0, colors.1))
                {
                    let at = |cell: (usize, usize), columns: usize| {
                        let mut cursor = cursor.clone();
                        (cursor.x, cursor.y) = (x + cell.0, y + cell.1);
                        if cell.0 + cursor.width() > columns {
                            // The view's edge cuts this glyph, so it is blank there.
                            for character in &mut cursor.terminal_characters {
                                let styles = character.styles.clone();
                                *character = EMPTY_TERMINAL_CHARACTER;
                                character.styles = styles;
                            }
                        }
                        vec![cursor]
                    };
                    // The window clips its own grid to what it shows, so what covers the frame's
                    // cursor does not matter there.
                    if let Some(cell) = cells.own
                        && let Some((columns, _)) = self.pane.client_grid_size(client_id)
                    {
                        self.output.add_pane_local_content(
                            client_id,
                            self.pane.pid(),
                            (x, y),
                            at(cell, columns),
                        );
                    }
                    if let Some(cell) = frame {
                        self.output
                            .add_character_chunks_to_client(
                                client_id,
                                at(cell, self.pane.get_content_columns()),
                                self.z_index,
                            )
                            .context("failed to render multiplayer cursor")?;
                    }
                }
            }
        }
        Ok(())
    }
    pub fn render_terminal_title_if_needed(
        &mut self,
        client_id: ClientId,
        client_mode: InputMode,
        session_name: Option<&SessionName>,
        previous_title: &mut Option<String>,
    ) {
        if !self.focused_clients.contains(&client_id) {
            return;
        }
        let vte_output = self.pane.render_terminal_title(client_mode, session_name);
        // A restoring client may have discarded the render that populated this cache.
        if let Some(previous_title) = previous_title
            && *previous_title == vte_output
            && !self.output.host_display_cleared_for_client(client_id)
        {
            return;
        }
        *previous_title = Some(vte_output.clone());
        self.output
            .add_post_vte_instruction_to_client(client_id, &vte_output);
    }
    pub fn render_pane_frame(
        &mut self,
        client_id: ClientId,
        client_mode: InputMode,
        session_is_mirrored: bool,
        pane_is_floating: bool,
        pane_is_selectable: bool,
        show_pinned_indication: bool,
        show_scroll_indication: bool,
    ) -> Result<()> {
        let err_context = || format!("failed to render pane frame for client {client_id}");

        let pane_focused_for_client_id = self.focused_clients.contains(&client_id);
        let other_focused_clients: Vec<ClientId> = self
            .focused_clients
            .iter()
            .filter(|&&c_id| c_id != client_id)
            .copied()
            .collect();
        let other_focused_slots = other_focused_clients
            .iter()
            .map(|client| self.multiplayer.color_slot(*client))
            .collect();
        let pane_focused_for_differet_client = !other_focused_clients.is_empty();

        let color_state = self.frame_color_state(client_id);
        let use_frame_color_for_title =
            color_state.has_title_color_effect(client_mode, session_is_mirrored);
        let highlight_hover = color_state.mouse_is_hovering_over_pane;
        let frame_color = frame_color(&self.style, color_state, client_mode, session_is_mirrored);
        let highlight_tooltip = self
            .pane
            .terminal()
            .and_then(|term| term.cached_hover_tooltip());
        let focused_client = if pane_focused_for_client_id {
            Some(client_id)
        } else if pane_focused_for_differet_client {
            Some(*other_focused_clients.first().with_context(err_context)?)
        } else {
            None
        };
        let pane_is_stacked = self.pane.current_geom().is_stacked();
        let pane_is_in_group = self
            .current_pane_group
            .get(&client_id)
            .map(|p| p.contains(&self.pane.pid()))
            .unwrap_or(false);
        let stack_list_entry = self.stack_list_entry_width.map(|width| StackListEntry {
            width,
            label: self.pane.stack_list_entry_label(self.same_worktree),
            is_selected: self.stack_list_entry_is_selected,
            stack_is_focused: self.stack_list_entry_stack_is_focused,
            border_color: self
                .pane
                .waiting_pulse()
                .and_then(|_| frame_color.map(|(color, _)| color)),
            is_emphasized: pane_is_in_group || (highlight_hover && !pane_focused_for_client_id),
        });
        let frame_is_dimmed = self.frame_is_dimmed_for_client(client_id);
        let guest_choice_indicator = self
            .pane
            .terminal()
            .and_then(|term| term.guest_choice_indicator(client_id));
        let show_group_tip =
            self.hover.effects.tips && self.hover.panes.get(&client_id) == Some(&self.pane.pid());
        let title_density = self.output.title_density(client_id);
        let frame_params = if session_is_mirrored {
            FrameParams {
                focused_client,
                is_main_client: pane_focused_for_client_id,
                other_focused_clients: vec![],
                style: self.style,
                color: frame_color.map(|c| c.0),
                use_frame_color_for_title,
                other_cursors_exist_in_session: false,
                pane_is_stacked_over: self.pane_is_stacked_over,
                pane_is_stacked_under: self.pane_is_stacked_under,
                pane_is_stacked,
                should_draw_pane_frames: self.should_draw_pane_frames,
                titles_style: self.titles_style,
                pane_is_floating,
                show_pinned_indication,
                show_scroll_indication,
                content_offset: self.pane.get_content_offset(),
                mouse_is_hovering_over_pane: show_group_tip,
                pane_is_selectable,
                show_help_text: self.show_help_text,
                highlight_tooltip: highlight_tooltip.clone(),
                omit_title: self.omit_title,
                frame_geom_override: self.frame_geom_override,
                stack_list_entry: stack_list_entry.clone(),
                blank_title: self.blank_title,
                same_worktree: self.same_worktree,
                mouse_scroll_resize: self.mouse_scroll_resize,
                dimmed: frame_is_dimmed,
                guest_choice_indicator,
                opening_ripple: self.opening_ripple,
                title_density,
            }
        } else {
            FrameParams {
                focused_client,
                is_main_client: pane_focused_for_client_id,
                other_focused_clients: other_focused_slots,
                style: self.style,
                color: frame_color.map(|c| c.0),
                use_frame_color_for_title,
                other_cursors_exist_in_session: self.multiplayer.multiple_users(),
                pane_is_stacked_over: self.pane_is_stacked_over,
                pane_is_stacked_under: self.pane_is_stacked_under,
                pane_is_stacked,
                should_draw_pane_frames: self.should_draw_pane_frames,
                titles_style: self.titles_style,
                pane_is_floating,
                show_pinned_indication,
                show_scroll_indication,
                content_offset: self.pane.get_content_offset(),
                mouse_is_hovering_over_pane: show_group_tip,
                pane_is_selectable,
                show_help_text: self.show_help_text,
                highlight_tooltip,
                omit_title: self.omit_title,
                frame_geom_override: self.frame_geom_override,
                stack_list_entry,
                blank_title: self.blank_title,
                same_worktree: self.same_worktree,
                mouse_scroll_resize: self.mouse_scroll_resize,
                dimmed: frame_is_dimmed,
                guest_choice_indicator,
                opening_ripple: self.opening_ripple,
                title_density,
            }
        };

        if let Some((mut frame_terminal_characters, vte_output)) = self
            .pane
            .render_frame(client_id, frame_params, client_mode)
            .with_context(err_context)?
        {
            if let Some(outer) = self.frame_geom_override {
                frame_terminal_characters.retain_mut(|chunk| {
                    if chunk.y < outer.y
                        || chunk.y >= outer.y + outer.rows.as_usize()
                        || chunk.x < outer.x
                        || chunk.x >= outer.x + outer.cols.as_usize()
                    {
                        return false;
                    }
                    chunk.retain_by_width(outer.x + outer.cols.as_usize() - chunk.x);
                    true
                });
            }
            if self.output.pane_change_client == Some(client_id)
                && (!frame_terminal_characters.is_empty()
                    || vte_output.as_ref().is_some_and(|s| !s.is_empty()))
            {
                self.output.rendered_pane_frames.insert(self.pane.pid());
            }
            if self.frame_is_dimmed_for_client(client_id) {
                dim_character_chunks(&mut frame_terminal_characters);
            }
            self.output
                .add_character_chunks_to_client(client_id, frame_terminal_characters, self.z_index)
                .with_context(err_context)?;
            if let Some(vte_output) = vte_output {
                self.output
                    .add_post_vte_instruction_to_client(client_id, &vte_output);
            }
        }
        if title_density.is_some() {
            self.add_scaled_titles(client_id);
        }

        Ok(())
    }
    /// Give the output the titles of the frame just rendered, also when it did not change: every
    /// pass says which titles there are.
    fn add_scaled_titles(&mut self, client_id: ClientId) {
        let owner = self.title_owner.unwrap_or(self.pane.pid());
        let dimmed = self.frame_is_dimmed_for_client(client_id);
        for title in self.pane.scaled_titles(client_id) {
            let inside = self.frame_geom_override.is_none_or(|outer| {
                (outer.y..outer.y + outer.rows.as_usize()).contains(&title.y)
                    && title.x >= outer.x
                    && title.x + title.cols <= outer.x + outer.cols.as_usize()
            });
            if !inside {
                continue;
            }
            let mut chunk = title.chunk.clone();
            if dimmed {
                dim_character_chunks(std::slice::from_mut(&mut chunk));
            }
            self.output.add_pane_title(
                client_id,
                PaneTitle {
                    pane: owner,
                    x: title.x,
                    y: title.y,
                    cols: title.cols,
                    width: title.width,
                    chunk,
                },
            );
        }
    }
    pub fn render_floating_gutter_edges(
        &mut self,
        client_id: ClientId,
        client_mode: InputMode,
        outer: yinz_types::pane_size::Viewport,
        session_is_mirrored: bool,
    ) -> Result<()> {
        let geom = self.pane.render_geom();
        let mut boundaries = Boundaries::new(yinz_types::pane_size::Viewport {
            x: geom.x,
            y: geom.y,
            cols: geom.cols.as_usize(),
            rows: geom.rows.as_usize(),
        });
        self.render_gutter_edges(
            client_id,
            client_mode,
            &mut boundaries,
            outer,
            session_is_mirrored,
        );
        let mut chunks = boundaries
            .render(None)
            .context("failed to render gutter edges")?;
        if self.dimmed_for_clients.contains(&client_id) {
            dim_character_chunks(&mut chunks);
        }
        self.output
            .add_character_chunks_to_client(client_id, chunks, self.z_index)
            .context("failed to output gutter edges")
    }

    pub fn render_gutter_edges(
        &self,
        client_id: ClientId,
        client_mode: InputMode,
        boundaries: &mut Boundaries,
        outer: yinz_types::pane_size::Viewport,
        session_is_mirrored: bool,
    ) {
        boundaries.add_gutter_edges(
            self.pane.as_ref(),
            outer,
            self.frame_color(client_id, client_mode, session_is_mirrored),
            self.style.chrome_colors(),
        );
    }

    pub fn render_pane_boundaries(
        &self,
        client_id: ClientId,
        client_mode: InputMode,
        boundaries: &mut Boundaries,
        session_is_mirrored: bool,
        pane_is_on_top_of_stack: bool,
        pane_is_on_bottom_of_stack: bool,
    ) {
        let color = self.frame_color(client_id, client_mode, session_is_mirrored);
        boundaries.add_rect(
            self.pane.as_ref(),
            color,
            self.style.chrome_colors(),
            pane_is_on_top_of_stack,
            pane_is_on_bottom_of_stack,
            self.pane_is_stacked_under,
            self.titles_style,
        );
    }
    fn frame_color(
        &self,
        client_id: ClientId,
        mode: InputMode,
        session_is_mirrored: bool,
    ) -> Option<(PaletteColor, usize)> {
        frame_color(
            &self.style,
            self.frame_color_state(client_id),
            mode,
            session_is_mirrored,
        )
    }
    fn frame_color_state(&self, client_id: ClientId) -> FrameColorState {
        FrameColorState {
            host_colors: self.pane.host_colors(),
            frame_color_override: self
                .pane
                .frame_color_override(client_id)
                .map(|color| (color, self.pane.frame_color_override_strength(client_id))),
            waiting_pulse: self.pane.waiting_pulse(),
            pane_is_focused: self.focused_clients.contains(&client_id),
            pane_is_in_group: self
                .current_pane_group
                .get(&client_id)
                .map(|p| p.contains(&self.pane.pid()))
                .unwrap_or(false),
            mouse_is_hovering_over_pane: self.hover.effects.pane_highlight
                && self.hover.panes.get(&client_id) == Some(&self.pane.pid()),
            multiple_users_exist_in_session: self.multiplayer.multiple_users(),
            color_slot: self.multiplayer.color_slot(client_id),
        }
    }
}

/// Everything about one pane, for one client, that decides the colour of that pane's frame.
pub struct FrameColorState {
    /// Host foreground/background, before any pane-local overrides.
    pub host_colors: (PaletteColor, PaletteColor),
    /// The override colour and how strongly it applies right now - `1.0` fully, less while a bell
    /// flash is fading back out. A strength below `1.0` blends the override into the colour the
    /// pane would otherwise have, which is why the blend happens *here*: this function is the only
    /// place that knows what that colour is, and it differs per client with focus, group
    /// membership and hover.
    pub frame_color_override: Option<(PaletteColor, f32)>,
    /// The sampled pulse strength; colors are resolved from the current render context.
    pub waiting_pulse: Option<f32>,
    pub pane_is_focused: bool,
    pub pane_is_in_group: bool,
    pub mouse_is_hovering_over_pane: bool,
    pub multiple_users_exist_in_session: bool,
    /// The viewing client's multiplayer color, which a focused frame wears when several clients
    /// share the session.
    pub color_slot: Option<ColorSlot>,
}

impl FrameColorState {
    fn has_title_color_effect(&self, mode: InputMode, session_is_mirrored: bool) -> bool {
        self.pane_is_in_group
            || self
                .frame_color_override
                .is_some_and(|(_, strength)| strength > 0.0)
            || self.waiting_pulse.is_some_and(|strength| strength > 0.0)
            || (self.mouse_is_hovering_over_pane && !self.pane_is_focused)
            || (self.pane_is_focused
                && (!matches!(mode, InputMode::Normal | InputMode::Locked)
                    || (!session_is_mirrored && self.multiple_users_exist_in_session)))
    }
}

/// The colour a pane's frame and boundary cells are drawn in, and the precedence that colour wins
/// with where two panes share one boundary cell (see `Boundaries::add_rect` and `combine_symbols`).
///
/// A free function so a caller outside `PaneContentsAndUi` can arrive at the same answer for a
/// pane it is drawing a boundary for.
///
/// The base precedences run `0` (nothing in particular) → `4` hovered → `6` grouped →
/// `8` focused → `10` overridden. A positive waiting pulse adds `1`, beating an unpulsed neighbour
/// of the same base state but losing to every higher base state. Overrides suppress the pulse.
/// Only their order matters, never the values: `combine_symbols`
/// settles a shared cell with `>=`, so the pane whose `add_rect` ran first wins a tie - which is
/// stable but keyed on pane id, and so means nothing to whoever is looking at it. Two states that
/// can apply to two neighbouring panes at once must therefore not share a number.
pub fn frame_color(
    style: &Style,
    state: FrameColorState,
    mode: InputMode,
    session_is_mirrored: bool,
) -> Option<(PaletteColor, usize)> {
    let FrameColorState {
        host_colors,
        frame_color_override,
        waiting_pulse,
        pane_is_focused,
        pane_is_in_group,
        mouse_is_hovering_over_pane,
        multiple_users_exist_in_session,
        color_slot,
    } = state;
    let (foreground, _) = style.chrome_colors().unwrap_or(host_colors);
    if let Some((override_color, strength)) = frame_color_override.filter(|_| !pane_is_in_group) {
        // a fading override blends towards whatever this pane's frame would be without it, so a
        // bell settles back into the normal colour instead of snapping off it
        let settled = frame_color(
            style,
            FrameColorState {
                host_colors,
                frame_color_override: None,
                waiting_pulse: None,
                pane_is_focused,
                pane_is_in_group,
                mouse_is_hovering_over_pane,
                multiple_users_exist_in_session,
                color_slot,
            },
            mode,
            session_is_mirrored,
        );
        if strength <= 0.0 || strength.is_nan() {
            return settled;
        }
        let base = settled.map(|(color, _)| color).unwrap_or(foreground);
        return Some((blend(base, override_color, strength), 10));
    }
    let base = if pane_is_in_group && !pane_is_focused {
        Some((style.colors.frame_highlight.emphasis_0, 6))
    } else if pane_is_in_group && pane_is_focused {
        Some((style.colors.frame_highlight.emphasis_1, 8))
    } else if pane_is_focused {
        match mode {
            InputMode::Normal | InputMode::Locked => {
                if session_is_mirrored || !multiple_users_exist_in_session {
                    Some((style.colors.frame_selected.base, 8))
                } else {
                    color_slot.map(|slot| (slot.colors(style.colors.multiplayer_user_colors).0, 8))
                }
            },
            _ => Some((style.colors.frame_highlight.base, 8)),
        }
    } else if mouse_is_hovering_over_pane {
        Some((style.colors.ribbon_unselected.emphasis_1, 4))
    } else {
        style.colors.frame_unselected.map(|frame| (frame.base, 0))
    };
    if let Some(strength) = waiting_pulse.filter(|strength| *strength > 0.0) {
        let (color, precedence) = base.unwrap_or((foreground, 0));
        let rgb = |color| match color {
            PaletteColor::Rgb(rgb) => rgb,
            PaletteColor::EightBit(index) => yinz_types::colors::eightbit_to_rgb(index),
        };
        let start = rgb(color);
        let mut target = style.colors.text_unselected.base;
        if rgb(target) == start {
            target = style.colors.frame_selected.base;
        }
        if rgb(target) == start {
            let (r, g, b) = start;
            let channel = if u16::from(r) + u16::from(g) + u16::from(b) <= 3 * 255 / 2 {
                255
            } else {
                0
            };
            target = PaletteColor::Rgb((channel, channel, channel));
        }
        Some((blend(color, target, strength), precedence + 1))
    } else {
        base
    }
}

#[cfg(test)]
#[path = "./unit/frame_color_tests.rs"]
mod frame_color_tests;
