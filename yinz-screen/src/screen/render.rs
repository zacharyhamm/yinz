use yinz_runtime::errors::prelude::*;
use yinz_types::input::layout::{Run, RunPluginOrAlias};
use yinz_types::internal_ids::TabId;

use super::permission_modal::PermissionModalFrame;
use super::Screen;
use crate::background_jobs::BackgroundJob;
use crate::output::Output;
use crate::panes::PaneId;
use crate::plugins::PluginInstruction;
use crate::{ClientId, ServerInstruction};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use yinz_bus::os_input_output::RenderReady;
use yinz_terminal::output::{NativeRenderState, NavigationFrame};
use yinz_types::pane_size::Viewport;

/// At least this many queued frames makes a client count as behind.
/// Readiness notifications re-enter the render debouncer.
const MAX_QUEUED_RENDERS: usize = 1;

/// Why the next render pass runs, which decides how much of the session it composes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum RenderRequest {
    /// Nothing asked since the last pass that answered a request.
    #[default]
    Unrequested,
    /// Something changed.
    Ordinary,
    /// A recipient may have caught up and nothing else changed. The pass resumes the tabs an
    /// earlier one deferred, if any can go, and recovers the clients whose frames were
    /// withheld. It stays set until something changes, because the debouncer can deliver a
    /// second pass for one burst of ACKs.
    Scoped,
}

/// Whether what this client shows is out of date and its window has room for the repaint.
fn client_can_recover(state: &NativeRenderState) -> bool {
    state.skipped_frames().is_some() && !state.window_is_full()
}

impl Screen {
    pub(super) fn request_client_repaint(&mut self, client: ClientId) -> Result<()> {
        self.core.pending_client_repaints.insert(client);
        self.force_client_repaint(client);
        self.render()
    }

    pub(super) fn force_client_repaint(&mut self, client: ClientId) {
        self.core.last_forwarded_osc7.remove(&client);
        // The screensaver removed placements and hid the cursor outside the server render stream.
        if let Some(watcher) = self.core.watcher_clients.get_mut(&client) {
            watcher.set_force_render();
        } else if let Ok(tab) = self.get_active_tab_mut(client) {
            tab.forget_host_display_state(client);
            tab.request_client_repaint(client, true);
        }
    }

    fn complete_client_repaints(&mut self, clients: Vec<ClientId>) -> Result<()> {
        for client in clients {
            if self.core.pending_client_repaints.remove(&client) {
                self.core
                    .bus
                    .senders
                    .send_to_server(ServerInstruction::RepaintComplete(client))
                    .context("complete client repaint")?;
            }
        }
        Ok(())
    }

    pub(super) fn watched_tab_id(&self) -> Option<TabId> {
        self.core
            .followed_client_id
            .filter(|_| !self.core.watcher_clients.is_empty())
            .map(|client| {
                self.core
                    .active_tab_ids
                    .get(&client)
                    .copied()
                    .or(self.core.departed_followed_tab_id)
                    .unwrap_or(TabId::new(0))
            })
    }

    pub fn render(&mut self) -> Result<()> {
        #[cfg(test)]
        if let Some(observe) = self.core.publication_observer.as_mut() {
            observe("render");
        }
        self.core.pane_subscriber_snapshots_dirty = true;
        self.schedule_render()
    }

    /// How long until a pane's synchronized-output lock lapses. The screen thread waits no
    /// longer than this, so a pane whose application never ends its frame still repaints.
    pub(super) fn sync_output_deadline(&self) -> Option<std::time::Duration> {
        let now = std::time::Instant::now();
        self.core
            .tabs
            .values()
            .filter_map(|tab| tab.sync_output_deadline())
            .min()
            .map(|deadline| deadline.saturating_duration_since(now))
    }

    /// Releases synchronized-output locks that lapsed by `now` and renders their panes.
    pub(super) fn expire_sync_output(&mut self, now: std::time::Instant) -> Result<()> {
        let mut expired = false;
        for tab in self.core.tabs.values_mut() {
            expired |= tab.expire_sync_output(now);
        }
        if expired {
            self.render()
                .context("render panes whose synchronized output lapsed")?;
        }
        Ok(())
    }

    /// How long until a client's newest input is old enough to acknowledge.
    pub(super) fn input_ack_deadline(&self) -> Option<std::time::Duration> {
        let now = std::time::Instant::now();
        self.core
            .native_render_clients
            .values()
            .filter_map(NativeRenderState::input_ack_deadline)
            .min()
            .map(|deadline| deadline.saturating_duration_since(now))
    }

    /// Asks for a pass if a client's newest input became old enough to acknowledge by `now`.
    /// Nothing on screen changed, so pane subscribers are not read again.
    pub(super) fn expire_input_acks(&mut self, now: std::time::Instant) {
        let mut due = false;
        for state in self.core.native_render_clients.values_mut() {
            due |= state.expire_input_ack(now);
        }
        if due {
            self.request_render_pass();
        }
    }

    /// Whether this client's next frame carries an acknowledgement of its input.
    fn owes_input_ack(&self, client: ClientId) -> bool {
        self.core
            .native_render_clients
            .get(&client)
            .is_some_and(NativeRenderState::owes_input_ack)
    }

    /// Build and send the plugin pane render report from now on only if `wanted`.
    pub(super) fn set_plugin_pane_render_report_wanted(&mut self, wanted: bool) -> Result<()> {
        let opened = wanted && !self.core.plugin_pane_render_report_wanted;
        self.core.plugin_pane_render_report_wanted = wanted;
        if opened {
            // A new subscriber gets the panes as they stand, not the next change to them. Not a
            // full render: that would also re-read every `yinz subscribe` pane.
            self.schedule_render()
                .context("render the panes for a new pane render report subscriber")?;
        }
        Ok(())
    }

    pub(super) fn schedule_render(&mut self) -> Result<()> {
        self.sync_tab_bar_rows()?;
        // here we schedule the RenderToClients background job, which decides when to render (see
        // yinz_bus::render_pacing) rather than actually rendering
        //
        // when this job decides to render, it sends back the ScreenInstruction::RenderToClients
        // message, triggering our render_to_clients method which does the actual rendering

        self.report_pane_tabs()?;

        self.request_render_pass();
        Ok(())
    }

    /// Ask for a pass because something changed. Only this and `resume_deferred_render` may send
    /// the job: a pass that does not know about a change can leave it out.
    pub(super) fn request_render_pass(&mut self) {
        self.core.render_request = RenderRequest::Ordinary;
        let _ = self
            .core
            .bus
            .senders
            .send_to_background_jobs(BackgroundJob::RenderToClients);
    }

    /// Whether the client must catch up before it is sent another frame: a native client with a
    /// full window of unacknowledged frames, or any client whose writer is behind.
    ///
    /// Each has its own wake-up. The ACK that reopens a window resumes a deferred render, so
    /// the writer is not asked while the window is full; the resumed pass asks it, arming
    /// `ready` if it is behind.
    fn client_render_is_blocked(&self, client: ClientId, ready: &RenderReady) -> bool {
        #[cfg(feature = "native-update-test-support")]
        if super::native_update::test_clock::bootstrap_is_backlogged(client) {
            return true;
        }
        if self.native_window_is_full(client) {
            return true;
        }
        self.core
            .bus
            .os_input
            .as_ref()
            .and_then(|os| os.client_render_backlog_and_notify(client, MAX_QUEUED_RENDERS, ready))
            .is_some_and(|backlog| backlog.queued_renders >= MAX_QUEUED_RENDERS)
    }

    /// Whether a native client has as many unacknowledged frames, or bytes of them, as it may.
    /// The byte limit follows its ACK round trips, so an ACK can also raise it. ANSI clients,
    /// watchers and pane subscribers send no ACKs and have no window.
    pub(super) fn native_window_is_full(&self, client: ClientId) -> bool {
        self.core
            .native_render_clients
            .get(&client)
            .is_some_and(NativeRenderState::window_is_full)
    }

    /// Whether the last `deferred_tabs` held back the tab this client is on.
    fn active_tab_is_deferred(&self, client: ClientId) -> bool {
        self.core
            .active_tab_ids
            .get(&client)
            .is_some_and(|tab_id| self.core.deferred_render_tabs.contains(tab_id))
    }

    /// `known` holds this pass's answers, so a client in several recipient sets - its tab, the
    /// watched tab, the pane subscribers - is asked once.
    fn recipients_are_blocked(
        &self,
        recipients: impl Iterator<Item = ClientId>,
        known: &mut HashMap<ClientId, bool>,
        ready: &RenderReady,
    ) -> bool {
        let mut has_blocked = false;
        let mut has_ready = false;
        // Do not short-circuit: every recipient whose writer is behind must have its readiness
        // callback armed.
        for client in recipients {
            let blocked = *known
                .entry(client)
                .or_insert_with(|| self.client_render_is_blocked(client, ready));
            has_blocked |= blocked;
            has_ready |= !blocked;
        }
        has_blocked && !has_ready
    }

    /// Check each client's window and queue, arming the queues that are behind, before deciding
    /// which tabs can consume dirty state.
    pub(super) fn deferred_tabs(&mut self) -> &HashSet<TabId> {
        // Reuse one notifier, cloned only into the queues of clients that are behind.
        let ready = self.core.render_writer_ready.get_or_init(|| {
            let to_screen = self.core.bus.senders.to_screen.clone();
            Arc::new(move || {
                if let Some(to_screen) = &to_screen {
                    to_screen
                        .send(crate::screen::ScreenInstruction::RenderWriterReady)
                        .context("failed to tell the screen a client writer caught up")
                        .non_fatal();
                }
            })
        });
        self.core.deferred_render_tabs.clear();
        let mut blocked_client = None;
        let connected_clients = self.core.connected_clients.borrow();
        if connected_clients.len() == 1
            && self.core.watcher_clients.is_empty()
            && self.core.pane_render_subscribers.is_empty()
            && let Some(&client) = connected_clients.iter().next()
        {
            let blocked = self.client_render_is_blocked(client, ready);
            if !blocked {
                self.core.deferred_subscriber_renders = false;
                return &self.core.deferred_render_tabs;
            }
            blocked_client = Some(client);
        }
        let mut known = HashMap::new();
        if let Some(client) = blocked_client {
            known.insert(client, true);
        }
        let followed_tab = self.watched_tab_id();
        for (tab_id, tab) in &self.core.tabs {
            let recipients = connected_clients
                .iter()
                .filter(|client| {
                    tab.has_connected_client(client)
                        && !self.core.watcher_clients.contains_key(client)
                })
                .copied()
                .chain(
                    self.core
                        .watcher_clients
                        .keys()
                        .copied()
                        .filter(|_| followed_tab == Some(*tab_id)),
                );
            if self.recipients_are_blocked(recipients, &mut known, ready) {
                self.core.deferred_render_tabs.insert(*tab_id);
            }
        }
        self.core.deferred_subscriber_renders = self.subscriber_snapshots_pending()
            && self.recipients_are_blocked(
                self.core.pane_render_subscribers.keys().copied(),
                &mut known,
                ready,
            );
        &self.core.deferred_render_tabs
    }

    /// Request a render if the last pass deferred one, or if a client whose frames were withheld
    /// can take one again. Called when a recipient may have caught up: its writer drained, its
    /// ACK reopened its window, or it left.
    pub(super) fn resume_deferred_render(&mut self) {
        if !self.core.deferred_render_tabs.is_empty()
            || self.core.deferred_subscriber_renders
            || self
                .core
                .native_render_clients
                .values()
                .any(client_can_recover)
        {
            if self.core.render_request == RenderRequest::Unrequested {
                self.core.render_request = RenderRequest::Scoped;
            }
            self.core
                .bus
                .senders
                .send_to_background_jobs(BackgroundJob::RenderToClients)
                .context("failed to resume a deferred render")
                .non_fatal();
        }
    }

    /// Records where each client's tab starts in its terminal, and fits the tab bar to the display
    /// cutouts there.
    fn sync_presentations(&mut self) {
        let presentations: Vec<_> = self
            .core
            .active_tab_ids
            .iter()
            .filter_map(|(client, tab_id)| {
                let tab = self.core.tabs.get(tab_id)?;
                let terminal = *self.core.client_sizes.get(client)?;
                Some((
                    *client,
                    *tab_id,
                    crate::output::Presentation {
                        terminal,
                        content: tab.size(),
                        background: self.core.style.pane_surround(),
                    },
                ))
            })
            .collect();
        for (client, tab_id, presentation) in presentations {
            if self
                .core
                .client_presentations
                .insert(client, (tab_id, presentation))
                != Some((tab_id, presentation))
                && let Some(tab) = self.core.tabs.get_mut(&tab_id)
            {
                tab.forget_host_display_state(client);
                tab.request_client_repaint(client, true);
                self.permissions
                    .presentation_changed(client, presentation.offset());
            }
            if let Some(tab) = self.core.tabs.get_mut(&tab_id) {
                tab.sync_top_cutouts(client, presentation.offset())
                    .map(|resized| self.core.cutout_resize_pending |= resized)
                    .context("fit a tab to its viewer's display cutout")
                    .non_fatal();
            }
        }
    }

    /// Readies a tab for clients that just came to it. Its plugins learn now, rather than from the
    /// first frame, what size and cutout they have there, so that they draw once.
    pub(super) fn ready_tab_for_viewers(&mut self, tab_id: TabId) {
        self.sync_tab_bar_rows()
            .context("settle group rows before sizing viewer grids")
            .non_fatal();
        self.sync_presentations();
        let inputs = self.pane_grid_inputs();
        let viewers = self.viewers_of(tab_id);
        let resized = self
            .core
            .tabs
            .get_mut(&tab_id)
            .map(|tab| tab.sync_pane_grids(&viewers, &inputs))
            .unwrap_or_default();
        for client in resized {
            self.interrupt_grid_gesture(client);
        }
    }

    /// Holds the next frames until the plugins on screen that a viewer of this tab has not seen
    /// yet draw something, within the limit of `RenderBlocker`. A tab's plugins hear about tabs
    /// and modes only while it has a viewer, so the first time their panes would be blank.
    pub(super) fn await_first_plugin_frames(&mut self, tab_id: TabId) {
        for client in self.viewers_of(tab_id) {
            if !self.core.bus.senders.session.owns_attachment(client) {
                continue;
            }
            let Some(tab) = self.core.tabs.get(&tab_id) else {
                return;
            };
            for plugin_id in tab.plugins_awaiting_first_frame(client) {
                self.core
                    .render_blocker
                    .register_blocking_plugin(plugin_id, client);
            }
        }
    }

    fn viewers_of(&self, tab_id: TabId) -> Vec<ClientId> {
        self.core
            .active_tab_ids
            .iter()
            .filter_map(|(client, tab)| (*tab == tab_id).then_some(*client))
            .collect()
    }

    pub fn render_to_clients(&mut self) -> Result<()> {
        self.render_to_clients_traced(false)
    }

    pub(crate) fn render_to_clients_traced(&mut self, trace_attach: bool) -> Result<()> {
        // this method does the actual rendering and is triggered by a debounced BackgroundJob (see
        // the render method for more details)
        // A change of rendered layers can precede the next tab or pane report.
        if self.core.bus.senders.session.status_targets.watched() {
            self.report_status_targets()?;
        }
        let err_context = "failed to render screen";
        let trace_started_at = std::time::Instant::now();
        if trace_attach {
            log::info!("attach trace: render frame setup begin");
        }

        let scoped = self.core.render_request == RenderRequest::Scoped;
        if self.core.render_request == RenderRequest::Ordinary {
            self.core.render_request = RenderRequest::Unrequested;
        }
        let was_deferred = self.core.deferred_render_tabs.clone();
        let subscribers_were_deferred = self.core.deferred_subscriber_renders;
        self.deferred_tabs();
        if scoped
            && was_deferred.is_subset(&self.core.deferred_render_tabs)
            && !(subscribers_were_deferred && !self.core.deferred_subscriber_renders)
        {
            // Nothing that waited can go, so only the clients that caught up need a frame.
            // Overlays are sampled when the other viewers last were: this pass neither moves
            // them nor records where they are.
            let now = self
                .core
                .last_composed_at
                .unwrap_or_else(|| self.frame_now());
            self.recover_clients(now).context(err_context)?;
            self.core.deferred_render_tabs = was_deferred;
            return Ok(());
        }
        let clock_was_running = self.core.animation_clock.is_some();
        let mut overlays_receded = false;
        // One instant for the whole frame. Every animation is *sampled* here rather than advanced
        // on the clock tick, so there is no skew between "advance" and "paint" and every frame -
        // whoever scheduled it - moves the animation to where the wall clock says it should be.
        let now = self.frame_now();
        self.core.last_composed_at = Some(now);
        self.reap_settled_notifications(now);
        self.notices
            .notification_return_retry_until
            .retain(|_, until| now < *until);
        self.notices
            .build_notices
            .retain(|_, (id, until)| now < *until && self.core.resolving_plugins.contains_key(id));
        self.advance_frame_color_fades(now);
        self.advance_plugin_loading_animations();

        // Derive each tab's geometry from its viewers, preserving unviewed tabs' last layout. An
        // incomplete reflow retries on the next frame, so it must not abort this one: the screen
        // thread treats a failed frame as fatal, and a rejected client is still on its way out.
        self.reflow_all_tabs().context(err_context).non_fatal();
        let permission_modals = self.prepare_permission_modal_render();
        self.sync_presentations();
        if self.core.cutout_resize_pending {
            self.report_pane_state()
                .context("publish pane sizes after fitting display cutouts")
                .non_fatal();
        }
        let surface = self.surface_size();
        if trace_attach {
            log::info!(
                "attach trace: render frame setup and tab sizing complete after {:?}",
                trace_started_at.elapsed()
            );
        }

        let flashing_titles: HashSet<_> = self
            .agents
            .flash_panes()
            .filter(|id| {
                self.core.pane_animations
                    && self
                        .get_pane_info(*id)
                        .is_some_and(|pane| self.agents.pane_title_hook_is_flashing(&pane, now))
            })
            .collect();
        let watched_tab_id = self.watched_tab_id();
        for (tab_id, tab) in &mut self.core.tabs {
            for id in tab.get_all_pane_ids() {
                if let Some(term) = tab.get_terminal_mut(id) {
                    term.set_agent_hook_flash(flashing_titles.contains(&id));
                }
            }
            tab.sample_overlay_ripples(now, self.core.pane_animations);
            tab.sample_waiting_pulses(
                now,
                self.core.pane_animations
                    && (self.core.active_tab_ids.values().any(|id| id == tab_id)
                        || watched_tab_id == Some(*tab_id)),
                self.core
                    .followed_client_id
                    .filter(|_| watched_tab_id == Some(*tab_id)),
            );
        }

        // Both outputs get the same inputs, so a pane keeps one size through the frame.
        let pane_grid_inputs = self.pane_grid_inputs();

        // Separate rendering for regular clients and watchers
        let has_regular_clients = self
            .core
            .connected_clients
            .borrow()
            .iter()
            .any(|id| !self.core.watcher_clients.contains_key(id));
        let has_watchers = !self.core.watcher_clients.is_empty(); // No change needed
        self.prepare_command_palette_render();

        // Track pane output consumed by regular clients for conditional watcher rendering.
        let mut replay_contents = HashSet::new();
        let mut replay_frames = HashSet::new();
        let mut replay_boundaries = false;
        let mut replay_margin_damage = Vec::new();
        // A display clear the regular pass emits never reaches watchers through pane replay.
        let mut replay_clear = false;

        // === PHASE 1: Render for regular clients ===
        if has_regular_clients {
            if trace_attach {
                log::info!("attach trace: render regular-client pane rendering begin");
            }
            let mut output = self.empty_output();
            output.set_pane_grid_inputs(pane_grid_inputs.clone(), true);
            // Pane text for plugins is read only while one subscribes to it.
            output.set_collect_pane_render_report(self.core.plugin_pane_render_report_wanted);

            output.pane_change_client = self.core.followed_client_id.filter(|_| has_watchers);

            // Before any pane renders: work out which cells this frame's toasts have stopped
            // covering and ask the panes under them to repaint. A pane only emits chunks for rows
            // its own grid calls dirty, so a toast that slid off a cell would otherwise leave its
            // own border sitting there - a trail that only cleared when the toast was finally
            // removed. Narrowed to the panes actually overlapping the damage, and empty on every
            // frame where the toasts only grew, so an arriving toast costs nothing.
            for (tab_id, damage) in self.prepare_notification_damage(now, surface) {
                overlays_receded = true;
                if let Some(tab_id) = tab_id
                    && let Some(tab) = self.core.tabs.get_mut(&tab_id)
                {
                    tab.force_render_panes_intersecting(&damage);
                }
            }

            let overlay_surfaces = self.set_overlay_geometry(&mut output, now);

            // Only the panes here: the cursor is placed further down, once the toasts have painted
            // too. Whether a tab lives is not decided here - `Screen::settle_tabs` closes an
            // emptied tab after the instruction that emptied it - so an unusable tab reaching
            // this loop is one being kept on purpose: still loading,
            // or the last tab waiting for its replacement. Drawing it is harmless:
            // `render_panes` copes with no active tiled pane, and its overlays are what there
            // is to see.
            let mut tabs_that_rendered: Vec<TabId> = vec![];
            for (tab_index, tab) in &mut self.core.tabs {
                if !self.core.deferred_render_tabs.contains(tab_index)
                    && (tab.should_retain_tab() || !tab.is_pending())
                {
                    // Pass None for normal client rendering
                    tab.render_panes(&mut output, None).context(err_context)?;
                    tabs_that_rendered.push(*tab_index);
                }
            }
            for client in output.take_resized_pane_grids() {
                self.interrupt_grid_gesture(client);
            }
            // Rendering can set and consume a tab's clear flag (eg. when adopting stacks).
            replay_clear = self
                .core
                .followed_client_id
                .filter(|_| has_watchers)
                .is_some_and(|client| output.host_display_cleared_for_client(client));
            // Watchers need pane contents consumed by the regular-client pass, but menus and
            // notifications paint independently and must not force a full pane repaint.
            replay_contents = std::mem::take(&mut output.rendered_pane_contents);
            replay_frames = std::mem::take(&mut output.rendered_pane_frames);
            replay_boundaries = output.rendered_pane_boundaries;
            replay_margin_damage = std::mem::take(&mut output.rendered_margin_damage);
            if trace_attach {
                log::info!(
                    "attach trace: render regular-client panes complete after {:?}",
                    trace_started_at.elapsed()
                );
            }

            // notifications paint over the panes, so they're emitted once every tab has rendered
            for (client, viewport) in &overlay_surfaces {
                self.render_passive_overlays(&mut output, *viewport, *client, now)
                    .context(err_context)?;
            }

            // The cursor goes after the toasts, not inside each tab's render. `render_cursor` only
            // re-places the cursor when something painted this frame, and a toast repainting on
            // its own is exactly that - a frame whose only chunks belong to a layer the tab cannot
            // see. Deciding before they painted left such a frame with no goto at all, so the
            // cursor stayed wherever the toast's last absolute goto put it: blinking in the
            // bottom-right of the box.
            for tab_index in &tabs_that_rendered {
                if let Some(tab) = self.core.tabs.get_mut(tab_index) {
                    tab.render_cursor_last(&mut output, None);
                }
            }

            // Not for a client whose tab is held back. Its panes and toasts are dropped from this
            // frame, since no rendered tab put it in; the palette's cursor instruction would put
            // it in anyway, sending a behind client a frame every pass with its cursor on a
            // palette that is not drawn. The palette paints with the tab once it catches up.
            let palette_clients: Vec<ClientId> = self
                .palette
                .command_palettes
                .keys()
                .copied()
                .filter(|client_id| {
                    self.palette.palette_owns_input(*client_id)
                        && !self.active_tab_is_deferred(*client_id)
                })
                .collect();
            // The modal's cursor instruction would likewise send a held-back native client a
            // frame every pass, past its window. The modal paints with the tab once it resumes.
            let permission_modals = permission_modals
                .into_iter()
                .filter(|(client, ..)| {
                    !(self.core.native_render_clients.contains_key(client)
                        && self.active_tab_is_deferred(*client))
                })
                .collect();
            self.render_input_overlays(&mut output, &palette_clients, permission_modals, now)
                .context(err_context)?;

            let pane_render_report = output.drain_pane_render_report();

            self.deliver_to_pane_subscribers(Some(&pane_render_report));

            // Empty reports are sent too while a plugin subscribes: the plugin thread keeps
            // each deferred client's history from them.
            if self.core.plugin_pane_render_report_wanted {
                let _ = self
                    .core
                    .bus
                    .senders
                    .send_to_plugin(PluginInstruction::PaneRenderReport(pane_render_report));
            }

            let mut bell_state_changed = false;
            let mut has_bell = false;

            if self.core.visual_bell {
                let mut panes_to_flash: Vec<PaneId> = vec![];
                let mut tabs_to_flash: Vec<TabId> = vec![];

                let active_tab_ids_snapshot: Vec<TabId> =
                    self.core.active_tab_ids.values().copied().collect();

                for tab in self.core.tabs.values_mut() {
                    if self.core.deferred_render_tabs.contains(&tab.id()) {
                        continue;
                    }
                    let is_active = active_tab_ids_snapshot.contains(&tab.id());
                    let (new_panes, tab_newly_set) =
                        tab.check_and_handle_bell_notifications(is_active);
                    if !new_panes.is_empty() {
                        panes_to_flash.extend(new_panes);
                        bell_state_changed = true;
                    }
                    if tab_newly_set {
                        tabs_to_flash.push(tab.id());
                        bell_state_changed = true;
                    }
                }

                has_bell = !panes_to_flash.is_empty() || !tabs_to_flash.is_empty();
                if !panes_to_flash.is_empty() {
                    let _ = self
                        .core
                        .bus
                        .senders
                        .send_to_background_jobs(BackgroundJob::FlashPaneBell(panes_to_flash));
                }
                for tab_id in tabs_to_flash {
                    let _ = self
                        .core
                        .bus
                        .senders
                        .send_to_background_jobs(BackgroundJob::FlashTabBell(tab_id));
                }
            } else {
                // visual_bell disabled: still detect bell for ANSI BEL forwarding only
                for tab in self.core.tabs.values_mut() {
                    if self.core.deferred_render_tabs.contains(&tab.id()) {
                        continue;
                    }
                    if tab.check_and_consume_bells_without_visual_notification() {
                        has_bell = true;
                    }
                }
            }

            if has_bell {
                // Not to watchers: their stream is the watcher pass's, and a pre-vte or post-vte
                // instruction gives its client a frame even when none of its panes rendered.
                output.add_post_vte_instruction_to_multiple_clients(
                    self.core
                        .active_tab_ids
                        .iter()
                        .filter(|(client_id, tab_id)| {
                            !self.core.watcher_clients.contains_key(client_id)
                                && !self.core.deferred_render_tabs.contains(tab_id)
                        })
                        .map(|(client_id, _)| *client_id),
                    "\u{7}", // ANSI BEL
                );
            }

            let withheld = self.withhold_behind_clients(&mut output);

            let mut has_osc7_update = false;
            let clients: Vec<_> = self
                .core
                .active_tab_ids
                .iter()
                .filter(|(client, tab)| {
                    !self.core.watcher_clients.contains_key(client)
                        && !self.core.deferred_render_tabs.contains(tab)
                        && !withheld.contains(client)
                })
                .map(|(client, _)| *client)
                .collect();
            for client in clients {
                has_osc7_update |= self.forward_osc7(&mut output, client);
            }

            if output.is_dirty() || has_bell || has_osc7_update || self.native_panes_differ(&output)
            {
                if trace_attach {
                    log::info!("attach trace: render output serialization begin");
                }
                let native: Vec<_> = self
                    .core
                    .native_render_clients
                    .keys()
                    .copied()
                    .filter(|client| !withheld.contains(client))
                    .collect();
                self.send_native_frames(&mut output, &native, now)
                    .context(err_context)?;
                let mut serialized_output = output.serialize().context(err_context)?;
                for (client, bytes) in &mut serialized_output {
                    if let Some((_, presentation)) = self.core.client_presentations.get(client) {
                        *bytes = presentation.present(std::mem::take(bytes));
                    }
                }
                if trace_attach {
                    log::info!(
                        "attach trace: render output serialization complete clients={} bytes={} after {:?}",
                        serialized_output.len(),
                        serialized_output.values().map(String::len).sum::<usize>(),
                        trace_started_at.elapsed()
                    );
                }
                if !serialized_output.is_empty() {
                    if trace_attach {
                        log::info!("attach trace: render enqueue to server main loop begin");
                    }
                    let repainted: Vec<_> = serialized_output
                        .keys()
                        .copied()
                        .filter(|client| {
                            (self.core.pending_client_repaints.contains(client)
                                || self
                                    .transfer
                                    .pending_update_client_ready
                                    .contains_key(client))
                                && self
                                    .core
                                    .active_tab_ids
                                    .get(client)
                                    .is_some_and(|tab| tabs_that_rendered.contains(tab))
                        })
                        .collect();
                    self.core
                        .bus
                        .senders
                        .send_to_server(ServerInstruction::Render(Some(serialized_output)))
                        .context(err_context)?;
                    for client in &repainted {
                        if let Some((operation, source_client)) =
                            self.transfer.pending_update_client_ready.get(client)
                        {
                            self.core
                                .bus
                                .senders
                                .send_to_server(ServerInstruction::UpdateClientReady {
                                    client: *client,
                                    operation: operation.clone(),
                                    source_client: *source_client,
                                })
                                .context("acknowledge restored migration client after rendering")?;
                            self.transfer.pending_update_client_ready.remove(client);
                        }
                    }
                    self.complete_client_repaints(repainted)?;
                    if trace_attach {
                        log::info!(
                            "attach trace: render enqueue to server main loop complete after {:?}",
                            trace_started_at.elapsed()
                        );
                    }
                }
            } else {
                // A due acknowledgement or routing change belongs only to that viewer.
                let acknowledged: Vec<_> =
                    self.core
                        .active_tab_ids
                        .iter()
                        .filter(|(client, tab)| {
                            !self.core.watcher_clients.contains_key(client)
                                && !withheld.contains(client)
                                && tabs_that_rendered.contains(tab)
                                && self.core.native_render_clients.get(client).is_some_and(
                                    |state| {
                                        state.owes_input_ack()
                                            || self.navigation_frame(**client, state)
                                                != state.navigation
                                    },
                                )
                        })
                        .map(|(client, _)| *client)
                        .collect();
                if !acknowledged.is_empty() {
                    output.keep_only_clients(&acknowledged);
                    self.send_native_frames(&mut output, &acknowledged, now)
                        .context(err_context)?;
                }
            }

            let derived_names_changed = self.update_plugin_tab_names();
            if bell_state_changed || derived_names_changed {
                self.log_and_report_session_state()?;
            }
        } else {
            // No regular clients — query subscribed panes directly.
            self.deliver_to_pane_subscribers(None);
        }

        self.report_pane_tabs()?;

        // === PHASE 2: Render for watchers ===
        if has_watchers
            && watched_tab_id
                .is_some_and(|tab_id| !self.core.deferred_render_tabs.contains(&tab_id))
            && let (Some(followed_client_id), Some(focused_tab_index_of_followed_client_id)) =
                (self.core.followed_client_id, watched_tab_id)
        {
            // Create fresh output for watchers
            let mut watcher_output = self.empty_output();
            watcher_output.set_pane_grid_inputs(pane_grid_inputs, false);

            // This frame carries the followed client's id but goes to the watchers' terminals,
            // so what that client's host can do says nothing about it. One stream serves every
            // watcher, so anything short of unanimity keeps hiding the cursor while the frame
            // paints: a hide nobody needed costs a `?25h`, a missing one is a cursor visibly
            // chasing the repaint.
            let every_watcher_presents_frames_atomically = {
                let capabilities = self.core.synchronized_output_capabilities.borrow();
                self.core
                    .watcher_clients
                    .keys()
                    .all(|watcher_id| capabilities.get(watcher_id).copied().unwrap_or(false))
            };
            watcher_output
                .set_host_presents_frames_atomically(every_watcher_presents_frames_atomically);

            let any_watcher_needs_force_render = self
                .core
                .watcher_clients
                .values()
                .any(|state| state.should_force_render());

            // A watcher is watching a particular client's screen, so it sees that client's
            // menu too - otherwise the watcher would see a pane the followed user is plainly
            // interacting with and no sign of what they are interacting with it through.
            let watcher_surface = self.tab_surface(focused_tab_index_of_followed_client_id);
            // Before the tab renders, for the reason the regular path gives: the cursor this
            // output places is the followed client's, and it must not be placed on a cell that
            // client's own menu is about to cover.
            if let Some(watcher_surface) = watcher_surface {
                watcher_output.set_context_menu_rects(
                    self.menus
                        .context_menu_cell_rect(followed_client_id, watcher_surface)
                        .into_iter()
                        .collect(),
                );
            }
            watcher_output.set_input_overlay_clients(
                self.palette
                    .command_palettes
                    .keys()
                    .copied()
                    .filter(|client| self.palette.palette_owns_input(*client)),
            );
            if let Some(tab) = self
                .core
                .tabs
                .get_mut(&focused_tab_index_of_followed_client_id)
                .as_mut()
            {
                let recovered = std::mem::take(&mut self.core.watcher_chrome_replay);
                replay_frames.extend(recovered.frames);
                replay_boundaries |= recovered.boundaries;
                let repaint_whole = any_watcher_needs_force_render
                    || replay_clear
                    || tab.should_clear_display_before_rendering();
                if repaint_whole {
                    // A watcher about to be repainted whole has not necessarily seen this
                    // screen before - it may have just attached, resized, or changed which
                    // client it follows, none of which the tab's memo (which is keyed by the
                    // followed client, one entry for every watcher) can tell apart. State the
                    // cursor from scratch for it.
                    tab.forget_watcher_host_display_state(followed_client_id);
                    tab.prepare_full_render_for_client(followed_client_id);
                    // A forced pane repaint cannot erase overlays outside the panes.
                    watcher_output
                        .add_pre_vte_instruction_to_client(followed_client_id, "\u{1b}[m\u{1b}[2J");
                    watcher_output.mark_host_display_cleared_for_client(followed_client_id);
                } else {
                    tab.prepare_margin_replay(&replay_margin_damage);
                    if replay_boundaries {
                        tab.invalidate_boundaries(followed_client_id);
                    }
                    for pane_id in &replay_contents {
                        if let Some(pane) = tab.get_pane_with_id_mut(*pane_id) {
                            pane.prepare_content_replay(followed_client_id);
                        }
                    }
                    for pane_id in &replay_frames {
                        if let Some(pane) = tab.get_pane_with_id_mut(*pane_id) {
                            pane.invalidate_frame(followed_client_id);
                        }
                    }
                }
                // A watcher whose last frame ended in a serialization-time `?25l` has a host
                // cursor the memo does not describe: it is down, and the goto that "placed" it
                // was clamped to that watcher's edge. Say so before the cursor pass, so the
                // frame that brings the cursor back into range is itself the frame that says
                // `?25h` and where - rather than a goto to an already-hidden cursor, with the
                // correction deferred to a frame nothing will schedule.
                //
                // Stated whatever this frame is about to do, rather than only when the cursor
                // is coming back: where it will land is not knowable here, since `render_panes`
                // may still groupify a stack and move the active pane out from under it. A
                // frame that is still cropped pays a `?25h` and a goto that the `?25l` appended
                // after them undoes - and only ever on a host that presents frames atomically,
                // which is the only kind that can reach this at all: a watcher whose frame is
                // painted incrementally has its cursor hidden for the frame, which makes
                // `must_show` true on its own.
                let a_watchers_cursor_was_cropped = self
                    .core
                    .watcher_clients
                    .values()
                    .any(|watcher_state| watcher_state.cursor_was_cropped());
                if a_watchers_cursor_was_cropped {
                    tab.mark_watcher_host_cursor_cropped(followed_client_id);
                }
                tab.render_panes(&mut watcher_output, Some(followed_client_id))
                    .context(err_context)?;
            }
            for client in watcher_output.take_resized_pane_grids() {
                self.interrupt_grid_gesture(client);
            }
            if let Some(watcher_surface) = watcher_surface {
                self.render_context_menu(&mut watcher_output, watcher_surface, followed_client_id)
                    .context(err_context)?;
            }
            if let Some(tab) = self
                .core
                .tabs
                .get_mut(&focused_tab_index_of_followed_client_id)
            {
                tab.render_cursor_last(&mut watcher_output, Some(followed_client_id));
                watcher_output
                    .set_kitty_visible_panes(followed_client_id, tab.kitty_visible_pane_ids());
            }
            self.render_command_palettes(
                &mut watcher_output,
                std::iter::once(followed_client_id),
                true,
            )
            .context(err_context)?;

            // Send the rendered output to all watcher clients
            if watcher_output.is_dirty() {
                self.render_watcher_output(&watcher_output, followed_client_id)?;
            }
        }
        if trace_attach {
            log::info!(
                "attach trace: render frame complete after {:?}",
                trace_started_at.elapsed()
            );
        }

        self.recover_clients(now).context(err_context)?;
        // Two idle tabs that each wait for a viewer would otherwise resume each other forever.
        // A tab whose overlays may have just settled does still have something to paint.
        if scoped && !clock_was_running && !overlays_receded {
            self.core
                .deferred_render_tabs
                .retain(|tab| was_deferred.contains(tab));
        }

        // Release the clock only after the settled borders have been painted.
        self.sync_animation_clock(now)?;
        Ok(())
    }

    fn empty_output(&self) -> Output {
        let mut output = Output::new(
            self.core.sixel_image_store.clone(),
            self.core.character_cell_size.clone(),
            self.core.styled_underlines,
            self.core.osc8_hyperlinks,
            self.core.kitty_image_store.clone(),
            self.core.kitty_host_capabilities.clone(),
            self.core.client_kitty_host_state.clone(),
            self.core.sixel_host_capabilities.clone(),
            self.core.synchronized_output_capabilities.clone(),
        );
        output.ctrl_wheel_text_clients = self
            .core
            .native_render_clients
            .iter()
            .filter(|(_, state)| {
                state.agreement.features & yinz_types::render_negotiation::CTRL_WHEEL_TEXT_SIZE != 0
            })
            .map(|(&client, _)| client)
            .collect();
        output
    }

    /// Tell a regular output, before any pane renders, which cells the overlays will cover.
    /// Returns the viewport of each client that can have toasts or a menu.
    fn set_overlay_geometry(
        &self,
        output: &mut Output,
        now: std::time::Instant,
    ) -> Vec<(ClientId, Viewport)> {
        output.set_input_overlay_clients(
            self.palette
                .command_palettes
                .keys()
                .copied()
                .filter(|client| self.palette.palette_owns_input(*client))
                .chain(self.permissions.permission_modal_clients()),
        );
        // On almost every frame there is neither a toast nor a menu, so it is not worth walking
        // the client list to find out.
        if self.notices.notifications.is_empty()
            && self.notices.notification_browsers.is_empty()
            && self.notices.notification_return_retry_until.is_empty()
            && self.notices.build_notices.is_empty()
            && self.menus.context_menus.is_empty()
        {
            return vec![];
        }
        let surfaces: Vec<_> = self
            .core
            .connected_clients
            .borrow()
            .iter()
            .filter(|client| !self.core.watcher_clients.contains_key(client))
            .map(|client| (*client, self.overlay_viewport(*client)))
            .collect();
        // Set before pane rendering so fake cursors also respect this client's toast geometry.
        output.set_notification_rects(
            surfaces
                .iter()
                .map(|(client, viewport)| {
                    (
                        *client,
                        self.notification_occlusion_rects(*viewport, now, *client),
                    )
                })
                .collect(),
        );
        // ...and the same for the menus, which are drawn above even the toasts. Per client,
        // because a menu belongs to the client that opened it.
        output.set_context_menu_rects(
            surfaces
                .iter()
                .filter_map(|(client, viewport)| {
                    self.menus.context_menu_cell_rect(*client, *viewport)
                })
                .collect(),
        );
        surfaces
    }

    /// Where a client's toasts and menus are laid out: its tab, or the session without one.
    fn overlay_viewport(&self, client: ClientId) -> Viewport {
        self.client_surface(client).unwrap_or_else(|| {
            let surface = self.surface_size();
            Viewport {
                x: 0,
                y: 0,
                cols: surface.cols,
                rows: surface.rows,
            }
        })
    }

    /// The overlays a client's cursor is placed after.
    fn render_passive_overlays(
        &self,
        output: &mut Output,
        viewport: Viewport,
        client: ClientId,
        now: std::time::Instant,
    ) -> Result<()> {
        if !self.palette.palette_owns_input(client) {
            self.render_notifications(output, viewport, client, now)?;
        }
        // Menus paint above the toasts in this client's tab geometry.
        self.render_context_menu(output, viewport, client)
    }

    /// The overlays that place the cursor themselves, with the toasts above a palette.
    fn render_input_overlays(
        &mut self,
        output: &mut Output,
        palette_clients: &[ClientId],
        permission_modals: Vec<PermissionModalFrame>,
        now: std::time::Instant,
    ) -> Result<()> {
        self.render_command_palettes(output, palette_clients.iter().copied(), false)?;
        for client in palette_clients {
            let viewport = self.overlay_viewport(*client);
            self.render_notifications(output, viewport, *client, now)?;
        }
        self.render_permission_modals(output, permission_modals)
            .context("render permission modal")
    }

    /// The directory a client's host should be told about, if it differs from the last one.
    fn unforwarded_osc7(&self, client: ClientId) -> Option<Option<&str>> {
        let current = self
            .get_active_tab(client)
            .ok()?
            .get_active_pane(client)
            .and_then(|pane| pane.terminal()?.osc7_payload());
        let last = self
            .core
            .last_forwarded_osc7
            .get(&client)
            .and_then(|uri| uri.as_deref());
        (current != last).then_some(current)
    }

    /// Give the output what it needs to know about the client's tab besides its panes' contents,
    /// and forward a changed directory. Returns whether there was one to forward.
    fn forward_osc7(&mut self, output: &mut Output, client: ClientId) -> bool {
        if let Ok(tab) = self.get_active_tab(client) {
            output.set_kitty_visible_panes(client, tab.kitty_visible_pane_ids());
        }
        let Some(uri) = self
            .unforwarded_osc7(client)
            .map(|uri| uri.map(str::to_owned))
        else {
            return false;
        };
        if let Some(uri) = &uri {
            output.add_post_vte_instruction_to_client(client, &format!("\x1b]7;{uri}\x1b\\"));
        }
        let forwarded = uri.is_some();
        self.core.last_forwarded_osc7.insert(client, uri);
        forwarded
    }

    pub(super) fn update_navigation_intercepts(
        &mut self,
        intercepts: &HashMap<ClientId, crate::plugins::PluginId>,
    ) {
        let clients = intercepts.keys().copied().collect();
        if self.core.navigation_intercepts != clients {
            self.core.navigation_intercepts = clients;
            if self.core.native_render_clients.values().any(|state| {
                state.agreement.features & yinz_types::render_negotiation::NAVIGATION != 0
            }) {
                self.request_render_pass();
            }
        }
    }

    pub(super) fn navigation_frame(
        &self,
        client: ClientId,
        state: &NativeRenderState,
    ) -> Option<NavigationFrame> {
        if state.agreement.features & yinz_types::render_negotiation::NAVIGATION == 0
            || self.core.watcher_clients.contains_key(&client)
            || self.palette.command_palette_is_open(client)
            || self.menus.context_menu_is_open(client)
            || self
                .permissions
                .permission_modal_clients()
                .any(|id| id == client)
        {
            return None;
        }
        let tab = self.get_active_tab(client).ok()?;
        let active = tab.agent_tab_incarnation().to_owned();
        let order = self
            .navigation_tabs(tab.id())
            .into_iter()
            .map(|id| {
                self.core
                    .tabs
                    .get(&id)
                    .filter(|tab| !tab.is_pending())
                    .map(|tab| tab.agent_tab_incarnation().to_owned())
            })
            .collect::<Option<Vec<_>>>()?;
        if !order.contains(&active) {
            return None;
        }
        let dialog = self.dialog_holds_focus(client);
        let shortcuts = if dialog || self.core.navigation_intercepts.contains(&client) {
            Default::default()
        } else {
            state.shortcuts.clone()
        };
        let mut non_navigation_plugins = vec![];
        let bars = tab
            .get_tiled_panes()
            .chain(tab.get_floating_panes())
            .filter_map(|(&pane, view)| {
                let plugin = view.plugin_control()?;
                // Only tab-bar and compact-bar can publish navigation layouts.
                // A missing layout alone cannot distinguish them from content.
                if let Some(Run::Plugin(run)) = view.invoked_with()
                    && !matches!(run, RunPluginOrAlias::Alias(alias) if alias.run_plugin.is_none())
                    && !view.is_builtin_tab_bar()
                    && !run.presentation().compact_bar
                {
                    non_navigation_plugins.push(pane);
                    return None;
                }
                if tab.pane_id_is_floating(&pane) {
                    return None;
                }
                let layout = plugin.bar_layout(client)?;
                // A bar dispatches session positions asynchronously. Equal text (or even
                // a recycled tab id) cannot establish that those positions are still valid.
                if layout.active != active
                    || layout
                        .group_order
                        .as_ref()
                        .is_some_and(|group| *group != order)
                    || layout.positions.len() != self.core.tabs.len()
                    || !self.core.tabs.values().all(|tab| {
                        layout
                            .positions
                            .get(tab.position().get())
                            .is_some_and(|(position, id)| {
                                *position == tab.position().get()
                                    && id == tab.agent_tab_incarnation()
                            })
                    })
                {
                    return None;
                }
                let mut layout = layout.clone();
                if dialog {
                    layout.hits.clear();
                }
                Some((pane, layout))
            })
            .collect();
        // A focused floating browser owns input but can still be captured.
        // Keep only validated bar geometry, with no actionable destinations.
        if dialog {
            let focused = tab.get_active_pane_id(client)?;
            if tab.overlay_holds_focus(client)
                || !tab.pane_id_is_floating(&focused)
                || tab.stands_in_for_a_pane(focused).is_some()
                || !non_navigation_plugins.contains(&focused)
            {
                return None;
            }
        }
        Some(NavigationFrame {
            snapshot: yinz_types::structured_render::Navigation {
                active,
                order,
                shortcuts: shortcuts.direct,
                redirects: Some(shortcuts.redirects),
                held_prefix: shortcuts.held_prefix,
                bars: vec![],
                quic_tooltip: false,
                non_navigation_plugins: vec![],
            },
            non_navigation_plugins,
            bars,
        })
    }

    fn set_native_geometry(&self, output: &mut Output, client: ClientId) {
        let Some(render) = self.core.native_render_clients.get(&client) else {
            return;
        };
        let Some(tab) = self
            .core
            .active_tab_ids
            .get(&client)
            .and_then(|tab| self.core.tabs.get(tab))
        else {
            return;
        };
        let (geometry, scroll) = tab.native_geometry_with_scroll(
            client,
            render.agreement.features & yinz_types::render_negotiation::PANE_ASSOCIATIONS != 0,
        );
        output.set_changeable_panes(
            client,
            scroll
                .iter()
                .map(|entry| entry.pane)
                .filter(|pane| !tab.pane_is_overlay(*pane))
                .collect(),
        );
        if render.agreement.features & yinz_types::render_negotiation::TALL_TABS != 0
            && tab.shows_tab_groups()
        {
            output.set_tab_groups_shown(client);
        }
        output.set_native_geometry(client, geometry, scroll);
    }

    /// Whether a native client has to be told something about its panes that has no row to make
    /// the output dirty: a pane grid's cursor or size, what a pane does with the mouse, or that tab
    /// groups came or went while no bar shows them.
    fn native_panes_differ(&self, output: &Output) -> bool {
        self.core
            .native_render_clients
            .iter()
            .any(|(client, state)| {
                output.pane_grids_differ(*client, state)
                    || self
                        .core
                        .active_tab_ids
                        .get(client)
                        .and_then(|tab| self.core.tabs.get(tab))
                        .is_some_and(|tab| {
                            output.pane_source_differs(*client, state, || {
                                tab.native_geometry_with_scroll(*client, false)
                            }) || output.tab_groups_differ(*client, state, tab.shows_tab_groups())
                        })
            })
    }

    /// Take the native clients that cannot have a frame of this pass out of it: those with a
    /// full window, and those that missed an earlier frame and need a repaint instead of a
    /// delta. Each remembers whether what it shows is now out of date. Their tab was composed
    /// for the viewers that keep up, so they do not hold those back.
    fn withhold_behind_clients(&mut self, output: &mut Output) -> HashSet<ClientId> {
        let behind: HashSet<_> = self
            .core
            .native_render_clients
            .iter()
            .filter(|(client, state)| {
                !self.core.watcher_clients.contains_key(client)
                    && (state.window_is_full() || state.skipped_frames().is_some())
            })
            .map(|(client, _)| *client)
            .collect();
        for &client in &behind {
            let mut changed = false;
            if !self.active_tab_is_deferred(client)
                && let Ok(tab) = self.get_active_tab(client)
            {
                output.set_kitty_visible_panes(client, tab.kitty_visible_pane_ids());
                self.set_native_geometry(output, client);
                let state = &self.core.native_render_clients[&client];
                changed = self.navigation_frame(client, state) != state.navigation
                    || self.unforwarded_osc7(client).is_some()
                    || self.owes_input_ack(client);
            }
            let size = self.core.client_sizes.get(&client).copied();
            let presentation = self.core.client_presentations.get(&client).map(|(_, p)| *p);
            if let Some(state) = self.core.native_render_clients.get_mut(&client) {
                output.withhold_client(client, state, size, presentation, changed);
            }
        }
        behind
    }

    /// Serialize and send what the output holds for these native clients.
    fn send_native_frames(
        &mut self,
        output: &mut Output,
        clients: &[ClientId],
        now: std::time::Instant,
    ) -> Result<()> {
        let grids: Vec<_> = clients
            .iter()
            .copied()
            .filter(|client| {
                self.core
                    .native_render_clients
                    .get(client)
                    .is_some_and(|state| {
                        state.agreement.features & yinz_types::render_negotiation::PANE_GRIDS != 0
                    })
            })
            .collect();
        for &client in &grids {
            // Another tab can repaint while this viewer's writer is backed up.
            // Keep the last sent snapshot until this viewer gets a frame.
            if output.has_native_frame(client) {
                let snapshot =
                    self.navigation_frame(client, &self.core.native_render_clients[&client]);
                if let Some(state) = self.core.native_render_clients.get_mut(&client) {
                    state.navigation = snapshot;
                }
            }
            let surfaces = self.grid_surfaces(client, now);
            if self
                .core
                .grid_surfaces
                .insert(client, surfaces)
                .is_some_and(|old| old != self.core.grid_surfaces[&client])
                && let Some(state) = self.core.native_render_clients.get_mut(&client)
            {
                state.revoke_grid();
            }
        }
        for client in clients {
            self.set_native_geometry(output, *client);
        }
        let presentations = self
            .core
            .client_presentations
            .iter()
            .map(|(client, (_, presentation))| (*client, *presentation))
            .collect();
        let frames = output.serialize_native(
            &mut self.core.native_render_clients,
            &self.core.client_sizes,
            &presentations,
        );
        for client in grids {
            if !self.core.native_render_clients[&client].grid_bound() {
                self.interrupt_grid_gesture(client);
            }
        }
        if !frames.is_empty() {
            self.core
                .bus
                .senders
                .send_to_server(ServerInstruction::RenderFrames(frames))
                .context("send native frames")?;
        }
        Ok(())
    }

    /// Repaint every client that missed frames and can take one again.
    fn recover_clients(&mut self, now: std::time::Instant) -> Result<()> {
        let mut clients: Vec<_> = self
            .core
            .native_render_clients
            .iter()
            .filter(|(client, state)| {
                client_can_recover(state) && !self.active_tab_is_deferred(**client)
            })
            .map(|(client, _)| *client)
            .collect();
        clients.sort_unstable();
        for client in clients {
            self.recover_client(client, now)
                .with_context(|| format!("repaint client {client} after withheld frames"))?;
        }
        Ok(())
    }

    /// Send one client a frame that brings it to everything its tab and overlays show now.
    /// Nobody else is sent anything, and what they have and are owed does not change.
    ///
    /// An ordinary pass has already brought layout and overlays up to date and rung the bells;
    /// this one repeats none of that.
    fn recover_client(&mut self, client: ClientId, now: std::time::Instant) -> Result<()> {
        let Some(skipped) = self
            .core
            .native_render_clients
            .get(&client)
            .and_then(NativeRenderState::skipped_frames)
        else {
            return Ok(());
        };
        let Some(tab_id) = self.core.active_tab_ids.get(&client).copied() else {
            return Ok(());
        };
        let mut output = self.empty_output();
        // Every client's inputs, not only this one's: composing a tab sizes the pane grids of
        // all its viewers from them.
        output.set_pane_grid_inputs(self.pane_grid_inputs(), true);
        let overlay_surfaces = self.set_overlay_geometry(&mut output, now);
        // Watchers are drawn what an ordinary pass changes for the client they follow. A frame's
        // colour can also change between passes, and here only the client is drawn that.
        let has_watchers =
            self.core.followed_client_id == Some(client) && !self.core.watcher_clients.is_empty();
        let needs_render = match self.core.tabs.get_mut(&tab_id) {
            // A tab that is still loading is painted when it is ready, like for everybody else.
            Some(tab) if tab.should_retain_tab() || !tab.is_pending() => {
                let before = has_watchers.then(|| tab.drawn_chrome(client));
                let needs_render = tab.recover_client(&mut output, client, skipped.cleared)?;
                if let Some(before) = before {
                    let replay = &mut self.core.watcher_chrome_replay;
                    tab.replay_changed_chrome(client, &before, replay);
                }
                needs_render
            },
            _ => return Ok(()),
        };
        for resized in output.take_resized_pane_grids() {
            self.interrupt_grid_gesture(resized);
        }
        if let Some((_, viewport)) = overlay_surfaces.iter().find(|(id, _)| *id == client) {
            self.render_passive_overlays(&mut output, *viewport, client, now)?;
        }
        if let Some(tab) = self.core.tabs.get_mut(&tab_id) {
            tab.recover_client_cursor(&mut output, client);
        }
        let palette_client = self.palette.palette_owns_input(client).then_some(client);
        let permission_modal = self.permission_modal_frame(client);
        self.render_input_overlays(
            &mut output,
            palette_client.as_slice(),
            permission_modal.into_iter().collect(),
            now,
        )?;
        self.core.last_forwarded_osc7.remove(&client);
        self.forward_osc7(&mut output, client);
        self.send_native_frames(&mut output, &[client], now)?;
        if needs_render {
            self.render()
                .context("render panes whose synchronized output lapsed")?;
        }
        Ok(())
    }

    /// Serialize and account only for frames that contain the followed client's stream.
    pub(super) fn render_watcher_output(
        &mut self,
        watcher_output: &Output,
        followed_client_id: ClientId,
    ) -> Result<()> {
        let err_context = "failed to render watcher output";
        let mut watcher_render_output: HashMap<ClientId, String> = HashMap::new();

        // Whether each watcher's copy hid the cursor because it fell outside that
        // watcher's size. Collected rather than applied in place, because the loop
        // borrows `watcher_clients` to read the sizes.
        let mut cursor_was_cropped_for_watcher: Vec<(ClientId, bool)> = vec![];

        // For each watcher, clone the output and serialize with size constraints
        for (watcher_id, watcher_state) in &self.core.watcher_clients {
            let mut watcher_specific_output = watcher_output.clone();

            // Serialize this watcher's output cropped to its viewport
            let mut serialized_output = watcher_specific_output
                .serialize_for_watcher(Some(watcher_state.size()), Some(*watcher_id))
                .context(err_context)?;

            // Get the output for the followed client and map it to this watcher
            if let Some(followed_output) = serialized_output.remove(&followed_client_id) {
                cursor_was_cropped_for_watcher.push((
                    *watcher_id,
                    watcher_specific_output
                        .cursor_is_cropped_for(followed_client_id, watcher_state.size()),
                ));
                let presentation = crate::output::Presentation {
                    terminal: watcher_state.size(),
                    content: self
                        .watched_tab_id()
                        .and_then(|tab_id| self.core.tabs.get(&tab_id))
                        .map(|tab| tab.size())
                        .unwrap_or(watcher_state.size()),
                    background: self.core.style.pane_surround(),
                };
                watcher_render_output.insert(*watcher_id, presentation.present(followed_output));
            }
        }

        // Send to server for delivery to watcher clients
        if !watcher_render_output.is_empty() {
            let repainted = watcher_render_output.keys().copied().collect();
            self.core
                .bus
                .senders
                .send_to_server(ServerInstruction::Render(Some(watcher_render_output)))
                .context(err_context)?;
            self.complete_client_repaints(repainted)?;
        }

        // What each watcher's delivered frame did to its cursor, for the next frame's cursor pass
        // to correct the tab's memo with when the cursor comes back into range.
        for (watcher_id, cursor_was_cropped) in cursor_was_cropped_for_watcher {
            if let Some(watcher_state) = self.core.watcher_clients.get_mut(&watcher_id) {
                watcher_state.clear_force_render();
                watcher_state.set_cursor_was_cropped(cursor_was_cropped);
            }
        }
        Ok(())
    }
}
