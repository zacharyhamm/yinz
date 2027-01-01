//! Composing pane layers, frames, and host cursor state.
use crate::plugins::PluginInstruction;

use super::{pane_tabs, HostCursorState, HostStream, Tab};
use crate::output::CharacterChunk;
use crate::output::Output;
use crate::output::PaneGridInputs;
use crate::output::PanePass;
use crate::panes::PaneId;
use crate::panes::EMPTY_TERMINAL_CHARACTER;
use crate::ui::damage::overlay_damage;
use crate::ui::damage::CellRect;
use crate::ClientId;
use std::borrow::Cow;
use std::collections::HashMap;
use std::collections::HashSet;
use std::time::Duration;
use std::time::Instant;
use yinz_panes::resize_pty;
use yinz_panes::ui::{boundaries::Boundaries, pane_boundaries_frame::PaneFrame};
use yinz_runtime::errors::prelude::*;
use yinz_types::internal_ids::PluginId;
use yinz_types::pane_size::{Offset, PaneGeom, TerminalSize};
use yinz_types::structured_render::{CellDensity, PaneRect, TextScale};

/// A density change can resize the grid inside a fixed rectangle, move the rectangle, or both.
#[derive(Default)]
pub struct PaneDensityChanges {
    pub grid_changed: bool,
    pub geometry_changed: bool,
}

/// Fit `limit` whole agent cells in normal columns, keeping at least 70% of the normal width.
fn agent_width_limit(limit: usize, density: Option<CellDensity>) -> usize {
    let Some(density) = density.filter(|d| d.normal.0 > 0 && d.cell.0 > 0) else {
        return limit;
    };
    let pixels = limit as u128 * u128::from(density.cell.0);
    let measured = pixels.div_ceil(u128::from(density.normal.0));
    let minimum = (limit as u128 * 7).div_ceil(10);
    usize::try_from(measured.max(minimum)).unwrap_or(usize::MAX)
}

/// Panes sharing a rectangle need room for the widest agent in it.
fn share_agent_width(
    limits: &mut HashMap<PaneId, usize>,
    members: impl Iterator<Item = PaneId> + Clone,
) -> bool {
    let Some(limit) = members
        .clone()
        .filter_map(|id| limits.get(&id))
        .copied()
        .max()
    else {
        return false;
    };
    let mut changed = false;
    for id in members {
        changed |= limits.insert(id, limit) != Some(limit);
    }
    changed
}

/// The frames a cursor pass places cursors in.
#[derive(Clone, Copy)]
enum CursorStream {
    /// Each connected client's own frame.
    AllClients,
    /// One client's own frame, composed alone.
    Client(ClientId),
    /// The watchers' frame, built from the panes of the client they follow.
    Watchers(ClientId),
}

impl CursorStream {
    fn only_client(self) -> Option<ClientId> {
        match self {
            CursorStream::AllClients => None,
            CursorStream::Client(client) | CursorStream::Watchers(client) => Some(client),
        }
    }
}

/// The frames and boundaries a client was last drawn, which decide what the next pass draws it.
pub struct DrawnChrome {
    frames: HashMap<PaneId, PaneFrame>,
    boundaries: Option<Boundaries>,
}

/// Chrome that a client's watchers have to be drawn, because only the client was.
#[derive(Default)]
pub struct ChromeReplay {
    pub frames: HashSet<PaneId>,
    pub boundaries: bool,
}

impl Tab {
    /// Draw this tab: its tiled panes and chrome, then the floating layer and the overlays above
    /// it, then the cursor.
    ///
    /// The cursor goes last so that it is placed once everything contributing to the frame is in
    /// the output, rather than wherever the last character chunk happened to land. A caller that
    /// paints *above* the tabs - the session's toasts do - must therefore not use this: it has to
    /// call `render_panes` for every tab, paint its own layer, and only then place the cursor with
    /// `render_cursor_last`. See `Screen::render_to_clients`. Production always does, so this is
    /// only for tests that draw one tab on its own.
    #[cfg(test)]
    pub fn render(
        &mut self,
        output: &mut Output,
        client_id_override: Option<ClientId>,
    ) -> Result<()> {
        self.render_panes(output, client_id_override)?;
        self.render_cursor_last(output, client_id_override);
        Ok(())
    }

    // Pane tabs and floating lists copy the displayed frame after packing. Use
    // that frame now, while a hidden agent may still have the previous insets.
    fn shared_agent_frame(&self, id: PaneId) -> Option<Offset> {
        let tabs = self.get_pane_with_id(id)?.pane_tabs();
        let owner = tabs.map_or(id, |tabs| tabs.pane_id);
        if let Some(stack) = self.stack_list_id_of_member(&owner)
            && let Some(list) = self.stack_lists.get(&stack)
            && let Some(visible) = self.floating_panes.get_pane(list.visible)
        {
            return Some(visible.get_content_offset());
        }
        Some(self.get_pane_with_id(tabs?.pane_id)?.get_content_offset())
    }

    fn agent_outer_width_limits(&self, ids: &[PaneId]) -> HashMap<PaneId, usize> {
        if self.max_agent_width < 80 {
            return HashMap::new();
        }
        // The solver shares outer rectangles. Include each agent's frame before
        // comparing widths, then convert back to content limits for each member.
        let mut limits: HashMap<_, _> = ids
            .iter()
            .filter_map(|&id| {
                let pane = self.get_pane_with_id(id)?;
                let term = pane.terminal()?;
                (self.pane_is_agent(id) || term.is_detected_agent()).then(|| {
                    let offset = self
                        .shared_agent_frame(id)
                        .unwrap_or_else(|| pane.get_content_offset());
                    let content = agent_width_limit(self.max_agent_width, term.density_for_width());
                    (
                        id,
                        content
                            .saturating_add(offset.left)
                            .saturating_add(offset.right),
                    )
                })
            })
            .collect();
        if limits.is_empty() {
            return limits;
        }
        // A stack member can itself have pane tabs. Each pass only adds a member or
        // raises a limit, so even overlapping groups settle on their widest agent.
        loop {
            let mut changed = false;
            for tabs in self.pane_tabs.values() {
                if self.get_pane_with_id(tabs.info.pane_id).is_some() {
                    let members = tabs.info.tabs.iter().filter_map(|tab| tab.pane_id());
                    changed |= share_agent_width(&mut limits, members.chain([tabs.info.pane_id]));
                }
            }
            for list in self.stack_lists.values() {
                changed |= share_agent_width(&mut limits, list.members.iter().copied());
            }
            if limits.len() > 1 {
                // Ordinary members follow the solver's shared width without a cap.
                let mut stacks: HashMap<_, Vec<_>> = HashMap::new();
                for (id, pane) in self.tiled_panes.get_panes() {
                    if let Some(stack) = pane.current_geom().stacked
                        && limits.contains_key(id)
                    {
                        stacks.entry(stack).or_default().push(*id);
                    }
                }
                for members in stacks.values() {
                    changed |= share_agent_width(&mut limits, members.iter().copied());
                }
            }
            if !changed {
                return limits;
            }
        }
    }

    fn share_render_width(
        &self,
        widths: &mut HashMap<PaneId, (usize, usize)>,
        owner: PaneId,
        members: impl Iterator<Item = PaneId>,
    ) {
        // Unanchored floats have no explicit width. Their hidden siblings may
        // still have the old base geometry when the screen publishes a resize.
        let width = widths.get(&owner).copied().or_else(|| {
            let pane = self.floating_panes.get_pane(owner)?;
            if pane.max_content_width() == 0 {
                return None;
            }
            let geom = pane.constrain_content_width(pane.current_geom());
            Some((geom.x, geom.cols.as_usize()))
        });
        if let Some(width) = width {
            widths.extend(members.filter(|&id| id != owner).map(|id| (id, width)));
        }
    }

    /// Record every new measurement before packing shared rectangles. A pane's PTY size
    /// already reflects a requested density, even before its emulator adopts it.
    /// Return committed changes even if solving or delivering a size failed.
    pub fn set_pane_densities(
        &mut self,
        requests: impl IntoIterator<Item = (PaneId, Option<CellDensity>)>,
    ) -> (PaneDensityChanges, Result<()>) {
        let mut previous_sizes = HashMap::new();
        for (id, density) in requests {
            if let Some(pane) = self.get_pane_with_id_mut(id)
                && let Some(previous) = pane.request_density(density)
            {
                previous_sizes.entry(id).or_insert(previous);
            }
        }
        if previous_sizes.is_empty() {
            return (
                PaneDensityChanges::default(),
                self.send_pending_pane_resizes(),
            );
        }
        self.apply_agent_pane_widths(&previous_sizes)
    }

    pub(super) fn update_agent_pane_widths(&mut self) -> Result<()> {
        self.apply_agent_pane_widths(&HashMap::new()).1
    }

    fn apply_agent_pane_widths(
        &mut self,
        previous_sizes: &HashMap<PaneId, TerminalSize>,
    ) -> (PaneDensityChanges, Result<()>) {
        let ids = self.get_all_pane_ids();
        let outer_limits = self.agent_outer_width_limits(&ids);
        let shared = *self.character_cell_size.borrow();
        let mut before = Vec::with_capacity(ids.len());
        for id in ids {
            let outer = outer_limits.get(&id).copied();
            let frame = outer.and_then(|_| self.shared_agent_frame(id));
            if let Some(pane) = self.get_pane_with_id_mut(id) {
                let size = previous_sizes
                    .get(&id)
                    .copied()
                    .unwrap_or_else(|| pane.pty_size(shared));
                let mut offset = pane.get_content_offset();
                if let Some(frame) = frame {
                    // Header and pane-tab refresh still own the vertical offsets.
                    offset.left = frame.left;
                    offset.right = frame.right;
                }
                before.push((id, pane.render_geom(), size, offset));
                pane.request_max_content_width(
                    outer
                        .unwrap_or(0)
                        .saturating_sub(offset.left)
                        .saturating_sub(offset.right),
                );
            }
        }
        // Even on a solver error, apply the pending limits and densities to the grids.
        let (mut widths, result) = match self.tiled_panes.agent_widths() {
            Ok(widths) => (widths, Ok(())),
            Err(error) => (HashMap::new(), Err(error)),
        };
        widths.extend(self.floating_panes.agent_widths());
        widths.extend(self.overlay_panes.agent_widths());
        // A hidden stack member may in turn have suppressed pane-tab siblings.
        for list in self.stack_lists.values() {
            self.share_render_width(&mut widths, list.visible, list.members.iter().copied());
        }
        for tabs in self.pane_tabs.values() {
            let members = tabs.info.tabs.iter().filter_map(|tab| tab.pane_id());
            self.share_render_width(&mut widths, tabs.info.pane_id, members);
        }
        let mut changes = PaneDensityChanges::default();
        let mut repaint = false;
        for (id, geom, size, offset) in before {
            let Some(pane) = self.get_pane_with_id_mut(id) else {
                continue;
            };
            let width = widths.get(&id).copied();
            repaint |= pane.render_width() != width;
            if pane.apply_render_width(width, offset, geom) {
                changes.geometry_changed = true;
            } else if previous_sizes.contains_key(&id) && pane.apply_density() {
                changes.grid_changed = true;
            } else {
                continue;
            }
            if size != pane.pty_size(shared) {
                changes.grid_changed = true;
                self.pending_pane_resizes.insert(id);
            }
        }
        if repaint || changes.geometry_changed {
            self.set_should_clear_display_before_rendering();
            self.set_force_render();
        }
        (changes, result.and(self.send_pending_pane_resizes()))
    }

    /// Retry only failed sends, using each surviving pane's latest size.
    fn send_pending_pane_resizes(&mut self) -> Result<()> {
        let mut result = Ok(());
        for id in std::mem::take(&mut self.pending_pane_resizes) {
            let Some(pane) = self.get_pane_with_id(id) else {
                continue;
            };
            let resized = resize_pty!(pane, self.senders, self.character_cell_size)
                .with_context(|| format!("failed to resize pane {id:?}"));
            if resized.is_err() {
                self.pending_pane_resizes.insert(id);
            }
            result = result.and(resized);
        }
        result
    }

    pub fn expire_pending_agent_escapes(&mut self, now: Instant) {
        self.pending_agent_escapes
            .retain(|_, first| now.duration_since(*first) < Duration::from_secs(1));
    }

    /// Take the session's `agent_double_escape` setting from a reconfigure, forgetting every
    /// escape waiting for its pair: one pressed under the old setting must not pair with one
    /// pressed under the new.
    pub fn set_agent_double_escape(&mut self, enabled: bool) {
        self.agent_double_escape = enabled;
        self.pending_agent_escapes.clear();
    }

    /// Re-assert the session's `agent_double_escape` setting, keeping pending escapes. The
    /// screen does this on every pass of its event loop.
    pub fn sync_agent_double_escape(&mut self, enabled: bool) {
        self.agent_double_escape = enabled;
    }

    /// Forget every escape `client_id` pressed in this tab that is waiting for its pair.
    /// Returns whether there were any, and so whether panes still show their hint.
    pub fn forget_agent_escapes_for(&mut self, client_id: ClientId) -> bool {
        let before = self.pending_agent_escapes.len();
        self.pending_agent_escapes
            .retain(|(client, _), _| *client != client_id);
        self.pending_agent_escapes.len() != before
    }

    /// Keep only the pending escapes whose client and pane `keep` accepts.
    pub fn retain_agent_escapes(&mut self, mut keep: impl FnMut(&ClientId, &PaneId) -> bool) {
        self.pending_agent_escapes
            .retain(|(client, pane), _| keep(client, pane));
    }

    pub fn pending_agent_escape_count(&self) -> usize {
        self.pending_agent_escapes.len()
    }

    pub fn has_pending_agent_escapes(&self) -> bool {
        !self.pending_agent_escapes.is_empty()
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn agent_double_escape(&self) -> bool {
        self.agent_double_escape
    }

    /// Record an escape `client_id` pressed in `pane_id` at `at`, as if it were waiting for its
    /// pair.
    #[cfg(any(test, feature = "test-support"))]
    pub fn insert_pending_agent_escape(
        &mut self,
        client_id: ClientId,
        pane_id: PaneId,
        at: Instant,
    ) {
        self.pending_agent_escapes.insert((client_id, pane_id), at);
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn has_pending_agent_escape(&self, client_id: ClientId, pane_id: PaneId) -> bool {
        self.pending_agent_escapes
            .contains_key(&(client_id, pane_id))
    }

    /// Everything `render` draws except the cursor.
    pub fn render_panes(
        &mut self,
        output: &mut Output,
        client_id_override: Option<ClientId>,
    ) -> Result<()> {
        // Watchers of an attached client see what its own pass drew. Once it has left, the
        // watchers' pass is the only one that draws its panes.
        output.pane_pass = match client_id_override {
            Some(client) if self.has_connected_client(&client) => PanePass::Replay,
            _ => PanePass::Everyone,
        };
        self.sync_tab_bar_height()?;
        let transfers: Vec<_> = self
            .get_all_pane_ids()
            .into_iter()
            .filter_map(|id| {
                self.get_pane_with_id_mut(id)
                    .and_then(pane_tabs::take_carry)
            })
            .collect();
        for transfer in transfers {
            self.pane_tabs.insert(transfer.tabs.info.id, transfer.tabs);
            self.suppressed_panes.extend(transfer.children);
        }
        let client = self.connected_clients.first();
        if let Some(client) = client {
            let pending: Vec<_> = self
                .get_all_pane_ids()
                .into_iter()
                .filter_map(|id| {
                    self.get_pane_with_id_mut(id)
                        .and_then(|pane| pane.take_pane_tabs_layout())
                        .map(|layout| (id, layout))
                })
                .collect();
            for (id, layout) in pending {
                let existing = layout.active;
                self.mount_pane_tabs(id, layout, existing, client)?;
            }
        }
        self.expire_pending_agent_escapes(Instant::now());
        for pane_id in self.get_all_pane_ids() {
            let clients = self
                .pending_agent_escapes
                .keys()
                .filter_map(|(client, pane)| (*pane == pane_id).then_some(*client))
                .collect();
            if let Some(pane) = self.get_terminal_mut(pane_id) {
                pane.set_pending_agent_escape_clients(clients);
            }
        }
        // A failed retry must not prevent drawing the already committed layout.
        let retrying = !self.pending_pane_resizes.is_empty();
        let resized = self.update_agent_pane_widths();
        if retrying {
            resized
                .context("retry pending pane sizes during render")
                .non_fatal();
        } else {
            resized?;
        }
        self.sync_pane_tabs()?;
        self.sync_pane_tab_titles();
        self.feed_queues_at_bottom();
        self.render_layers(output, client_id_override)?;
        if client_id_override.is_none() {
            self.render_client_repaints(output)?;
        }
        Ok(())
    }

    /// Paint this frame's clients and flush their translucent composition.
    fn render_layers(
        &mut self,
        output: &mut Output,
        client_id_override: Option<ClientId>,
    ) -> Result<()> {
        self.render_tiled_panes_and_chrome(output, client_id_override)?;
        self.render_floating_panes_and_overlays(output, client_id_override)?;
        let expanded = self.expanded_areas();
        for client in self.clients_in_frame(client_id_override) {
            // Panes under an expanded one are drawn too, and give their titles.
            output.retain_pane_titles(client, |title| {
                let row = CellRect {
                    x: title.x,
                    y: title.y,
                    cols: title.cols,
                    rows: 1,
                };
                !is_behind_expanded(&expanded, self.pane_z_index(title.pane), &row)
            });
            let Some((x, y, true)) = self.get_active_terminal_cursor_position(client) else {
                continue;
            };
            let z_index = self.active_pane_z_index(client);
            if output.cursor_is_visible(x, y, z_index, client) {
                output.protect_translucent_cursor_cell(client, x, y, z_index);
            }
        }
        output.finish_translucent_composition();
        Ok(())
    }

    /// Draw everything `client_id` sees of this tab except the cursor, for a frame that only it
    /// is sent, and leave what the other viewers have and are owed as it was. Finish the frame
    /// with `recover_client_cursor`. The tab's layout is not brought up to date; a render for
    /// all clients does that.
    ///
    /// Returns whether a pane now needs a render for all clients, because its synchronized
    /// output lapsed during this one.
    pub fn recover_client(
        &mut self,
        output: &mut Output,
        client_id: ClientId,
        clear_display: bool,
    ) -> Result<bool> {
        let damage = std::mem::take(&mut self.pending_render_damage);
        let shared: Vec<_> = self
            .kitty_visible_pane_ids()
            .into_iter()
            .filter_map(|id| Some((id, self.get_terminal(id)?.shared_render_state())))
            .collect();
        output.pane_pass = PanePass::OneClient;
        self.prepare_full_render_for_client(client_id);
        if clear_display {
            output.add_pre_vte_instruction_to_client(client_id, "\u{1b}[m\u{1b}[2J");
            output.mark_host_display_cleared_for_client(client_id);
        }
        let rendered = self.render_layers(output, Some(client_id));
        let mut needs_render = false;
        for (id, state) in shared {
            if let Some(pane) = self.get_terminal_mut(id) {
                needs_render |= pane.finish_client_recovery(state);
            }
        }
        self.pending_render_damage = damage;
        rendered.map(|()| needs_render)
    }

    pub fn drawn_chrome(&self, client_id: ClientId) -> DrawnChrome {
        DrawnChrome {
            frames: self
                .get_all_pane_ids()
                .into_iter()
                .filter_map(|id| {
                    let frame = self.get_pane_with_id(id)?.last_frame(client_id)?;
                    Some((id, frame.clone()))
                })
                .collect(),
            boundaries: self.tiled_panes.last_boundaries(client_id).cloned(),
        }
    }

    /// Add to `replay` the chrome drawn differently for `client_id` since `before`. The next pass
    /// finds it already drawn, so it would not reach the client's watchers with that pass.
    pub fn replay_changed_chrome(
        &self,
        client_id: ClientId,
        before: &DrawnChrome,
        replay: &mut ChromeReplay,
    ) {
        replay
            .frames
            .extend(self.get_all_pane_ids().into_iter().filter(|id| {
                self.get_pane_with_id(*id)
                    .and_then(|pane| pane.last_frame(client_id))
                    .is_some_and(|frame| before.frames.get(id) != Some(frame))
            }));
        replay.boundaries |= self
            .tiled_panes
            .last_boundaries(client_id)
            .is_some_and(|drawn| drawn.changed_since(before.boundaries.as_ref()));
    }

    /// Place the cursor of a frame `recover_client` drew, stated from scratch.
    pub fn recover_client_cursor(&mut self, output: &mut Output, client_id: ClientId) {
        // The watchers' stream has its own entry, which stays true.
        self.forget_host_stream(HostStream::Client(client_id));
        self.render_cursor_to(output, CursorStream::Client(client_id));
    }

    pub fn request_client_repaint(&mut self, client_id: ClientId, clear_display: bool) {
        *self.client_repaints.entry(client_id).or_default() |= clear_display;
    }

    /// Prepare a full pass without invalidating another client's plugin grid or frame caches.
    pub fn prepare_full_render_for_client(&mut self, client_id: ClientId) {
        self.tiled_panes.invalidate_boundaries(client_id);
        self.tiled_panes.invalidate_frames(client_id);
        // Hidden stack members still draw headers, but are absent from the visible pane pass.
        for (pane_id, suppressed) in &mut self.suppressed_panes {
            if self.stack_list_of_member.contains_key(pane_id) {
                suppressed.pane.invalidate_frame(client_id);
            }
        }
        let display = self.display_area.get();
        self.pending_render_damage.push(CellRect {
            x: 0,
            y: 0,
            cols: display.cols,
            rows: display.rows,
        });
        for pane_id in self.kitty_visible_pane_ids() {
            if let Some(pane) = self.get_pane_with_id_mut(pane_id) {
                pane.prepare_full_render_for_client(client_id);
            }
        }
    }

    /// The one-client twin of `force_render_panes_intersecting`.
    fn prepare_render_intersecting_for_client(&mut self, client_id: ClientId, damage: &[CellRect]) {
        self.pending_render_damage.extend_from_slice(damage);
        for pane_id in self.kitty_visible_pane_ids() {
            if let Some(pane) = self.get_pane_with_id_mut(pane_id)
                && damage
                    .iter()
                    .any(|rect| rect.intersects_geom(&pane.render_geom()))
            {
                pane.prepare_full_render_for_client(client_id);
            }
        }
    }

    fn render_client_repaints(&mut self, output: &mut Output) -> Result<()> {
        // Consume normal dirty contents first. Each targeted pass then consumes its shared
        // terminal dirty state before another frame can send it to existing viewers.
        let clients: Vec<_> = self.client_repaints.keys().copied().collect();
        for client_id in clients {
            if !self.has_connected_client(&client_id) {
                self.client_repaints.remove(&client_id);
                continue;
            }
            let saved_replay: Vec<_> = if output
                .pane_change_client
                .is_some_and(|followed| followed != client_id)
            {
                self.kitty_visible_pane_ids()
                    .into_iter()
                    .filter_map(|id| {
                        self.get_pane_with_id_mut(id)
                            .and_then(|pane| pane.take_rendered_lines())
                            .map(|replay| (id, replay))
                    })
                    .collect()
            } else {
                vec![]
            };
            self.prepare_full_render_for_client(client_id);
            if self.client_repaints[&client_id] {
                output.add_pre_vte_instruction_to_client(client_id, "\u{1b}[m\u{1b}[2J");
                output.mark_host_display_cleared_for_client(client_id);
            }
            let pass = std::mem::replace(&mut output.pane_pass, PanePass::OneClient);
            let rendered = self.render_layers(output, Some(client_id));
            output.pane_pass = pass;
            for (id, replay) in saved_replay {
                if let Some(pane) = self.get_pane_with_id_mut(id) {
                    pane.restore_rendered_lines(replay);
                }
            }
            rendered?;
            self.client_repaints.remove(&client_id);
        }
        Ok(())
    }

    pub(super) fn render_tiled_panes_and_chrome(
        &mut self,
        output: &mut Output,
        client_id_override: Option<ClientId>,
    ) -> Result<()> {
        let same_worktree_panes = self.same_worktree_panes(client_id_override);
        let err_context = || "failed to render tab".to_string();

        let connected_clients: HashSet<ClientId> = self
            .clients_in_frame(client_id_override)
            .into_iter()
            .collect();

        if connected_clients.is_empty() {
            // A pane moved into a tab nobody views must not keep a size from its old one.
            self.sync_pane_grids_for_pass(output, &connected_clients);
            return Ok(());
        }
        let translucent = self
            .overlay_panes
            .translucent_layers(self.floating_layer_count(), self.background_opacity);
        if !translucent.is_empty() {
            // ponytail: repaint intersecting panes on each requested frame; add persistent cell
            // caches only if measured panel repaint cost warrants their invalidation machinery.
            let rects: Vec<_> = translucent.iter().map(|(_, rect, _)| *rect).collect();
            match client_id_override {
                Some(client_id) => self.prepare_render_intersecting_for_client(client_id, &rects),
                None => self.force_render_panes_intersecting(&rects),
            }
            let palette = *self.terminal_emulator_colors.borrow();
            output.begin_translucent_composition(
                &connected_clients,
                translucent,
                palette.fg,
                palette.bg,
                self.style.colors.text_unselected.background,
                &self.terminal_emulator_color_codes.borrow(),
            );
        }
        let floating_panes_stack = self.occlusion_stack();
        output.add_clients(
            &connected_clients,
            self.link_handler.clone(),
            floating_panes_stack,
        );
        // Floating-only tabs can still have tiled chrome, even without tiled focus.
        let has_active_tiled_panes = self.tiled_panes.has_active_panes();
        if has_active_tiled_panes && self.stacked_pane_list_is_active() {
            self.groupify_all();
        }
        self.reserve_floating_stack_headers();
        self.sync_pane_grids_for_pass(output, &connected_clients);
        self.update_active_panes_in_pty_thread()
            .with_context(err_context)?;

        let current_pane_group: HashMap<ClientId, Vec<PaneId>> =
            { self.current_pane_group.borrow().clone_inner() };
        let display = self.display_area.get();
        let repaints_whole_tab = self.pending_render_damage.contains(&CellRect {
            x: 0,
            y: 0,
            cols: display.cols,
            rows: display.rows,
        });
        if !self.pending_render_damage.is_empty() {
            // Margin clearing also covers gutter borders outside the pane geometry.
            for client in &connected_clients {
                self.tiled_panes.invalidate_boundaries(*client);
            }
            let rect = |geom: PaneGeom| CellRect {
                x: geom.x,
                y: geom.y,
                cols: geom.cols.as_usize(),
                rows: geom.rows.as_usize(),
            };
            let mut margin = EMPTY_TERMINAL_CHARACTER;
            margin.styles.update(|styles| {
                styles.background = Some(self.style.pane_surround().into());
            });
            let margin_chunks = |damage: &[CellRect], covered: &[CellRect]| {
                overlay_damage(damage, covered)
                    .into_iter()
                    .flat_map(|rect| {
                        let margin = &margin;
                        (rect.y..rect.y + rect.rows).map(move |y| {
                            CharacterChunk::new(vec![margin.clone(); rect.cols], rect.x, y)
                        })
                    })
                    .collect()
            };
            let covered: Vec<_> = self
                .tiled_panes
                .get_panes()
                .filter(|(id, _)| !self.tiled_panes.panes_to_hide_contains(**id))
                .map(|(_, pane)| rect(pane.render_geom()))
                .collect();
            output
                .add_character_chunks_to_multiple_clients(
                    margin_chunks(&self.pending_render_damage, &covered),
                    self.clients_in_frame(client_id_override).into_iter(),
                    None,
                )
                .context("failed to repaint tab margins")?;

            // Fullscreen margins occlude tiled output, so clear them at their own layer.
            if let Some(stack) = self.occlusion_stack() {
                for (index, rendered) in self.fullscreen_layers() {
                    let bounds = rect(stack.layers[index]);
                    let damage: Vec<_> = self
                        .pending_render_damage
                        .iter()
                        .filter_map(|damage| {
                            let x = damage.x.max(bounds.x);
                            let y = damage.y.max(bounds.y);
                            let right = (damage.x + damage.cols).min(bounds.x + bounds.cols);
                            let bottom = (damage.y + damage.rows).min(bounds.y + bounds.rows);
                            (x < right && y < bottom).then(|| CellRect {
                                x,
                                y,
                                cols: right - x,
                                rows: bottom - y,
                            })
                        })
                        .collect();
                    output
                        .add_character_chunks_to_multiple_clients(
                            margin_chunks(&damage, &[rect(rendered)]),
                            self.clients_in_frame(client_id_override).into_iter(),
                            Some(index + 1),
                        )
                        .context("failed to repaint fullscreen margins")?;
                }
            }
            if output
                .pane_change_client
                .is_some_and(|client| connected_clients.contains(&client))
            {
                output
                    .rendered_margin_damage
                    .extend_from_slice(&self.pending_render_damage);
            }
            self.pending_render_damage.clear();
        }
        if self.tiled_panes.has_panes() {
            self.tiled_panes
                .render(
                    output,
                    self.floating_panes.panes_are_visible(),
                    crate::ui::pane_contents_and_ui::PaneHover {
                        panes: &self.mouse_hover_pane_id,
                        effects: self.mouse_options.mouse_hover_effects,
                    },
                    current_pane_group,
                    client_id_override,
                    &self.mouse_help_text_visible,
                    self.mouse_options.mouse_scroll_resize,
                    &same_worktree_panes,
                    &self.mode_info,
                )
                .with_context(err_context)?;
            self.render_stack_list_headers(output, client_id_override, false)
                .with_context(err_context)?;
        }
        // the floating panes are *not* rendered here - they draw over the tiled ones, see
        // `render_floating_panes_and_overlays`

        if output.has_rendered_assets() || self.should_clear_display_before_rendering {
            self.hide_cursor_and_clear_display_as_needed(
                output,
                client_id_override,
                repaints_whole_tab,
            );
        }

        self.ctrl_wheel_text_clients
            .clone_from(&output.ctrl_wheel_text_clients);
        self.emit_hint_text_if_changed().with_context(err_context)?;
        self.emit_active_pane_scroll_if_changed()
            .with_context(err_context)?;

        Ok(())
    }

    /// Give the floating stack lists the rows of their headers back, which a pass over all floating
    /// frames takes away. It changes the size of the content, so it comes before the pane grids.
    fn reserve_floating_stack_headers(&mut self) {
        if !self.has_floating_panes_to_render() {
            return;
        }
        let lists: Vec<_> = self
            .stack_lists
            .iter()
            .filter_map(|(id, list)| self.floating_panes.get_pane(list.visible).map(|_| *id))
            .collect();
        for id in lists {
            self.resize_stack_list_hidden_members(id);
        }
    }

    /// The expanded panes' places in the occlusion stack, each with the part of that layer it
    /// draws in. A width limit leaves the rest of the layer blank.
    fn fullscreen_layers(&self) -> Vec<(usize, PaneGeom)> {
        let mut layers = Vec::new();
        if let Some(id) = self.floating_panes.fullscreen_pane_id()
            && let Some(index) = self.floating_panes.get_pane_z_index(id)
            && let Some(pane) = self.floating_panes.get_pane(id)
        {
            layers.push((index, pane.render_geom()));
        }
        if self.overlays_are_rendered() {
            for id in self.overlay_panes.fullscreen_pane_ids() {
                if let Some(index) = self.overlay_panes.get_pane_z_index(id)
                    && let Some(geom) = self.overlay_panes.outer_geom(id)
                {
                    layers.push((index + self.floating_layer_count(), geom));
                }
            }
        }
        layers.sort_by_key(|(index, _)| *index);
        layers.dedup_by_key(|(index, _)| *index);
        layers
    }

    /// The expanded panes' places in the occlusion stack, each with all it hides. The window draws a
    /// grid or a title of its own size wherever no pane of the geometry covers it, and so also
    /// beside an expanded pane that a width limit makes narrower than that.
    fn expanded_areas(&self) -> Vec<(usize, PaneGeom)> {
        let stack = self.occlusion_stack().map_or(vec![], |stack| stack.layers);
        self.fullscreen_layers()
            .into_iter()
            .filter_map(|(index, _)| Some((index, *stack.get(index)?)))
            .collect()
    }

    /// The panes that a viewer of this tab can see: those on screen, except what an expanded pane
    /// hides entirely. One that an ordinary floating pane covers counts as seen.
    pub fn pane_ids_in_sight(&self) -> HashSet<PaneId> {
        let mut in_sight = self.kitty_visible_pane_ids();
        let mut expanded = self.expanded_areas();
        if expanded.is_empty() {
            return in_sight;
        }
        // What is behind a translucent overlay shows through. Its layers count from 1.
        for (layer, ..) in self
            .overlay_panes
            .translucent_layers(self.floating_layer_count(), self.background_opacity)
        {
            expanded.retain(|(index, _)| index + 1 != layer);
        }
        in_sight.retain(|id| {
            let Some(geom) = self.get_pane_with_id(*id).map(|pane| pane.current_geom()) else {
                return true;
            };
            let z_index = self.pane_z_index(*id);
            !expanded
                .iter()
                .any(|(index, area)| Some(*index) > z_index && geom_holds(area, &geom))
        });
        in_sight
    }

    /// The terminals whose program wants to hear when its pane is hidden or shown.
    pub fn panes_reporting_visibility(&self) -> Vec<PaneId> {
        let mut pane_ids = self.get_all_pane_ids();
        pane_ids.retain(|id| {
            self.get_terminal(*id)
                .is_some_and(|terminal| terminal.reports_visibility())
        });
        pane_ids
    }

    /// Draw this tab's floating panes and then its overlays.
    ///
    /// The overlays go last, and with a z-index offset of the floating layer count, because
    /// `occlusion_stack` concatenates the two in that order and a pane's z-index is its absolute
    /// position in that one flat list.
    pub(super) fn render_floating_panes_and_overlays(
        &mut self,
        output: &mut Output,
        client_id_override: Option<ClientId>,
    ) -> Result<()> {
        let same_worktree_panes = self.same_worktree_panes(client_id_override);
        if self.has_floating_panes_to_render() {
            let stack_list_header_rows = self
                .stack_lists
                .values()
                .filter(|list| self.floating_stack_headers_visible(list))
                .map(|list| (list.visible, list.members.len()))
                .collect();
            self.floating_panes.render(
                output,
                crate::ui::pane_contents_and_ui::PaneHover {
                    panes: &self.mouse_hover_pane_id,
                    effects: self.mouse_options.mouse_hover_effects,
                },
                self.current_pane_group.borrow().clone_inner(),
                client_id_override,
                &self.mouse_help_text_visible,
                self.mouse_options.mouse_scroll_resize,
                &same_worktree_panes,
                &stack_list_header_rows,
                &self.mode_info,
            )?;
        }
        if self.has_floating_panes_to_render() {
            self.render_stack_list_headers(output, client_id_override, true)?;
        }
        if self.overlays_are_rendered() {
            let z_index_offset = self.floating_layer_count();
            self.overlay_panes.render(
                output,
                crate::ui::pane_contents_and_ui::PaneHover {
                    panes: &self.mouse_hover_pane_id,
                    effects: self.mouse_options.mouse_hover_effects,
                },
                self.current_pane_group.borrow().clone_inner(),
                client_id_override,
                &self.mouse_help_text_visible,
                self.mouse_options.mouse_scroll_resize,
                z_index_offset,
                &same_worktree_panes,
                &self.mode_info,
            )?;
        }
        Ok(())
    }

    /// The condition `render` used to apply before drawing the floating panes inline.
    pub fn has_floating_panes_to_render(&self) -> bool {
        !self.tiled_panes.fullscreen_covers_ui()
            && ((self.floating_panes.panes_are_visible() && self.floating_panes.has_active_panes())
                || self.floating_panes.has_pinned_panes())
    }

    /// Whether the overlays contribute to this frame at all.
    ///
    /// An overlay is drawn for as long as it exists and has not been set aside by `hide_pane`.
    /// There is still no *layer* to raise and no layer visibility to check, and - since Phase 4 -
    /// not even a fullscreen tiled pane to yield to: a UI-covering
    /// fullscreen used to hide overlays, which left a modal focused and invisible, a state the
    /// user has no way out of because the modal is the thing that has the keyboard. An overlay
    /// outranks fullscreen for the same reason it outranks a pinned pane.
    ///
    /// `occlusion_stack` and `render_floating_panes_and_overlays` both gate on this, and must keep
    /// doing so together.
    pub fn overlays_are_rendered(&self) -> bool {
        self.overlay_panes.has_panes()
    }

    /// Position this tab's cursor, once everything that contributes to the frame - every pane, and
    /// any layer painted above them - is in the output.
    pub fn render_cursor_last(
        &mut self,
        output: &mut Output,
        client_id_override: Option<ClientId>,
    ) {
        self.render_cursor_to(
            output,
            client_id_override.map_or(CursorStream::AllClients, CursorStream::Watchers),
        );
    }

    fn render_cursor_to(&mut self, output: &mut Output, stream: CursorStream) {
        let clients_in_this_frame = self.clients_in_frame(stream.only_client());
        if clients_in_this_frame.is_empty() {
            return;
        }
        // each tab's render pointed the output at its own stack, so point it back at ours
        output.set_floating_panes_stack(self.occlusion_stack());
        if output.has_rendered_assets() {
            output.hide_cursor_for_clients(clients_in_this_frame.iter().copied());
        }
        self.render_cursor(output, stream);
    }

    pub(super) fn same_worktree_panes(
        &self,
        client_id_override: Option<ClientId>,
    ) -> HashMap<ClientId, HashSet<PaneId>> {
        self.clients_in_frame(client_id_override)
            .into_iter()
            .filter_map(|client| {
                let focused = self.get_active_pane_id(client)?;
                let root = self.agent_tab.worktrees.get(&focused)?;
                let matching = self
                    .agent_tab
                    .worktrees
                    .iter()
                    .filter_map(|(id, candidate)| {
                        (*id != focused && candidate == root).then_some(*id)
                    })
                    .collect();
                Some((client, matching))
            })
            .collect()
    }

    /// Whose cursor this frame is placing.
    ///
    /// An override names one client and means it: the frame is the watchers', built from that
    /// client's panes and going nowhere near anybody else's terminal. Placing every connected
    /// client's cursor into it would write memo entries for bytes those clients never receive -
    /// and the followed client is not necessarily still connected to this tab, since Screen keeps
    /// following a departed client while watchers remain.
    pub(super) fn clients_in_frame(&self, client_id_override: Option<ClientId>) -> Vec<ClientId> {
        match client_id_override {
            Some(client_id) => vec![client_id],
            None => self.connected_clients.to_vec(),
        }
    }
    fn hide_cursor_and_clear_display_as_needed(
        &mut self,
        output: &mut Output,
        client_id_override: Option<ClientId>,
        repaints_whole_tab: bool,
    ) {
        let connected_clients = self.clients_in_frame(client_id_override);
        output.hide_cursor_for_clients(connected_clients.iter().copied());
        if self.should_clear_display_before_rendering {
            let clear_display = "\u{1b}[m\u{1b}[2J";
            output.add_pre_vte_instruction_to_multiple_clients(
                connected_clients.iter().copied(),
                clear_display,
            );
            output.mark_host_display_cleared_for_clients(connected_clients.iter().copied());
            // A watcher alone can consume the clear; other viewers must still receive it.
            if client_id_override.is_none()
                || self
                    .connected_clients
                    .to_vec()
                    .iter()
                    .all(|client| connected_clients.contains(client))
            {
                self.should_clear_display_before_rendering = false;
            }
            // The clear itself repaints no tiled pane: only a whole-tab repaint satisfies these.
            // Without one, each cleared client gets a targeted repaint later in this pass, so
            // the frame that clears carries every visible row and never relies on old cells.
            for client in connected_clients {
                if repaints_whole_tab {
                    self.client_repaints.remove(&client);
                } else if let Some(clear_display) = self.client_repaints.get_mut(&client) {
                    *clear_display = false;
                } else if client_id_override.is_none() {
                    self.client_repaints.insert(client, false);
                }
            }
        }
    }
    fn active_pane_z_index(&self, client_id: ClientId) -> Option<usize> {
        self.pane_z_index(self.get_active_pane_id(client_id)?)
    }

    /// The pane's place in the occlusion stack. A tiled pane has none.
    fn pane_z_index(&self, pane_id: PaneId) -> Option<usize> {
        // Match the flat floating-then-overlay order used by occlusion_stack and rendering.
        self.floating_panes.get_pane_z_index(pane_id).or_else(|| {
            self.overlay_panes
                .get_pane_z_index(pane_id)
                .filter(|_| self.overlays_are_rendered())
                .map(|index| index + self.floating_layer_count())
        })
    }

    // A host has one title across all pane layers. Use the same focus and
    // destination as the cursor, even if no pane frames are being drawn.
    fn render_window_title(&mut self, output: &mut Output, stream: HostStream) {
        let client = match stream {
            HostStream::Client(id) | HostStream::Watchers(id) => id,
        };
        let Some(pane) = self
            .get_active_pane_id(client)
            .and_then(|id| self.get_pane_with_id(id))
        else {
            self.window_titles.remove(&stream);
            return;
        };
        let mode = self
            .mode_info
            .get(&client)
            .unwrap_or(&self.default_mode_info);
        let title = pane.render_terminal_title(mode.mode, mode.session_name.as_ref());
        if self.window_titles.get(&stream) != Some(&title)
            || output.host_display_cleared_for_client(client)
        {
            output.add_post_vte_instruction_to_client(client, &title);
            self.window_titles.insert(stream, title);
        }
    }

    fn render_cursor(&mut self, output: &mut Output, stream: CursorStream) {
        for client_id in self.clients_in_frame(stream.only_client()) {
            let memo_key = match stream {
                CursorStream::Watchers(_) => HostStream::Watchers(client_id),
                CursorStream::AllClients | CursorStream::Client(_) => {
                    self.submit_pane_grid_cursor(output, client_id);
                    HostStream::Client(client_id)
                },
            };
            // Whatever this frame already painted moved the host's cursor away from where we last
            // put it, so it has to be told again - but only about the parts that actually changed.
            // Read before anything is emitted, so this pass does not see its own instructions.
            self.render_window_title(output, memo_key);
            let frame_moved_cursor = output.frame_moved_cursor_for(client_id);
            let already_hidden_this_frame = output.cursor_was_hidden_for(client_id);
            match self.get_active_terminal_cursor_position(client_id) {
                Some((cursor_position_x, cursor_position_y, is_cursor_visible)) => {
                    let active_pane_z_index = self.active_pane_z_index(client_id);
                    output.set_cursor_coordinates(client_id, cursor_position_x, cursor_position_y);
                    let not_occluded = output.cursor_is_visible(
                        cursor_position_x,
                        cursor_position_y,
                        active_pane_z_index,
                        client_id,
                    );
                    if not_occluded && is_cursor_visible {
                        let desired_cursor_shape = self
                            .get_active_pane(client_id)
                            .map(|ap| ap.cursor_shape_csi())
                            .unwrap_or_default();
                        let last = self.host_cursor_state.get(&memo_key);
                        let position_changed = last
                            .map(|last| {
                                last.position != Some((cursor_position_x, cursor_position_y))
                            })
                            .unwrap_or(true);
                        // Re-sending the shape restarts the host's cursor blink phase, so this is
                        // the one piece that must never be emitted "just in case": on an animated
                        // frame cadence it is what the flicker actually is.
                        let shape_changed = last
                            .map(|last| last.shape.as_ref() != Some(&desired_cursor_shape))
                            .unwrap_or(true);
                        let must_show = already_hidden_this_frame
                            || last.map(|last| !last.visible).unwrap_or(true);
                        let must_goto = frame_moved_cursor || position_changed;

                        if must_show {
                            output.add_post_vte_instruction_to_client(client_id, "\u{1b}[?25h");
                        }
                        if must_goto {
                            let goto_cursor_position = &format!(
                                "\u{1b}[{};{}H\u{1b}[m",
                                cursor_position_y + 1,
                                cursor_position_x + 1,
                            ); // goto row/col
                            output.add_post_vte_instruction_to_client(
                                client_id,
                                goto_cursor_position,
                            );
                        }
                        if shape_changed {
                            output.add_post_vte_instruction_to_client(
                                client_id,
                                &desired_cursor_shape,
                            );
                        }
                        self.host_cursor_state.insert(
                            memo_key,
                            HostCursorState {
                                position: Some((cursor_position_x, cursor_position_y)),
                                shape: Some(desired_cursor_shape),
                                visible: true,
                            },
                        );
                    } else if not_occluded {
                        // Cursor is hidden by the app but not occluded by a floating
                        // pane. Position the host terminal cursor at the correct
                        // location (for IME) then hide it. The IME subsystem reads
                        // the cursor position regardless of visibility.
                        let last = self.host_cursor_state.get(&memo_key);
                        let position_changed = last
                            .map(|last| {
                                last.position != Some((cursor_position_x, cursor_position_y))
                            })
                            .unwrap_or(true);
                        let previous_shape = last.and_then(|last| last.shape.clone());
                        self.hide_host_cursor(output, client_id, memo_key);
                        if frame_moved_cursor || position_changed {
                            let goto_cursor_position = &format!(
                                "\u{1b}[{};{}H",
                                cursor_position_y + 1,
                                cursor_position_x + 1,
                            );
                            output.add_post_vte_instruction_to_client(
                                client_id,
                                goto_cursor_position,
                            );
                        }
                        self.host_cursor_state.insert(
                            memo_key,
                            HostCursorState {
                                position: Some((cursor_position_x, cursor_position_y)),
                                // the host keeps its shape across a hide, so remembering it means
                                // the frame that shows the cursor again does not have to re-send it
                                shape: previous_shape,
                                visible: false,
                            },
                        );
                    } else {
                        self.hide_host_cursor(output, client_id, memo_key);
                    }
                },
                None => {
                    self.hide_host_cursor(output, client_id, memo_key);
                },
            }
        }
    }

    /// Give the output the focused pane's cursor in its own grid. Whether the frame's cursor is
    /// visible, or covered, does not matter here: the window clips this one itself.
    fn submit_pane_grid_cursor(&self, output: &mut Output, client: ClientId) {
        if let Some(id) = self.get_active_pane_id(client)
            && let Some(pane) = self.rendered_pane(id)
            && let Some(cursor) = pane.client_grid_cursor(client)
        {
            output.set_pane_local_cursor(client, id, cursor, &pane.cursor_shape_csi());
        }
    }

    /// Size every pane's own grid for `clients`, the only place that sets or clears it. The
    /// size is derived from everything that makes a pane eligible, and a pane that is not
    /// eligible gets the normal grid. States that end eligibility therefore need no reset of
    /// their own; they only need a pass that runs this. A pane has its own grid while all of
    /// these hold:
    ///
    /// - the client is connected to this tab, or left the pane with its own grid here (see below);
    /// - `inputs` has an entry for it: a native window that agreed to pane grids, with usable
    ///   measurements and a known size;
    /// - the pane has other text than normal for the client, by its choice or the plugin's default;
    /// - the pane is tiled or floating, not an overlay, and its contents are drawn, not behind an
    ///   expanded pane;
    /// - the pane shows its own content to the client, not the guest session modal or the message
    ///   of a loading pane tab, which exist in the frame alone;
    /// - its content holds no images;
    /// - at least one of the text size's cells fits in it;
    /// - for a plugin, no display cutout covers its top row, because the window draws the rows
    ///   there closer together than whole cells. The builtin tab bar is an exception in windows
    ///   that place its rows themselves, if it is compact and none of its rows crosses the edge
    ///   of the cutout's. Such a window makes room there for compact letters, not for others;
    /// - the client's window shows all of its content;
    /// - the window's grids fit the wire's cell budget, counted in pane order.
    ///
    /// A client that went to another tab keeps the grids it left here while the rest
    /// holds, so that it finds them drawn when it returns. No pane gets a grid for it
    /// meanwhile, and whether its window shows all of a pane is decided when it is back. A shell's
    /// shared size is not kept with them: `Screen::reconcile_shell_density` gives it to viewers.
    ///
    /// Tells the plugin host about every change, and returns the clients for which one ends a
    /// mouse gesture: those with a selection or a program's press in that pane. A press in one pane
    /// can hide others, whose grids go without ending it. Moving or resizing a pane is measured in
    /// the frame's cells, so the sizes it changes do not end it.
    pub fn sync_pane_grids(
        &mut self,
        clients: &[ClientId],
        inputs: &HashMap<ClientId, PaneGridInputs>,
    ) -> Vec<ClientId> {
        let mut resized = vec![];
        for &client in clients {
            let wanted = self.wanted_pane_grids(client, inputs);
            match inputs
                .get(&client)
                .and_then(|inputs| inputs.metrics.density(TextScale::COMPACT))
            {
                Some(density) => self.cell_densities.insert(client, density),
                None => self.cell_densities.remove(&client),
            };
            let mut changed = false;
            for id in self.get_all_pane_ids() {
                let size = wanted
                    .get(&id)
                    .map(|size| (usize::from(size.0), usize::from(size.1)));
                if let Some(pane) = self.get_pane_with_id_mut(id) {
                    if !pane.set_client_grid_size(client, size) {
                        continue;
                    }
                    changed |= self.holds_gesture_in(client, id);
                }
                if let PaneId::Plugin(plugin_id) = id {
                    self.send_client_size(plugin_id, client, size);
                }
            }
            if changed && !self.owns_layout_drag(client) {
                resized.push(client);
            }
            // A cutout is told in the cells the plugin draws in.
            self.tell_moved_cutouts(client).non_fatal();
        }
        resized
    }

    /// Tell the plugin host the size a client's frames must have now; `None` is the pane's own.
    /// Rendering goes on if that fails.
    pub(super) fn send_client_size(
        &self,
        plugin_id: PluginId,
        client_id: ClientId,
        size: Option<(usize, usize)>,
    ) {
        self.senders
            .send_to_plugin(PluginInstruction::ResizeClient {
                plugin_id,
                client_id,
                size,
            })
            .with_context(|| format!("send client {client_id}'s size to plugin {plugin_id}"))
            .non_fatal();
    }

    fn wanted_pane_grids(
        &self,
        client: ClientId,
        inputs: &HashMap<ClientId, PaneGridInputs>,
    ) -> HashMap<PaneId, (u16, u16)> {
        let Some(inputs) = inputs
            .get(&client)
            .filter(|inputs| !inputs.scales.is_empty())
        else {
            return HashMap::new();
        };
        let mut inputs = Cow::Borrowed(inputs);
        if !self.has_connected_client(&client) {
            let Some(left) = self.away_scaled_panes.get(&client) else {
                return HashMap::new();
            };
            let inputs = inputs.to_mut();
            inputs.scales.retain(|pane, _| left.contains(pane));
            // The clip is for the tab the client is in now, which can be centred differently.
            inputs.clip = (u16::MAX, u16::MAX);
        }
        let mut drawn = self.tiled_panes.rendered_pane_ids();
        drawn.extend(self.floating_panes.rendered_pane_ids());
        let expanded = self.expanded_areas();
        let mut cells = yinz_types::structured_render::MAX_GRID_CELLS;
        self.native_panes(client, false)
            .filter(|(rect, entry)| {
                let z_index = self.pane_z_index(entry.pane);
                drawn.contains(&entry.pane)
                    && !is_behind_expanded(&expanded, z_index, &pane_bounds(*rect))
            })
            .filter_map(|(rect, entry)| {
                let scale = *inputs.scales.get(&entry.pane)?;
                let pane = self.get_pane_with_id(entry.pane)?;
                if pane.client_sees_frame_only(client) || pane.client_grid_has_images(client) {
                    return None;
                }
                if let PaneId::Plugin(plugin_id) = entry.pane
                    && let Some(cutout) = self.plugin_top_cutout_in_frame(plugin_id, client)
                {
                    let rows = u16::try_from(pane.get_content_rows()).ok()?;
                    let band = u16::try_from(cutout.rows).ok()?;
                    (scale == TextScale::COMPACT && inputs.bars.contains(&entry.pane))
                        .then(|| inputs.metrics.density(scale)?.band_split(rows, band))
                        .flatten()?;
                }
                let size = inputs.scaled_size(scale, &rect, pane.content_header_rows())?;
                cells = cells.checked_sub(usize::from(size.0) * usize::from(size.1))?;
                Some((entry.pane, size))
            })
            .collect()
    }

    /// Size the grids this pass can draw or left behind, after every layout change of the pass.
    fn sync_pane_grids_for_pass(&mut self, output: &mut Output, drawn: &HashSet<ClientId>) {
        let mut clients = drawn.clone();
        clients.extend(self.connected_clients.to_vec());
        clients.extend(self.away_scaled_panes.keys());
        for id in self.get_all_pane_ids() {
            if let Some(pane) = self.get_pane_with_id(id) {
                clients.extend(pane.clients_with_grid_size());
            }
        }
        let clients: Vec<_> = clients.into_iter().collect();
        for client in self.sync_pane_grids(&clients, output.pane_grid_inputs()) {
            output.note_resized_pane_grid(client);
        }
        self.hide_images_outside(&self.kitty_visible_pane_ids());
        for client in drawn {
            let sizes = self
                .get_all_pane_ids()
                .into_iter()
                .filter_map(|id| {
                    let (cols, rows) = self.get_pane_with_id(id)?.client_grid_size(*client)?;
                    Some((id, (u16::try_from(cols).ok()?, u16::try_from(rows).ok()?)))
                })
                .collect();
            output.set_pane_grid_sizes(*client, sizes);
        }
        if output.pane_pass != PanePass::Replay {
            // A view that moves is repainted by this pass, for its own client alone. The
            // watchers' pass must not move one: the client would never see the new part.
            for id in self.get_all_pane_ids() {
                if let Some(pane) = self.get_pane_with_id_mut(id) {
                    for client in drawn {
                        pane.refresh_client_view(*client);
                    }
                }
            }
        }
    }

    /// Keep the cursor hidden and invalidate its position and shape for restoration.
    fn hide_host_cursor(&mut self, output: &mut Output, client_id: ClientId, memo_key: HostStream) {
        if !output.cursor_was_hidden_for(client_id)
            && !self
                .host_cursor_state
                .get(&memo_key)
                .is_some_and(|last| !last.visible)
        {
            output.add_post_vte_instruction_to_client(client_id, "\u{1b}[?25l");
        }
        self.host_cursor_state.insert(
            memo_key,
            HostCursorState {
                position: None,
                shape: None,
                visible: false,
            },
        );
    }

    fn forget_host_stream(&mut self, stream: HostStream) {
        self.host_cursor_state.remove(&stream);
        self.window_titles.remove(&stream);
    }

    /// Forget the cursor and window title for both streams so the next
    /// frame states it from scratch. For when the id itself stops meaning what it meant - a client
    /// leaving or arriving, given that ids are recycled.
    pub fn forget_host_display_state(&mut self, client_id: ClientId) {
        self.forget_host_stream(HostStream::Client(client_id));
        self.forget_host_stream(HostStream::Watchers(client_id));
    }

    /// The same for the watchers' stream alone: a watcher about to be sent a full repaint has not
    /// necessarily seen this screen before, and the regular clients' memo is still good.
    pub fn forget_watcher_host_display_state(&mut self, followed_client_id: ClientId) {
        self.forget_host_stream(HostStream::Watchers(followed_client_id));
    }

    /// Serialization hid the watchers' cursor because it fell outside a watcher's size, which this
    /// memo cannot see - so an entry claiming the cursor is visible at some position is wrong in
    /// both halves. The host's cursor is down, and the goto that "placed" it was clamped to that
    /// watcher's edge.
    ///
    /// Unlike `forget_watcher_host_display_state`, the shape is kept: a hide does not lose it, and
    /// re-sending the shape CSI restarts the host's blink phase (see `render_cursor`).
    pub fn mark_watcher_host_cursor_cropped(&mut self, followed_client_id: ClientId) {
        if let Some(host_cursor_state) = self
            .host_cursor_state
            .get_mut(&HostStream::Watchers(followed_client_id))
        {
            host_cursor_state.visible = false;
            host_cursor_state.position = None;
        }
    }
}

impl Tab {
    /// Visible pane boundaries in paint order let the GPU client shape text within each pane.
    /// Reverse traversal must find the topmost pane for image ownership and text boundaries.
    pub fn native_geometry(
        &self,
        client: ClientId,
    ) -> yinz_types::structured_render::GeometryRecord {
        let panes = self
            .native_panes(client, false)
            .map(|(rect, _)| rect)
            .collect();
        yinz_types::structured_render::GeometryRecord { panes }
    }

    /// The native geometry with each pane's scrollback viewing state, in geometry index order
    /// because both come from one traversal.
    pub fn native_geometry_with_scroll(
        &self,
        client: ClientId,
        associations: bool,
    ) -> (
        yinz_types::structured_render::GeometryRecord,
        Vec<yinz_terminal::output::NativePaneScroll>,
    ) {
        let (panes, scroll) = self.native_panes(client, associations).unzip();
        (
            yinz_types::structured_render::GeometryRecord { panes },
            scroll,
        )
    }

    fn native_panes(
        &self,
        client: ClientId,
        associations: bool,
    ) -> impl Iterator<
        Item = (
            yinz_types::structured_render::PaneRect,
            yinz_terminal::output::NativePaneScroll,
        ),
    > + '_ {
        use yinz_types::structured_render::*;
        let focused = self.get_active_pane_id(client);
        let floating_ids = self.floating_panes.rendered_pane_ids();
        // As upstream: tiled panes are under the floating layer only while the layer itself is
        // shown. Pinned floats that stay up while the layer is hidden leave tiled panes active.
        let tiled_flags = if self.are_floating_panes_visible() && !floating_ids.is_empty() {
            PANE_UNDER_FLOATING
        } else {
            0
        };
        // Collapsed stack members are included: their one-row title occupies screen cells.
        self.tiled_panes
            .visible_pane_ids()
            .into_iter()
            .filter_map(move |id| {
                self.tiled_panes
                    .get_pane(id)
                    .map(|pane| (id, pane, tiled_flags))
            })
            .chain(floating_ids.into_iter().filter_map(|id| {
                self.floating_panes
                    .get(&id)
                    .map(|pane| (id, pane, PANE_FLOATING))
            }))
            .chain(
                self.overlay_panes
                    .rendered_pane_ids()
                    .into_iter()
                    .filter_map(|id| {
                        self.overlay_panes
                            .get_pane(id)
                            .map(|pane| (id, pane, PANE_FLOATING))
                    }),
            )
            .map(move |(id, pane, extra)| {
                let geom = pane.render_geom();
                let inset = pane.get_content_offset();
                let cols = geom.cols.as_usize().min(u16::MAX as usize);
                let rows = geom.rows.as_usize().min(u16::MAX as usize);
                // A collapsed stack has only its title row to allocate to frame insets.
                let left = inset.left.min(cols).min(u8::MAX as usize);
                let top = inset.top.min(rows).min(u8::MAX as usize);
                let mut flags = extra;
                if inset.left > 0 || inset.top > 0 {
                    flags |= PANE_FRAMED;
                }
                if focused == Some(id) {
                    flags |= PANE_FOCUSED;
                }
                if pane.selectable() {
                    flags |= PANE_SELECTABLE;
                }
                if pane
                    .terminal()
                    .is_some_and(|term| term.terminal_emulator_wants_mouse())
                {
                    flags |= PANE_WANTS_MOUSE;
                }
                if matches!(id, PaneId::Plugin(_)) && !pane.supports_mouse_selection() {
                    flags |= PANE_PLUGIN_UI;
                }
                let rect = PaneRect {
                    x: geom.x.min(u16::MAX as usize) as u16,
                    y: geom.y.min(u16::MAX as usize) as u16,
                    cols: cols as u16,
                    rows: rows as u16,
                    left: left as u8,
                    top: top as u8,
                    right: inset.right.min(cols - left).min(u8::MAX as usize) as u8,
                    bottom: inset.bottom.min(rows - top).min(u8::MAX as usize) as u8,
                    flags,
                };
                let supervisor = match id {
                    PaneId::Terminal(id)
                        if associations
                            && self.overlay_panes.get(&PaneId::Terminal(id)).is_none() =>
                    {
                        self.os_api
                            .question_supervisor(id)
                            .and_then(|reference| <[u8; 12]>::try_from(reference.as_bytes()).ok())
                            .filter(PaneAssociation::valid_supervisor)
                    },
                    _ => None,
                };
                let scroll = yinz_terminal::output::NativePaneScroll {
                    pane: id,
                    supervisor,
                    header_rows: pane.content_header_rows().min(u8::MAX.into()) as u8,
                    state: pane.viewport_scroll_state(),
                };
                (rect, scroll)
            })
    }
}

impl Tab {
    pub fn has_provisional_focus(&self, pane: PaneId) -> bool {
        self.native_panes(ClientId::new(0), false)
            .any(|(rect, entry)| {
                entry.pane == pane && rect.content_cols() > 0 && rect.content_rows() > 0
            })
    }

    pub fn provisional_snapshot(
        &self,
        focus: PaneId,
        mapping: &yinz_types::session_migration::SessionMigrationMap,
        size: yinz_types::pane_size::Size,
    ) -> Result<Vec<u8>> {
        use yinz_types::structured_render::{GeometryRecord, PANE_FOCUSED};
        use yinz_types::update_client::{
            NativeProjectionRefusalReason, NATIVE_BASELINE_BYTE_LIMIT,
        };

        anyhow::ensure!(size.cols > 0 && size.rows > 0, "empty measured viewport");
        let mapped: HashSet<_> = mapping.panes.iter().map(|(_, to)| *to).collect();
        let panes: Vec<_> = self
            .native_panes(ClientId::new(0), false)
            .filter(|(rect, entry)| rect.cols > 0 && rect.rows > 0 && mapped.contains(&entry.pane))
            .map(|(rect, entry)| (rect, entry.pane))
            .collect();
        let (focus_index, (focused, _)) = panes
            .iter()
            .enumerate()
            .find(|(_, (rect, pane))| {
                *pane == focus && rect.content_cols() > 0 && rect.content_rows() > 0
            })
            .context("mapped native update focus is missing or invisible")?;
        let occlusion = crate::output::FloatingPanesStack::occluding(
            panes.iter().map(|(rect, _)| pane_bounds(*rect)),
        );
        let focused_content = pane_content_bounds(*focused);
        let anchor = |x, y| CellRect {
            x: if x >= size.cols { x } else { 0 },
            y: if y >= size.rows { y } else { 0 },
            cols: size.cols,
            rows: size.rows,
        };
        let mut viewport = anchor(focused_content.x, focused_content.y);
        if focused_content
            .intersection(viewport)
            .and_then(|region| occlusion.first_uncovered_cell(region, focus_index + 1))
            .is_none()
        {
            let (x, y) = occlusion
                .first_uncovered_cell(focused_content, focus_index + 1)
                .context("mapped focus is occluded")?;
            if x >= viewport.x + viewport.cols {
                viewport.x = x;
            }
            if y >= viewport.y + viewport.rows {
                viewport.y = y;
            }
        }

        let mut geometry = GeometryRecord::default();
        let mut chunks = Vec::new();
        let mut remaining = NATIVE_BASELINE_BYTE_LIMIT;
        for (index, (mut rect, pane)) in panes.into_iter().enumerate() {
            let Some(clipped) = pane_bounds(rect).intersection(viewport) else {
                continue;
            };
            let content = pane_content_bounds(rect);
            let right = clipped.x + clipped.cols;
            let bottom = clipped.y + clipped.rows;
            rect.x = (clipped.x - viewport.x) as u16;
            rect.y = (clipped.y - viewport.y) as u16;
            rect.cols = clipped.cols as u16;
            rect.rows = clipped.rows as u16;
            rect.left = (content.x.clamp(clipped.x, right) - clipped.x) as u8;
            rect.top = (content.y.clamp(clipped.y, bottom) - clipped.y) as u8;
            rect.right = (right
                - (content.x + content.cols).clamp(clipped.x + usize::from(rect.left), right))
                as u8;
            rect.bottom = (bottom
                - (content.y + content.rows).clamp(clipped.y + usize::from(rect.top), bottom))
                as u8;
            rect.flags &= !PANE_FOCUSED;
            if pane == focus {
                rect.flags |= PANE_FOCUSED;
            }
            geometry.panes.push(rect);

            // Fill a pane's complete rectangle to cover lower layers, including
            // blank plugin regions and clipped content with no saved cells.
            let row_charge = clipped.cols
                * std::mem::size_of::<yinz_terminal::panes::terminal_character::TerminalCharacter>(
                )
                + std::mem::size_of::<CharacterChunk>();
            remaining = remaining
                .checked_sub(clipped.rows * row_charge)
                .context("provisional pane layers exceed the snapshot budget")?;
            let theme = match pane {
                PaneId::Terminal(_) => self.style.terminal,
                PaneId::Plugin(_) => self.style.plugin_terminal,
            };
            for row in clipped.y..bottom {
                let mut blank = CharacterChunk::new(
                    vec![EMPTY_TERMINAL_CHARACTER; clipped.cols],
                    clipped.x - viewport.x,
                    row - viewport.y,
                );
                blank.add_terminal_theme(theme);
                chunks.push(blank);
            }

            let depth = index + 1;
            if let Some(region) = content.intersection(clipped)
                && let Some(terminal) = self.get_terminal(pane)
                && occlusion.first_uncovered_cell(region, depth).is_some()
            {
                let mut text = terminal
                    .provisional_text(
                        region.x - content.x..region.x + region.cols - content.x,
                        region.y + region.rows - content.y,
                        &mut remaining,
                    )
                    .context(NativeProjectionRefusalReason::PaneTextUnavailable)?;
                text.retain_mut(|chunk| {
                    let y = content.y + chunk.y;
                    if y < clipped.y {
                        return false;
                    }
                    chunk.x += content.x;
                    chunk.y = y;
                    true
                });
                // Remove lower glyphs that straddle a higher pane's boundary
                // before the higher pane paints over their continuation cells.
                let mut text = occlusion.clip_snapshot_text(text, depth, &mut remaining)?;
                for chunk in &mut text {
                    chunk.x -= viewport.x;
                    chunk.y -= viewport.y;
                }
                chunks.extend(text);
            }
        }
        yinz_terminal::output::serialize_provisional_snapshot(size, geometry, chunks)
    }
}

/// Whether an expanded pane above the layer `z_index`, or above the tiled panes, hides `rect`.
fn is_behind_expanded(
    expanded: &[(usize, PaneGeom)],
    z_index: Option<usize>,
    rect: &CellRect,
) -> bool {
    expanded
        .iter()
        .any(|(index, area)| Some(*index) > z_index && rect.intersects_geom(area))
}

fn geom_holds(area: &PaneGeom, geom: &PaneGeom) -> bool {
    let holds = |start: usize, len: usize, inner_start: usize, inner_len: usize| {
        start <= inner_start && inner_start + inner_len <= start + len
    };
    holds(area.x, area.cols.as_usize(), geom.x, geom.cols.as_usize())
        && holds(area.y, area.rows.as_usize(), geom.y, geom.rows.as_usize())
}

fn pane_bounds(rect: PaneRect) -> CellRect {
    CellRect {
        x: usize::from(rect.x),
        y: usize::from(rect.y),
        cols: usize::from(rect.cols),
        rows: usize::from(rect.rows),
    }
}

fn pane_content_bounds(rect: PaneRect) -> CellRect {
    CellRect {
        x: usize::from(rect.x) + usize::from(rect.left),
        y: usize::from(rect.y) + usize::from(rect.top),
        cols: usize::from(rect.content_cols()),
        rows: usize::from(rect.content_rows()),
    }
}
