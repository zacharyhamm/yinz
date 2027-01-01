use super::Screen;
use crate::panes::alacritty_functions::xparse_color;
use crate::panes::kitty_graphics::KittyHostSupport;
use crate::panes::terminal_character::AnsiCode;
use crate::panes::PaneId;
use crate::ClientId;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};
use yinz_bus::plugins::PluginInstruction;
use yinz_ipc::ipc::PixelDimensions;
use yinz_runtime::errors::prelude::*;
use yinz_terminal::output::{native_clip, NativeRenderState, PaneGridInputs};
use yinz_types::colors::PaletteColor;
use yinz_types::data::{Event, PluginCapabilities};
use yinz_types::internal_ids::PluginId;
use yinz_types::pane_size::SizeInPixels;
use yinz_types::render_negotiation as caps;
use yinz_types::structured_render::{PaneTextSize, TextScale};
use yinz_types::tab_bar::QuicStats;

/// How long an attached client has to report its display cutout.
const CUTOUT_REPORT_TIMEOUT: Duration = Duration::from_secs(1);

impl Screen {
    /// Returns whether the character cell size changed, so the caller can re-apply
    /// pty sizes: ptys created before the host reported its pixel dimensions were
    /// sized without them.
    pub fn update_pixel_dimensions(
        &mut self,
        client_id: ClientId,
        mut pixel_dimensions: PixelDimensions,
    ) -> bool {
        // Reports may precede the first size. Screen dispatch admitted the reporting attachment.
        let previous_character_cell_size = *self.core.character_cell_size.borrow();
        let nonzero = |size: &SizeInPixels| size.width > 0 && size.height > 0;
        // Geometry comes from the host terminal. Unknown/invalid sizes must not replace a
        // valid cell: both graphics renderers use these dimensions as divisors.
        pixel_dimensions.character_cell_size = pixel_dimensions.character_cell_size.filter(nonzero);
        pixel_dimensions.text_area_size = pixel_dimensions.text_area_size.filter(nonzero);
        self.core.pixel_dimensions.merge(pixel_dimensions);
        let previous_client_cell_size = self.cell_pixel_size(client_id);
        let dimensions = self
            .core
            .client_pixel_dimensions
            .entry(client_id)
            .or_default();
        dimensions.merge(pixel_dimensions);
        let cell_size = dimensions
            .character_cell_size
            .or_else(|| {
                // A resize must not divide an old text area by the new grid. Modern clients pair
                // each area report with its grid; legacy reports can also wait for the first size.
                if pixel_dimensions.text_area_size.is_none() && previous_client_cell_size.is_some()
                {
                    return previous_client_cell_size;
                }
                let area = dimensions.text_area_size?;
                let size = dimensions
                    .text_area_grid_size
                    .or_else(|| self.core.client_sizes.get(&client_id).copied())?;
                Some(SizeInPixels {
                    height: area.height.checked_div(size.rows)?,
                    width: area.width.checked_div(size.cols)?,
                })
                .filter(nonzero)
            })
            .or(previous_client_cell_size);
        if let Some(cell_size) = cell_size {
            *self.core.character_cell_size.borrow_mut() = Some(cell_size);
        }
        self.core
            .client_cell_pixel_sizes
            .insert(client_id, cell_size);
        if previous_client_cell_size != cell_size && self.connected_clients_contains(&client_id) {
            // A release measured with the new cell may not fit the last echoed grid.
            if self.core.grid_press_epochs.contains_key(&client_id) {
                self.interrupt_grid_gesture(client_id);
            }
            self.report_cell_pixel_size(None, client_id);
        }
        *self.core.character_cell_size.borrow() != previous_character_cell_size
    }

    pub(super) fn cell_pixel_size(&self, client_id: ClientId) -> Option<SizeInPixels> {
        self.core
            .client_cell_pixel_sizes
            .get(&client_id)
            .copied()
            .flatten()
    }

    pub(super) fn report_cell_pixel_size(&self, plugin_id: Option<PluginId>, client_id: ClientId) {
        self.core
            .bus
            .senders
            .send_to_plugin(PluginInstruction::Update(vec![(
                plugin_id,
                Some(client_id),
                Event::CellPixelSizeChanged(self.cell_pixel_size(client_id)),
            )]))
            .context("report client cell pixel size to plugins")
            .non_fatal();
    }

    /// Re-send every pane's pty size, so a character cell size learned after the
    /// panes were created reaches their ptys as pixel dimensions.
    pub fn resize_pty_all_panes(&mut self) -> Result<()> {
        for tab in self.core.tabs.values_mut() {
            tab.resize_pty_all_panes()
                .context("failed to re-apply pty sizes")?;
        }
        Ok(())
    }

    pub fn update_kitty_graphics_support(&mut self, client_id: ClientId, supported: bool) {
        // The server registers the first client's size before spawning its layout, but it joins
        // connected_clients only when that layout lands. Keep a probe that arrives in between.
        // Both registrations are removed on detach, so a departed client's reply stays ignored.
        if !self.connected_clients_contains(&client_id)
            && !self.core.client_sizes.contains_key(&client_id)
        {
            return;
        }
        log::info!(
            "kitty graphics: client {client_id} probe={supported}, protocol_enabled={}",
            self.core.support_kitty_graphics_protocol
        );
        self.core.kitty_probe_answers.insert(client_id, supported);
        self.apply_kitty_answer(client_id);
    }

    fn apply_kitty_answer(&mut self, client_id: ClientId) {
        let supported = self
            .core
            .native_render_clients
            .get(&client_id)
            .map(|s| s.agreement.features & caps::KITTY != 0)
            .unwrap_or_else(|| {
                self.core
                    .kitty_probe_answers
                    .get(&client_id)
                    .copied()
                    .unwrap_or(false)
            })
            && self.core.support_kitty_graphics_protocol;
        let previous = self
            .core
            .kitty_host_capabilities
            .borrow_mut()
            .insert(client_id, supported);
        if previous != Some(supported) {
            if let Some(state) = self.core.native_render_clients.get_mut(&client_id) {
                state.force_repaint();
                self.core
                    .client_kitty_host_state
                    .borrow_mut()
                    .remove(&client_id);
            }
            // A per-client gate may have consumed the only plugin frame, even when another
            // client already supported graphics. Repaint retained pane content.
            for tab in self.core.tabs.values_mut() {
                tab.set_force_render();
            }
        }
        self.push_kitty_host_support_to_tabs();
        self.push_kitty_capability_to_plugins(client_id, supported);
    }

    /// Re-derive every client's kitty graphics capability from its probe answer, after a reload
    /// changed `support_kitty_graphics_protocol`.
    pub(super) fn reapply_kitty_graphics_support(&mut self) {
        let clients: std::collections::HashSet<_> = self
            .core
            .kitty_probe_answers
            .keys()
            .chain(self.core.native_render_clients.keys())
            .copied()
            .collect();
        for client in clients {
            self.apply_kitty_answer(client);
        }
        self.push_kitty_host_support_to_tabs();
    }

    pub(super) fn kitty_host_support_aggregate(&self) -> Option<KittyHostSupport> {
        if !self.core.support_kitty_graphics_protocol {
            return Some(KittyHostSupport::ProtocolDisabled);
        }
        let capabilities = self.core.kitty_host_capabilities.borrow();
        if capabilities.is_empty() {
            None
        } else {
            Some(KittyHostSupport::from_host_capability(
                capabilities.values().any(|supported| *supported),
            ))
        }
    }

    pub(super) fn push_kitty_host_support_to_tabs(&mut self) {
        if let Some(aggregate) = self.kitty_host_support_aggregate() {
            for tab in self.core.tabs.values_mut() {
                tab.update_kitty_host_support(aggregate);
            }
        }
    }

    /// Plugins learn whether an image is worth drawing from `ModeInfo`, which - unlike the pane
    /// side above - is per client and cached in three places. The capability is not known when
    /// `ModeInfo` is built (`thread_main.rs`, from config, before anyone attaches); it arrives with
    /// the client's probe reply, so it has to be written back into each copy and re-fanned out.
    /// Same shape as the host-theme swap in `Screen::apply_host_terminal_theme_mode`.
    fn push_kitty_capability_to_plugins(&mut self, client_id: ClientId, supported: bool) {
        self.push_capability_to_plugins(client_id, |capabilities| {
            capabilities.kitty_graphics = supported;
        });
    }

    /// Store the keyboard capability the server decided for this client and tell its plugins.
    pub(super) fn set_keyboard_capability(&mut self, client_id: ClientId, kitty: bool) {
        // Registered like the graphics answer: from the first size until the client leaves.
        if self.connected_clients_contains(&client_id)
            || self.core.client_sizes.contains_key(&client_id)
        {
            self.push_capability_to_plugins(client_id, |capabilities| {
                capabilities.kitty_keyboard = Some(kitty);
            });
        }
    }

    fn push_capability_to_plugins(
        &mut self,
        client_id: ClientId,
        set: impl FnOnce(&mut PluginCapabilities),
    ) {
        let default_for_new = self.core.default_mode_info.clone();
        let mode_info = self
            .core
            .mode_info
            .entry(client_id)
            .or_insert(default_for_new);
        set(&mut mode_info.capabilities);
        let mode_info = mode_info.clone();
        // `update_input_modes` fans out `ModeUpdate` from the tabs' per-client map, not from
        // Screen's, so without this step plugins would keep being told the old answer.
        for tab in self.core.tabs.values_mut() {
            tab.change_mode_info(mode_info.clone(), client_id);
        }
        for tab in self.core.tabs.values_mut() {
            tab.update_input_modes()
                .context("failed to push a terminal capability to plugins")
                .non_fatal();
        }
    }

    /// A native window reports its cutout only after its first frame. Until then its tab bar keeps
    /// the rows it has, so that attaching again does not shrink the bar and grow it back, which
    /// resizes every program in the tab twice. The wait ends with the first report, with a
    /// renegotiation that rules one out, or at the deadline: ANSI clients never report.
    pub(super) fn await_cutout(&mut self, client_id: ClientId) {
        if self.core.tabs.values().all(|tab| tab.cutout_rows() == 0) {
            return;
        }
        self.core
            .cutouts_awaited
            .insert(client_id, Instant::now() + CUTOUT_REPORT_TIMEOUT);
        for tab in self.core.tabs.values_mut() {
            tab.set_cutout_awaited(client_id, true);
        }
    }

    /// Returns whether the client's cutout was awaited, in which case the caller must render.
    pub(super) fn stop_awaiting_cutout(&mut self, client_id: ClientId) -> bool {
        let awaited = self.core.cutouts_awaited.remove(&client_id).is_some();
        if awaited {
            for tab in self.core.tabs.values_mut() {
                tab.set_cutout_awaited(client_id, false);
            }
        }
        awaited
    }

    /// Resizes tabs that no client has seen yet for the cutouts their first viewer can have, while
    /// they are out of sight.
    fn fit_unseen_tabs_to_cutouts(&mut self) {
        for tab in self.core.tabs.values_mut() {
            if tab.has_no_connected_clients() {
                tab.sync_cutout_rows()
                    .map(|resized| self.core.cutout_resize_pending |= resized)
                    .context("fit an unseen tab's bar to display cutouts")
                    .non_fatal();
            }
        }
    }

    pub(super) fn cutout_deadline(&self) -> Option<Duration> {
        let deadline = self.core.cutouts_awaited.values().min()?;
        Some(deadline.saturating_duration_since(Instant::now()))
    }

    pub(super) fn expire_cutout_waits(&mut self, now: Instant) -> Result<()> {
        let expired: Vec<_> = self
            .core
            .cutouts_awaited
            .iter()
            .filter_map(|(client, deadline)| (*deadline <= now).then_some(*client))
            .collect();
        for client in &expired {
            self.stop_awaiting_cutout(*client);
        }
        if !expired.is_empty() {
            self.fit_unseen_tabs_to_cutouts();
            self.schedule_render()
                .context("fit the tab bar to clients that reported no cutout")?;
        }
        Ok(())
    }

    /// Records the screen columns of the top rows that `client_id`'s display
    /// cutout hides, in the same per-client `ModeInfo` copies as the kitty
    /// capability above, and re-fans `ModeUpdate`. Each tab hands a plugin only
    /// the part that falls in its own top rows (`Tab::plugin_top_cutout`). The next
    /// frame fits the tab bar to the cutout's rows (`Tab::sync_top_cutouts`).
    pub fn update_top_row_cutout(
        &mut self,
        client_id: ClientId,
        columns: Option<yinz_types::data::CutoutColumns>,
    ) -> Result<()> {
        // A report that arrives after its client left must not recreate the
        // client's `ModeInfo`: a later client reusing the id would inherit it.
        if !self.connected_clients_contains(&client_id) {
            return Ok(());
        }
        let awaited = self.stop_awaiting_cutout(client_id);
        let default_for_new = self.core.default_mode_info.clone();
        let mode_info = self
            .core
            .mode_info
            .entry(client_id)
            .or_insert(default_for_new);
        if mode_info.top_cutout == columns {
            if awaited {
                self.schedule_render()
                    .context("fit the tab bar to a window without a cutout")?;
                self.fit_unseen_tabs_to_cutouts();
            }
            return Ok(());
        }
        mode_info.top_cutout = columns;
        let mode_info = mode_info.clone();
        for tab in self.core.tabs.values_mut() {
            tab.change_mode_info(mode_info.clone(), client_id);
        }
        self.fit_unseen_tabs_to_cutouts();
        for tab in self.core.tabs.values_mut() {
            tab.update_input_modes()
                .context("failed to push the top row cutout to plugins")?;
        }
        self.schedule_render()
            .context("failed to fit the tab bar to the top row cutout")
    }

    /// Records how `client_id` reached this session in its own `ModeInfo`, before it attaches:
    /// the attachment then hands it to the plugins with everything else they are told. The
    /// default `ModeInfo` never holds it, since every later client starts from that.
    pub(super) fn set_client_connection(
        &mut self,
        client_id: ClientId,
        over_ssh: Option<bool>,
        over_quic: Option<bool>,
    ) {
        if over_ssh.is_none() && !self.core.mode_info.contains_key(&client_id) {
            return;
        }
        let over_quic = over_quic.filter(|_| over_ssh == Some(true));
        // A client that knows its transport also reports when it starts to predict.
        let predictive_echo = over_quic.map(|_| false);
        let mode_info = self
            .core
            .mode_info
            .entry(client_id)
            .or_insert_with(|| self.core.default_mode_info.clone());
        let known = (
            mode_info.over_ssh,
            mode_info.over_quic,
            mode_info.predictive_echo,
        );
        if known == (over_ssh, over_quic, predictive_echo) {
            return;
        }
        mode_info.over_ssh = over_ssh;
        mode_info.over_quic = over_quic;
        mode_info.predictive_echo = predictive_echo;
        let mode_info = mode_info.clone();
        for tab in self.core.tabs.values_mut() {
            tab.change_mode_info(mode_info.clone(), client_id);
        }
    }

    /// Records whether `client_id` draws typed text early, and tells the plugins if that changed.
    pub(super) fn update_predictive_echo(
        &mut self,
        client_id: ClientId,
        active: bool,
    ) -> Result<()> {
        // As in `update_top_row_cutout`, a late report must not recreate the `ModeInfo`.
        if !self.connected_clients_contains(&client_id) {
            return Ok(());
        }
        let Some(mode_info) = self.core.mode_info.get_mut(&client_id) else {
            return Ok(());
        };
        if mode_info.over_ssh != Some(true) || mode_info.predictive_echo == Some(active) {
            return Ok(());
        }
        mode_info.predictive_echo = Some(active);
        let mode_info = mode_info.clone();
        for tab in self.core.tabs.values_mut() {
            tab.change_mode_info(mode_info.clone(), client_id);
            tab.update_input_modes()
                .context("tell plugins about predictive echo")?;
        }
        self.update_background_modes(client_id, &mode_info)
            .context("tell background plugins about predictive echo")
    }

    /// Send samples only to the requesting bar and viewer. A changing packet count should
    /// not cause mode updates for every client and plugin in the session.
    pub(super) fn update_quic_stats(&self, client: ClientId, stats: QuicStats) -> Result<()> {
        if !self.connected_clients_contains(&client)
            || !self
                .core
                .mode_info
                .get(&client)
                .is_some_and(|mode| mode.over_quic == Some(true))
        {
            return Ok(());
        }
        let Some(plugin) = self
            .get_active_tab(client)
            .ok()
            .and_then(|tab| tab.quic_tooltip(client))
        else {
            return Ok(());
        };
        let payload =
            serde_json::to_string(&stats).context("encode QUIC measurements for the bar")?;
        self.core
            .bus
            .senders
            .send_to_plugin(PluginInstruction::Update(vec![(
                Some(plugin),
                Some(client),
                Event::CustomMessage(QuicStats::MESSAGE.into(), payload),
            )]))
            .context("deliver the viewer's QUIC measurements to the bar")
    }

    pub fn update_sixel_support(&mut self, client_id: ClientId, supported: bool) -> Result<()> {
        let previous = self.core.sixel_probe_answers.insert(client_id, supported);
        self.apply_sixel_answer(client_id);
        if previous.unwrap_or(false) != supported
            && let Some(watcher) = self.core.watcher_clients.get_mut(&client_id)
        {
            watcher.set_force_render();
            self.render()
                .context("repaint watcher after Sixel capability change")?;
        }
        Ok(())
    }

    fn apply_sixel_answer(&mut self, client_id: ClientId) {
        let supported = self
            .core
            .native_render_clients
            .get(&client_id)
            .map(|s| s.agreement.features & caps::SIXEL != 0)
            .unwrap_or_else(|| {
                self.core
                    .sixel_probe_answers
                    .get(&client_id)
                    .copied()
                    .unwrap_or(false)
            });
        self.core
            .sixel_host_capabilities
            .borrow_mut()
            .insert(client_id, supported);
        self.push_sixel_host_support_to_tabs();
    }

    fn repaint_render_profile(&mut self, client_id: ClientId) {
        self.core
            .client_kitty_host_state
            .borrow_mut()
            .remove(&client_id);
        self.apply_kitty_answer(client_id);
        self.apply_sixel_answer(client_id);
        self.force_client_repaint(client_id);
    }

    pub(super) fn legacy_render_support(&mut self, client: ClientId, enabled: bool) {
        if !(self.core.client_sizes.contains_key(&client)
            || self.connected_clients_contains(&client))
            || self.core.retired_native_clients.contains_key(&client)
            || self
                .core
                .native_render_clients
                .get(&client)
                .is_some_and(|state| state.negotiated)
        {
            return;
        }
        if self.core.native_render_clients.contains_key(&client) == enabled {
            return;
        }
        if enabled {
            self.core
                .native_render_clients
                .entry(client)
                .or_default()
                .seq = self
                .core
                .paused_legacy_sequences
                .remove(&client)
                .unwrap_or_default();
        } else if let Some(state) = self.core.native_render_clients.remove(&client) {
            self.core.paused_legacy_sequences.insert(client, state.seq);
        }
        if enabled {
            self.show_desktop_held_for_a_window(client).non_fatal();
        }
        self.repaint_render_profile(client);
    }

    pub(super) fn negotiate_render(
        &mut self,
        client: ClientId,
        request: caps::Request,
    ) -> Result<()> {
        use caps::{Decision, Request};
        use yinz_runtime::native_media::{self, MediaBudget, MediaRoot};
        if !self.core.client_sizes.contains_key(&client)
            && !self.connected_clients_contains(&client)
        {
            return Ok(());
        }
        let decision = match request {
            Request::Offer(_)
                if self.core.native_render_clients.contains_key(&client)
                    || self.core.paused_legacy_sequences.contains_key(&client)
                    || self.core.retired_native_clients.contains_key(&client) =>
            {
                Decision::Rejected(
                    "native profile already used; reattach to negotiate again".into(),
                )
            },
            Request::Offer(mut offer) => {
                // Only SetClientConnection on a known forward records Some(true).
                if !self
                    .core
                    .mode_info
                    .get(&client)
                    .is_some_and(|mode| mode.over_quic == Some(true))
                {
                    offer.features &= !caps::QUIC_ZSTD;
                }
                let proven = offer.proof.as_ref().and_then(|proof| {
                    let root = MediaRoot::open(&native_media::directory()).ok()?;
                    let response = root.answer(proof).ok()?;
                    Some((root, response))
                });
                let (root, response) = proven.unzip();
                match offer.select(response) {
                    Ok(agreement) => {
                        // The repaint below fits the bar.
                        if agreement.features & caps::DISPLAY_CUTOUT_ROWS == 0 {
                            self.stop_awaiting_cutout(client);
                            self.fit_unseen_tabs_to_cutouts();
                        }
                        let root = root.filter(|_| agreement.media & caps::SHARED != 0);
                        let budget = if root.is_some() {
                            MediaBudget::shared_viewer()
                        } else {
                            MediaBudget::viewer()
                        };
                        // Every negotiated viewer gets its own budget, drawn on by shared
                        // staging and by chunked transfer buffers and assembled images.
                        self.core.native_render_clients.insert(
                            client,
                            NativeRenderState::negotiated(agreement.clone(), root, Some(budget)),
                        );
                        Decision::Selected(agreement)
                    },
                    Err(reason) => {
                        self.core.retired_native_clients.entry(client).or_default();
                        Decision::Rejected(reason)
                    },
                }
            },
            Request::Withdraw => {
                if self.core.grid_surfaces.remove(&client).is_some() {
                    self.interrupt_grid_gesture(client);
                }
                if let Some(mut state) = self.core.native_render_clients.remove(&client) {
                    // Started transfers stay leased until ACK of the Withdrawn high mark or
                    // removal; unstarted ones are released now.
                    let high = state.seq;
                    state.retain_prefix(high);
                    self.core.retired_native_clients.insert(client, state);
                } else if let Some(seq) = self.core.paused_legacy_sequences.remove(&client) {
                    self.core
                        .retired_native_clients
                        .entry(client)
                        .or_default()
                        .seq = seq;
                }
                Decision::Withdrawn(
                    self.core
                        .retired_native_clients
                        .entry(client)
                        .or_default()
                        .seq,
                )
            },
        };
        if matches!(decision, Decision::Selected(_)) {
            self.show_desktop_held_for_a_window(client).non_fatal();
        }
        let repaint = !matches!(decision, Decision::Rejected(_));
        self.core
            .bus
            .senders
            .send_to_server(
                yinz_bus::server_instruction::ServerInstruction::NativeRenderResult(
                    client, decision,
                ),
            )
            .context("return native render decision")?;
        if repaint {
            self.repaint_render_profile(client);
            self.render()?;
        }
        Ok(())
    }

    /// Apply a window's text size choice to the pane it has focused now, like a key. For a shell
    /// it also asks to size the shell by the window's cell at that size. The router keeps one client's
    /// input in order, so the choice follows any focus change made before it.
    pub(super) fn choose_pane_text_size(
        &mut self,
        client: ClientId,
        choice: PaneTextSize,
    ) -> Result<()> {
        if self.palette.palette_owns_input(client) {
            return Ok(());
        }
        let Some(pane) = self.get_active_tab(client).ok().and_then(|tab| {
            tab.get_active_pane_id(client)
                .filter(|id| !tab.pane_is_overlay(*id))
        }) else {
            return Ok(());
        };
        let default = self.core.default_text_scales().get(&pane).copied();
        let Some(state) = self
            .core
            .native_render_clients
            .get_mut(&client)
            .filter(|state| state.agreement.features & caps::PANE_GRIDS != 0)
        else {
            return Ok(());
        };
        if matches!(choice, PaneTextSize::Smaller | PaneTextSize::Larger)
            && state.agreement.features & caps::PANE_TEXT_SCALES == 0
        {
            return Ok(());
        }
        let step = |larger| {
            let now = state.text_size(pane).or(default).unwrap_or_default();
            state.pane_metrics().next_scale(now, larger)
        };
        let choice = match choice {
            PaneTextSize::Normal => Some(TextScale::NORMAL),
            PaneTextSize::Compact => Some(TextScale::COMPACT),
            PaneTextSize::Reset => None,
            PaneTextSize::Smaller | PaneTextSize::Larger => {
                match step(choice == PaneTextSize::Larger) {
                    Some(next) => Some(next),
                    // The last size this window's cells can show, or none are measured yet.
                    None => return Ok(()),
                }
            },
        };
        let changed = state.set_text_size(pane, choice);
        self.request_shell_density(client, pane, choice.unwrap_or_default());
        if changed {
            self.render().context("render a pane's new text size")?;
        }
        Ok(())
    }

    /// What decides each native client's pane grids in this frame, for every output it builds.
    /// A client that is missing here gets the normal grid in every pane.
    pub(super) fn pane_grid_inputs(&self) -> HashMap<ClientId, PaneGridInputs> {
        let defaults = self.core.default_text_scales();
        let bars = self.core.bars();
        let tab_bar_scale = self.core.tab_bar_scale();
        // The bars without a size of their own take that of the tab bar.
        let followers: Vec<_> = bars
            .iter()
            .copied()
            .filter(|bar| !self.core.bar_size_is_set(*bar))
            .collect();
        self.core
            .native_render_clients
            .iter()
            .filter_map(|(client, state)| {
                if state.agreement.features & caps::PANE_GRIDS == 0 || !state.pane_metrics().valid()
                {
                    return None;
                }
                let size = *self.core.client_sizes.get(client)?;
                let presentation = self.core.client_presentations.get(client).map(|(_, p)| *p);
                let places_bars = state.agreement.features & caps::COMPACT_TAB_BAR != 0;
                Some((
                    *client,
                    PaneGridInputs {
                        metrics: state.pane_metrics(),
                        clip: native_clip(size, presentation),
                        scales: defaults
                            .iter()
                            .map(|(pane, scale)| (*pane, *scale))
                            .chain(
                                followers
                                    .iter()
                                    .filter(|_| places_bars)
                                    .map(|pane| (*pane, tab_bar_scale)),
                            )
                            // A choice replaces the default, also when it is for normal text.
                            .chain(state.text_sizes())
                            .collect::<HashMap<_, _>>()
                            .into_iter()
                            .filter(|(_, scale)| *scale != TextScale::NORMAL)
                            .collect(),
                        bars: if places_bars {
                            bars.clone()
                        } else {
                            HashSet::new()
                        },
                        title_scale: Some(tab_bar_scale).filter(|scale| {
                            *scale != TextScale::NORMAL
                                && state.agreement.features & caps::PANE_TITLES != 0
                        }),
                    },
                ))
            })
            .collect()
    }

    /// Apply an accepted native ACK. When it releases media that deferred images were
    /// waiting for, or opens the chunk window for pending transfers, re-render those panes
    /// so the images can be staged or continued. When it reopens the client's frame window,
    /// resume the render that the full window deferred, or repaint the client if it alone
    /// missed frames.
    pub(super) fn acknowledge_native_frame(&mut self, client: ClientId, seq: u64) -> Result<()> {
        let was_full = self.native_window_is_full(client);
        let deferred = NativeRenderState::acknowledge_recipient(
            &mut self.core.native_render_clients,
            &mut self.core.retired_native_clients,
            client,
            seq,
        );
        let retry = self
            .core
            .native_render_clients
            .get_mut(&client)
            .is_some_and(|s| s.retry_grid(seq));
        if retry {
            self.force_client_repaint(client)
        }
        // Its next frame is a repaint, which brings the images of every pane it shows.
        let recovering = self
            .core
            .native_render_clients
            .get(&client)
            .is_some_and(|state| state.skipped_frames().is_some());
        let covered = self
            .get_active_tab(client)
            .ok()
            .filter(|_| recovering)
            .map(|tab| tab.kitty_visible_pane_ids())
            .unwrap_or_default();
        let deferred = deferred
            .into_iter()
            .filter(|pane| !covered.contains(pane))
            .collect::<Vec<_>>();
        if self.retry_deferred_panes(deferred) || retry {
            self.render().context("retry deferred native images")?;
        } else if was_full && !self.native_window_is_full(client) {
            self.resume_deferred_render();
        }
        Ok(())
    }

    /// The router finished with a client's first `count` inputs.
    pub(super) fn input_handled(&mut self, client: ClientId, count: u64) {
        let now = self.frame_now();
        if let Some(state) = self.core.native_render_clients.get_mut(&client) {
            state.note_handled_input(count, now);
        }
    }

    /// Mark each still-open pane for render. Returns whether any was marked.
    pub(super) fn retry_deferred_panes(&mut self, panes: impl IntoIterator<Item = PaneId>) -> bool {
        let mut marked = false;
        for pane_id in panes {
            // A pane closed since its frame has nothing left to show.
            let Some(tab) = self.core.tab_containing_pane_mut(pane_id) else {
                continue;
            };
            match tab.get_pane_with_id_mut(pane_id) {
                Some(pane) => pane.set_should_render(true),
                None => tab.set_force_render(),
            }
            marked = true;
        }
        marked
    }

    /// Remember whether this client's host presents each frame atomically (DECSET 2026).
    ///
    /// Like Kitty support, this takes the same route through the server's main loop as
    /// `AddClient` and `RemoveClient`, preserving their order. Watchers report too, and they
    /// are not in `connected_clients`, so no connected-client guard applies here.
    pub fn update_synchronized_output_support(
        &mut self,
        client_id: ClientId,
        supported: bool,
    ) -> Result<()> {
        self.core
            .synchronized_output_capabilities
            .borrow_mut()
            .insert(client_id, supported);
        // The watchers share one byte stream, hidden according to what every one of their hosts
        // can do (see `Screen::render_to_clients`), so one watcher's answer changes the frame the
        // others get. Rare enough to just repaint them all - and to ask for that repaint here,
        // since this answer arrives on its own and a session with nothing else to say would
        // otherwise leave the request armed and unspent.
        if self.core.watcher_clients.contains_key(&client_id) {
            for watcher_state in self.core.watcher_clients.values_mut() {
                watcher_state.set_force_render();
            }
            self.render()
                .context("failed to repaint the watchers after a synchronized-output answer")?;
        }
        Ok(())
    }

    pub(super) fn sixel_host_support_aggregate(&self) -> Option<bool> {
        let capabilities = self.core.sixel_host_capabilities.borrow();
        if capabilities.is_empty() {
            None
        } else {
            Some(capabilities.values().any(|supported| *supported))
        }
    }

    pub(super) fn push_sixel_host_support_to_tabs(&mut self) {
        if let Some(aggregate) = self.sixel_host_support_aggregate() {
            for tab in self.core.tabs.values_mut() {
                tab.update_sixel_host_support(aggregate);
            }
        }
    }

    pub fn update_terminal_background_color(&mut self, report: String) -> bool {
        update_host_color(
            &mut self.core.terminal_emulator_colors.borrow_mut().bg,
            &report,
        )
    }

    pub fn update_terminal_foreground_color(&mut self, report: String) -> bool {
        update_host_color(
            &mut self.core.terminal_emulator_colors.borrow_mut().fg,
            &report,
        )
    }

    pub fn update_terminal_color_registers(&mut self, reports: Vec<(usize, String)>) -> bool {
        // The last report for each register wins, including within one message.
        let updates: std::collections::HashMap<_, _> = reports.into_iter().collect();
        let mut codes = self.core.terminal_emulator_color_codes.borrow_mut();
        if updates
            .iter()
            .all(|(index, color)| codes.get(index) == Some(color))
        {
            return false;
        }
        codes.extend(updates);
        true
    }
}

fn update_host_color(current: &mut PaletteColor, report: &str) -> bool {
    let Some(AnsiCode::RgbCode(rgb)) = xparse_color(report.as_bytes()) else {
        return false;
    };
    let color = PaletteColor::Rgb(rgb);
    std::mem::replace(current, color) != color
}
