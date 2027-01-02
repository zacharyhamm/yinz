use yinz_panes::layout_applier::LayoutPane;
use yinz_runtime::errors::prelude::*;
use yinz_types::internal_ids::TabId;

use super::{BreakPanesToTabOutcome, Screen};
use crate::background_jobs::BackgroundJob;
use crate::panes::{NewPaneFocus, OverlayCarry, PaneId};
use crate::plugins::PluginInstruction;
use crate::pty::PtyInstruction;
use crate::tab::{AcceptedPane, ExtractedPanePlacement, Pane};
use crate::ClientId;
use yinz_bus::route::NotificationEnd;
use yinz_types::data::Event;
use yinz_types::geometry::Direction;
use yinz_types::input::layout::Layout;
use yinz_types::pane_size::PaneGeom;
use {yinz_types::input::command::RunCommand, yinz_types::input::command::TerminalAction};

/// Why a pane stayed in its tab.
const NO_ROOM: &str = "that tab has no room for the pane";

/// A pane taken out of its tab on the way to another: where it sat, the pane itself, and the
/// respawn it had pending, carried along so the move loses nothing.
type ExtractedPane = (
    ExtractedPanePlacement,
    Box<dyn Pane>,
    Option<(RunCommand, bool)>,
);

/// An `ExtractedPane` that remembers the tab it came from, so a destination that refuses it
/// can hand it back.
pub(super) type ExtractedPaneWithSource = (
    TabId,
    ExtractedPanePlacement,
    Box<dyn Pane>,
    Option<(RunCommand, bool)>,
);

impl Screen {
    /// Probe with the pane that extraction will carry, including when the request names
    /// a hidden pane-tab child. A refused transfer can then keep its exact source slot.
    pub(super) fn destination_has_room_for_pane(
        &mut self,
        source: TabId,
        requested: PaneId,
        destination: TabId,
        placement: &ExtractedPanePlacement,
    ) -> bool {
        let Some(pane) = self
            .core
            .tabs
            .get(&source)
            .and_then(|tab| tab.get_pane_with_id(tab.pane_owner_for_extraction(requested)))
        else {
            return false;
        };
        let (incoming, is_ui) = (LayoutPane::incoming(pane), crate::panes::is_ui_pane(pane));
        self.core
            .tabs
            .get_mut(&destination)
            .is_some_and(|tab| tab.has_room_for_extracted_pane(placement, &incoming, is_ui))
    }

    /// Take `pane_id` out of `source` on its way to another tab, with what it needs to be put
    /// back if the destination refuses it. A pane that it was standing in for gets the slot back,
    /// as with [`crate::tab::Tab::extract_pane_leaving_tab`].
    pub(super) fn extract_pane_for_transfer(
        &mut self,
        source: TabId,
        pane_id: PaneId,
    ) -> Option<ExtractedPaneWithSource> {
        let tab = self.core.tabs.get_mut(&source)?;
        let original = tab.placement_for_extraction(pane_id);
        let respawn = tab.take_pending_respawn(pane_id);
        match tab.extract_pane_leaving_tab(pane_id) {
            Some(pane) => Some((source, original, pane, respawn)),
            _ => {
                if let Some(entry) = respawn {
                    tab.restore_pending_respawn(pane_id, entry);
                }
                None
            },
        }
    }

    pub(super) fn accept_transferred_panes(
        &mut self,
        extracted: Vec<(ExtractedPaneWithSource, ExtractedPanePlacement)>,
        tab_id: TabId,
    ) -> BreakPanesToTabOutcome {
        let mut outcome = BreakPanesToTabOutcome::default();
        let mut refused: Vec<ExtractedPaneWithSource> = vec![];
        match self.get_tab_by_id_mut(tab_id) {
            Some(destination) => {
                for ((source_tab_id, original, pane, carried_respawn), placement) in extracted {
                    let pane_id = pane.pid();
                    match destination.accept_extracted_pane(pane, placement) {
                        AcceptedPane::Accepted => {
                            outcome.moved.push(pane_id);
                            if let Some(entry) = carried_respawn {
                                destination.restore_pending_respawn(pane_id, entry);
                            }
                        },
                        AcceptedPane::NoRoom(pane) => {
                            refused.push((source_tab_id, original, pane, carried_respawn))
                        },
                        AcceptedPane::LostInAdd => outcome.closed.push(pane_id),
                    }
                }
            },
            // Every extracted pane needs a home even if its destination disappeared.
            None => {
                log::error!("Tab {tab_id} vanished mid-move");
                refused = extracted.into_iter().map(|(pane, _)| pane).collect();
            },
        }

        // put back anything the destination would not take - as what it was, so a refusal does
        // not quietly demote a modal in the tab it never left
        for (source_tab_id, placement, pane, carried_respawn) in refused {
            let pane_id = pane.pid();
            let put_back = match self.get_tab_by_id_mut(source_tab_id) {
                Some(source) => source.accept_extracted_pane(pane, placement),
                None => AcceptedPane::NoRoom(pane),
            };
            match put_back {
                AcceptedPane::Accepted => {
                    log::error!(
                        "Tab {tab_id} had no room for pane {pane_id:?}; returned it to tab {source_tab_id}"
                    );
                    outcome.returned_to_source.push(pane_id);
                    if let Some(entry) = carried_respawn
                        && let Some(source) = self.get_tab_by_id_mut(source_tab_id)
                    {
                        source.restore_pending_respawn(pane_id, entry);
                    }
                },
                AcceptedPane::NoRoom(..) | AcceptedPane::LostInAdd => {
                    // Last resort: the pane fits nowhere. Dropping the box here is only
                    // safe because `close_homeless_pane` below tears the pane down
                    // first - the same order `close_tab_by_id` uses for the panes of a
                    // tab it removes. Dropping it *without* that is the bug this
                    // function exists to fix. A pending respawn is dropped along with it,
                    // matching `Tab::close_pane`'s own cleanup for a pane that closes
                    // outright.
                    log::error!(
                        "Pane {pane_id:?} fits in neither tab {tab_id} nor tab {source_tab_id}; closing it"
                    );
                    outcome.closed.push(pane_id);
                },
            }
        }
        for pane_id in outcome.closed.clone() {
            self.close_homeless_pane(pane_id);
        }

        outcome
    }

    /// `completion` is answered once the client is in the new tab.
    pub fn break_pane(
        &mut self,
        default_shell: Option<TerminalAction>,
        default_layout: Box<Layout>,
        client_id: ClientId,
        completion: Option<NotificationEnd>,
    ) -> Result<()> {
        let err_context = || "failed break pane out of tab".to_string();
        let active_tab = self.get_active_tab_mut(client_id)?;
        let Some(active_pane_id) = active_tab.get_active_pane_id(client_id) else {
            return Ok(());
        };
        if active_tab.pane_is_overlay(active_pane_id) {
            let tab_id = self.move_panes_to_new_tab(
                vec![active_pane_id],
                default_shell,
                true,
                None,
                client_id,
                completion,
            )?;
            if let Some(tab) = self.core.tabs.get_mut(&tab_id) {
                tab.focus_pane_with_id(active_pane_id, false, false, client_id)?;
            }
            return Ok(());
        }
        // read before the extraction, which forgets that this was an overlay
        let placement = active_tab.placement_for_extraction(active_pane_id);
        let source_tab_id = active_tab.id();
        // The new tab first: creating it can fail, and a `?` once the pane is out of its tab
        // would drop the box, destroying the pane and orphaning its process.
        let tab_index = self.get_new_tab_id();
        let swap_layouts = (
            default_layout.swap_tiled_layouts.clone(),
            default_layout.swap_floating_layouts.clone(),
        );
        self.new_tab(tab_index, swap_layouts, None, Some(client_id))?;
        let source = self
            .core
            .tabs
            .get_mut(&source_tab_id)
            .with_context(err_context)?;
        let carried_respawn = source.take_pending_respawn(active_pane_id);
        let Some(active_pane) = source.extract_pane_leaving_tab(active_pane_id) else {
            if let Some(entry) = carried_respawn {
                source.restore_pending_respawn(active_pane_id, entry);
            }
            // nothing left the source, so the tab made for it has nothing to hold
            self.close_tab_by_id(tab_index).non_fatal();
            return Err(anyhow!(
                "pane {active_pane_id:?} could not be taken out of its tab"
            ))
            .with_context(err_context);
        };
        let active_pane_run_instruction = active_pane
            .tooltip_owner()
            .is_none()
            .then(|| active_pane.invoked_with().clone());
        let Some(tab) = self.core.tabs.get_mut(&tab_index) else {
            // unreachable - the tab was created above - but the pane must still go somewhere
            self.return_extracted_pane((
                source_tab_id,
                placement.clone(),
                active_pane,
                carried_respawn,
            ));
            return Err(anyhow!(
                "new tab {tab_index} vanished before the pane reached it"
            ))
            .with_context(err_context);
        };
        let (mut tiled_panes_layout, floating_panes_layout) = default_layout.new_tab();
        let without_relayout = true;
        match placement {
            ExtractedPanePlacement::Overlay(overlay_placement, carry) => {
                // no geom: an overlay's geometry is resolved from its coordinates against the
                // new tab's surface, which is exactly what carrying the placement is for.
                //
                // The run instruction is deliberately *not* ignored here: an overlay does not
                // tile, so ignoring it would leave the new tab with nothing underneath the
                // overlay at all.
                tab.add_overlay_pane(
                    active_pane,
                    active_pane_id,
                    overlay_placement,
                    // this breaks out the *active* pane, and `hide_pane` moves clients off
                    // what it hides - so the pane reaching here cannot be a hidden one
                    OverlayCarry {
                        hidden: false,
                        ..carry
                    },
                    true,
                    Some(client_id),
                )
                // the tab holds the pane by now; the respawn and the layout below must follow
                .non_fatal();
            },
            _ => {
                tab.add_tiled_pane(
                    active_pane,
                    active_pane_id,
                    without_relayout,
                    NewPaneFocus::Client(client_id),
                )
                .non_fatal();
                if let Some(run) = active_pane_run_instruction {
                    tiled_panes_layout.ignore_run_instruction(run);
                }
            },
        }
        if let Some(entry) = carried_respawn
            && let Some(tab) = self.core.tabs.get_mut(&tab_index)
        {
            tab.restore_pending_respawn(active_pane_id, entry);
        }
        let should_change_focus_to_new_tab = true;
        self.core
            .bus
            .senders
            .send_to_plugin(PluginInstruction::NewTab(
                None,
                default_shell,
                Some(tiled_panes_layout),
                (!floating_panes_layout.is_empty()).then_some(floating_panes_layout),
                tab_index,
                None,  // initial_panes
                false, // block_on_first_terminal
                should_change_focus_to_new_tab,
                client_id,
                Some(self.layout_completion(tab_index, completion)?),
            ))?;
        Ok(())
    }
    pub fn break_multiple_panes_to_new_tab(
        &mut self,
        pane_ids: Vec<PaneId>,
        default_shell: Option<TerminalAction>,
        should_change_focus_to_new_tab: bool,
        new_tab_name: Option<String>,
        client_id: ClientId,
    ) -> Result<TabId> {
        self.move_panes_to_new_tab(
            pane_ids,
            default_shell,
            should_change_focus_to_new_tab,
            new_tab_name,
            client_id,
            None,
        )
    }
    fn move_panes_to_new_tab(
        &mut self,
        pane_ids: Vec<PaneId>,
        default_shell: Option<TerminalAction>,
        should_change_focus_to_new_tab: bool,
        new_tab_name: Option<String>,
        client_id: ClientId,
        completion: Option<NotificationEnd>,
    ) -> Result<TabId> {
        let err_context = || "failed break multiple panes to a new tab".to_string();

        // The new tab first: creating it can fail, and a `?` once panes are out of their tabs
        // would drop them, orphaning their processes.
        let (mut tiled_panes_layout, floating_panes_layout) = self.core.default_layout.new_tab();
        let tab_index = self.get_new_tab_id();
        let swap_layouts = (
            self.core.default_layout.swap_tiled_layouts.clone(),
            self.core.default_layout.swap_floating_layouts.clone(),
        );
        if should_change_focus_to_new_tab {
            self.new_tab(tab_index, swap_layouts, None, Some(client_id))?;
        } else {
            self.new_tab(tab_index, swap_layouts, None, None)?;
            self.assign_tab_group(tab_index, Some(client_id));
        }

        let mut containers = vec![];
        let all_tabs = self.get_tabs_mut();
        let mut extracted_panes: Vec<ExtractedPane> = vec![];
        for pane_id in pane_ids {
            for tab in all_tabs.values_mut() {
                if !tab.has_pane_with_pid(&pane_id) {
                    continue;
                }
                if let Some(container) = tab.take_overlay_container(pane_id) {
                    containers.push(container);
                    break;
                }
                let placement = tab.placement_for_extraction(pane_id);
                let carried_respawn = tab.take_pending_respawn(pane_id);
                // here we pass None instead of the client_id we have because we do not need to
                // necessarily trigger a relayout for this tab
                match tab.extract_pane_leaving_tab(pane_id) {
                    Some(pane) => {
                        extracted_panes.push((placement, pane, carried_respawn));
                        break;
                    },
                    _ => {
                        if let Some(entry) = carried_respawn {
                            tab.restore_pending_respawn(pane_id, entry);
                        }
                    },
                }
            }
        }

        let Some(tab) = self.core.tabs.get_mut(&tab_index) else {
            // unreachable - the tab was created above - but what was extracted must still be
            // torn down properly rather than dropped
            let homeless: Vec<PaneId> = extracted_panes
                .iter()
                .map(|(_, pane, _)| pane.pid())
                .chain(containers.iter().flat_map(|container| container.pane_ids()))
                .collect();
            for pane_id in homeless {
                self.close_homeless_pane(pane_id);
            }
            return Err(anyhow!(
                "new tab {tab_index} vanished before its panes reached it"
            ))
            .with_context(err_context);
        };
        if let Some(new_tab_name) = new_tab_name {
            tab.set_name(new_tab_name.clone());
        }
        let tab_size = tab.size();
        for container in containers {
            tab.accept_overlay_container(container);
        }
        for (placement, mut pane, carried_respawn) in extracted_panes {
            let run_instruction = pane
                .tooltip_owner()
                .is_none()
                .then(|| pane.invoked_with().clone());
            let pane_id = pane.pid();
            let without_relayout = true;

            if let ExtractedPanePlacement::Overlay(overlay_placement, carry) = placement {
                // no geom: an overlay's geometry is resolved from its coordinates against the
                // new tab's surface, which is exactly what carrying the placement is for. Not
                // focused, for the same reason the tiled arm below is not.
                //
                // `non_fatal` rather than `?` here and below: the tab holds the pane by the time
                // either add can fail, and a `?` would drop the panes still waiting their turn.
                tab.add_overlay_pane(pane, pane_id, overlay_placement, carry, false, None)
                    .non_fatal();
            } else {
                let new_geom = PaneGeom::from(&tab_size);
                pane.set_geom(new_geom);

                // no client, because we do not want this pane to be necessarily focused
                tab.add_tiled_pane(pane, pane_id, without_relayout, NewPaneFocus::Shown)
                    .non_fatal();
            }
            if let Some(entry) = carried_respawn {
                tab.restore_pending_respawn(pane_id, entry);
            }
            if let Some(run) = run_instruction {
                tiled_panes_layout.ignore_run_instruction(run);
            }
        }
        self.core
            .bus
            .senders
            .send_to_plugin(PluginInstruction::NewTab(
                None,
                default_shell,
                Some(tiled_panes_layout),
                (!floating_panes_layout.is_empty()).then_some(floating_panes_layout),
                tab_index,
                None,  // initial_panes
                false, // block_on_first_terminal
                should_change_focus_to_new_tab,
                client_id,
                Some(self.layout_completion(tab_index, completion)?),
            ))?;
        Ok(tab_index)
    }
    /// Move the focused pane to the tab beside this one. Returns why it stayed, if it did.
    pub fn break_pane_to_new_tab(
        &mut self,
        direction: Direction,
        client_id: ClientId,
    ) -> Result<Option<&'static str>> {
        let err_context = || "failed break pane out of tab".to_string();
        let active_tab = self.get_active_tab(client_id).with_context(err_context)?;
        // The source can be empty while a last-pane breakout waits for its layout.
        if active_tab.get_active_pane_id(client_id).is_none() {
            return Ok(Some("no pane has focus"));
        }
        let mut refusal = None;
        if self.navigation_tabs(active_tab.id()).len() > 1 {
            let tab = self.get_active_tab(client_id)?;
            let destination_position = self
                .adjacent_group_tab(
                    tab.id(),
                    matches!(direction, Direction::Right | Direction::Down),
                )
                .context("no adjacent tab in group")?;
            let active_tab = self.get_active_tab_mut(client_id)?;
            let active = active_tab
                .get_active_pane_id(client_id)
                .context("no active pane")?;
            if active_tab.pane_is_overlay(active) {
                self.switch_active_tab(destination_position, None, true, client_id)?;
                let destination = self.get_active_tab_mut(client_id)?.id();
                let outcome = self.break_multiple_panes_to_tab_with_id(
                    vec![active],
                    destination,
                    false,
                    client_id,
                )?;
                self.get_active_tab_mut(client_id)?
                    .focus_pane_with_id(active, false, false, client_id)?;
                return Ok((!outcome.moved.contains(&active)).then_some(NO_ROOM));
            }
            // Everything that can fail is settled before the pane leaves its tab. From the
            // extraction on, a `?` would drop the box: the pane would vanish from both tabs
            // with no `PaneClosed` and no `PtyInstruction::ClosePane`, leaving its process
            // running with nothing attached.
            let source_tab_id = active_tab.id();
            // read before the extraction, which forgets where the pane sat
            let destination_placement = match active_tab.placement_for_extraction(active) {
                // the destination picks the spot, as it does for a floating pane opened there
                ExtractedPanePlacement::Floating => {
                    ExtractedPanePlacement::FloatingDefault { min_height: 0 }
                },
                placement => placement,
            };
            let destination_tab_id = self
                .get_tab_id_at_position(destination_position)
                .context("no tab at the adjacent position")?;
            // Asked before extracting, so a refusal leaves the pane exactly where it was.
            // The put-back in `accept_transferred_panes` remains as the safety net, but it
            // cannot restore the pane's old slot in the source's tiled layout.
            if !self.destination_has_room_for_pane(
                source_tab_id,
                active,
                destination_tab_id,
                &destination_placement,
            ) {
                log::warn!(
                    "Tab {destination_tab_id} has no room for pane {active:?}; leaving it in tab {source_tab_id}"
                );
                self.report_no_room_for_moved_pane(active);
                self.render()?;
                return Ok(Some(NO_ROOM));
            }
            let Some(extracted) = self.extract_pane_for_transfer(source_tab_id, active) else {
                return Err(anyhow!("pane {active:?} could not be taken out of its tab"))
                    .with_context(err_context);
            };
            let pane_id = extracted.2.pid();
            let outcome = self.accept_transferred_panes(
                vec![(extracted, destination_placement)],
                destination_tab_id,
            );
            if outcome.moved.contains(&pane_id) {
                // Moving an existing pane supplies content itself; do not recover parked work.
                self.switch_active_tab(destination_position, None, true, client_id)?;
                // Focusing also raises or lowers the floating layer to match the pane.
                self.get_active_tab_mut(client_id)?
                    .focus_pane_with_id(pane_id, false, false, client_id)?;
            } else {
                refusal = Some(NO_ROOM);
                if outcome.returned_to_source.contains(&pane_id) {
                    self.report_no_room_for_moved_pane(pane_id);
                }
            }

            self.refresh_agent_worktrees();
            self.sync_nested_guest_fullscreen_state();
            self.log_and_report_session_state()?;
        } else {
            let active_pane_id = {
                let active_tab = self.get_active_tab_mut(client_id)?;
                active_tab
                    .get_active_pane_id(client_id)
                    .with_context(err_context)?
            };
            self.core
                .bus
                .senders
                .send_to_background_jobs(BackgroundJob::DisplayPaneError(
                    None,
                    vec![active_pane_id],
                    "No other tabs to add pane to!".into(),
                ))
                .with_context(err_context)?;
            refusal = Some("there is no other tab");
        }
        self.render()?;
        Ok(refusal)
    }
    /// Put a pane extracted for a move back into the tab it came from, or close it properly if
    /// even that tab refuses it. Never drops it.
    pub(super) fn return_extracted_pane(&mut self, extracted: ExtractedPaneWithSource) {
        let (source, placement) = (extracted.0, extracted.1.clone());
        self.accept_transferred_panes(vec![(extracted, placement)], source);
    }
    /// Tell the user a pane they asked to move stayed where it was. Cosmetic, so a failure to
    /// send it is logged rather than failing the move that has already been settled.
    fn report_no_room_for_moved_pane(&self, pane_id: PaneId) {
        self.core
            .bus
            .senders
            .send_to_background_jobs(BackgroundJob::DisplayPaneError(
                None,
                vec![pane_id],
                "No room for this pane in that tab!".into(),
            ))
            .context("failed to report a refused pane move")
            .non_fatal();
    }
    /// Tear down a pane that belongs to no tab.
    ///
    /// Reached from [`Screen::break_multiple_panes_to_tab_with_id`], when a pane
    /// extracted for a move fits in neither the destination nor the tab it came from,
    /// and from [`Screen::move_overlay_panes_from_closed_tab`], for an overlay the tab
    /// it was re-homed into would not take. The alternative is dropping the
    /// `Box<dyn Pane>`, which destroys the pane while leaving its child process running
    /// with nothing attached to it - the failure mode this whole path exists to prevent.
    /// Mirrors the teardown `close_tab_by_id` does for the panes of a tab it removes.
    pub(super) fn close_homeless_pane(&mut self, pane_id: PaneId) {
        self.cleanup_closed_pane(pane_id);
        let _ = self
            .core
            .bus
            .senders
            .send_to_plugin(PluginInstruction::Update(vec![(
                None,
                None,
                Event::PaneClosed(pane_id),
            )]));
        self.notify_pane_closed_to_subscribers(pane_id);
        // not checking the result: this may be happening while the app is closing, at
        // which point the pty thread is already gone
        let _ = self
            .core
            .bus
            .senders
            .send_to_pty(PtyInstruction::ClosePane(pane_id, None));
    }
    /// Move the overlay container holding `pane_id` into `destination`, as the overlay it is,
    /// and return every pane that went with it. `None` when the pane is not an overlay in
    /// another tab. The destination is checked first: a container taken with nowhere to put it
    /// would be dropped, panes and all.
    pub(super) fn move_overlay_container(
        &mut self,
        pane_id: PaneId,
        destination: TabId,
    ) -> Option<Vec<PaneId>> {
        let source = self.tab_containing_overlay(pane_id)?.id();
        if source == destination || !self.core.tabs.contains_key(&destination) {
            return None;
        }
        let container = self
            .core
            .tabs
            .get_mut(&source)?
            .take_overlay_container(pane_id)?;
        let members = container.pane_ids().collect();
        // Present: checked above, and nothing since has removed a tab.
        self.core
            .tabs
            .get_mut(&destination)?
            .accept_overlay_container(container);
        Some(members)
    }
    /// Move `pane_ids` into the tab with the given **stable id**.
    ///
    /// `tab_id` is an ID - the `Screen::tabs` BTreeMap key - and never a display
    /// position. Callers holding a position must convert first with
    /// [`Screen::get_tab_id_at_position`]; see the `BreakPanesToTab` `Position` handler,
    /// and the `CloseTab` `Position` handler for the same pattern. The module header documents the
    /// id/position/index convention.
    ///
    /// The ordering here is load-bearing. The destination is confirmed to exist
    /// *before* anything is extracted, and any pane the destination refuses is put back
    /// in the tab it came from. Dropping a `Box<dyn Pane>` destroys the pane with no
    /// `PaneClosed` event, no `PtyInstruction::ClosePane` and no orphan registration:
    /// the pane ceases to exist while its child process leaks. So **no `?` and no early
    /// return may appear between the first `extract_pane` and the last re-home**.
    pub fn break_multiple_panes_to_tab_with_id(
        &mut self,
        pane_ids: Vec<PaneId>,
        tab_id: TabId,
        should_change_focus_to_target_tab: bool,
        client_id: ClientId,
    ) -> Result<BreakPanesToTabOutcome> {
        let err_context = || format!("failed to move panes to tab with id {tab_id}");
        let mut outcome = BreakPanesToTabOutcome::default();

        // the destination first: if it does not exist, nothing is touched
        let Some(destination) = self.get_tab_by_id(tab_id) else {
            log::error!("Cannot find tab with id: {tab_id}");
            return Ok(outcome);
        };
        outcome.destination_tab_id = Some(tab_id);

        // panes already in the destination are left exactly where they are
        let mut to_extract = Vec::with_capacity(pane_ids.len());
        for pane_id in pane_ids {
            if destination.has_pane_with_pid(&pane_id) {
                outcome.already_in_destination.push(pane_id);
            } else {
                to_extract.push(pane_id);
            }
        }

        let mut moved_members = std::collections::HashSet::new();
        for pane_id in &to_extract {
            if moved_members.contains(pane_id) {
                continue;
            }
            if let Some(members) = self.move_overlay_container(*pane_id, tab_id) {
                moved_members.extend(members);
            }
        }
        outcome.moved.extend(moved_members.iter().copied());
        to_extract.retain(|id| !moved_members.contains(id));

        // Finish each move before probing the next pane against the remaining capacity.
        for pane_id in to_extract {
            let source = self
                .core
                .tabs
                .values()
                .find(|tab| tab.id() != tab_id && tab.has_pane_with_pid(&pane_id));
            let Some(source) = source else {
                outcome.not_found.push(pane_id);
                continue;
            };
            let destination_placement = source.placement_for_extraction(pane_id);
            let source = source.id();
            if !self.destination_has_room_for_pane(source, pane_id, tab_id, &destination_placement)
            {
                outcome.returned_to_source.push(pane_id);
                continue;
            }
            if let Some(pane) = self.extract_pane_for_transfer(source, pane_id) {
                let transferred =
                    self.accept_transferred_panes(vec![(pane, destination_placement)], tab_id);
                outcome.moved.extend(transferred.moved);
                outcome
                    .returned_to_source
                    .extend(transferred.returned_to_source);
                outcome.closed.extend(transferred.closed);
            } else {
                outcome.not_found.push(pane_id);
            }
        }

        for &id in &outcome.moved {
            if let PaneId::Plugin(pid) = id
                && let Some(owner) = self.core.tabs[&tab_id]
                    .get_pane_with_id(id)
                    .and_then(|p| p.tooltip_owner())
                && self.core.active_tab_ids.get(&owner) == Some(&tab_id)
                && let Some(mode) = self.core.mode_info.get(&owner)
            {
                self.core
                    .bus
                    .senders
                    .send_to_plugin(PluginInstruction::Update(vec![(
                        Some(pid),
                        Some(owner),
                        Event::ModeUpdate(mode.clone()),
                    )]))
                    .context("refresh moved compact tooltip")?;
            }
        }
        // focus last, so the destination renders with the panes already in it
        if should_change_focus_to_target_tab
            && (!outcome.moved.is_empty() || outcome.returned_to_source.is_empty())
            && let Some(position) = self.get_tab_position_by_id(tab_id)
        {
            self.switch_active_tab(position, None, true, client_id)
                .with_context(err_context)?;
        }
        self.refresh_agent_worktrees();
        self.sync_nested_guest_fullscreen_state();
        self.log_and_report_session_state()?;
        Ok(outcome)
    }
}
