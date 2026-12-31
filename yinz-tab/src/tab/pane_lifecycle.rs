//! Closing, extracting, suppressing, and restoring owned panes.

use super::layout::PreparedTiledSwap;
use super::overlay_placement_for;
use super::run_awaits_placement;
use super::run_requests_overlay;
use super::AcceptedPane;
use super::BufferedTabInstruction;
use super::ExtractedPanePlacement;
use super::StackListRemoval;
use super::StandIn;
use super::SuppressedPane;
use super::SuppressedPanes;
use super::Tab;
use crate::panes::NewPaneFocus;
use crate::panes::OverlayCarry;
use crate::panes::PaneId;
use crate::plugins::PluginInstruction;
use crate::pty::PtyInstruction;
use crate::route::NotificationEnd;
use crate::screen::ScreenInstruction;
use crate::ClientId;
use std::time::Instant;
use yinz_panes::layout_applier::LayoutPane;
use yinz_panes::pane::Pane;
use yinz_panes::resize_pty;
use yinz_runtime::errors::prelude::*;
use yinz_types::agent::launch::LaunchReason;
use yinz_types::data::Event;
use yinz_types::data::OverlayPlacement;
use yinz_types::geometry::FloatingPaneCoordinates;
use yinz_types::geometry::PercentOrFixed;
use yinz_types::geometry::SplitDirection;
use yinz_types::input::command::RunCommand;
use yinz_types::input::layout::Run;
use yinz_types::internal_ids::TerminalId;
use yinz_types::pane_size::Offset;
use yinz_types::pane_size::PaneGeom;
use yinz_types::pane_tabs::PaneTabInfo;

enum TiledPlacement {
    Reserved,
    Swap(PreparedTiledSwap),
    Split(PaneId, SplitDirection),
    Grid { auto_layout: bool },
}

impl Tab {
    pub fn close_pane(
        &mut self,
        id: PaneId,
        ignore_suppressed_panes: bool,
        exit_status: Option<i32>,
    ) {
        self.close_pane_inner(id, ignore_suppressed_panes, exit_status);
        self.revalidate_worker_stacks();
        // `ignore_suppressed_panes` marks a same-tab move: the pane comes back and keeps its
        // queued output. Otherwise a closed pane's leftovers would block migration.
        if !ignore_suppressed_panes {
            self.forget_departed_pane(id);
        }
    }
    fn close_pane_inner(
        &mut self,
        id: PaneId,
        ignore_suppressed_panes: bool,
        exit_status: Option<i32>,
    ) {
        if !ignore_suppressed_panes && let Some(tabs_id) = self.pane_tabs_of(id) {
            if matches!(id, PaneId::Terminal(_)) {
                if let Some(command) = self.pane_run_command(id) {
                    self.hold_pane(id, exit_status, false, command);
                }
                return;
            }
            if let Some(index) = self.pane_tabs[&tabs_id]
                .info
                .tabs
                .iter()
                .position(|slot| slot.pane_id() == Some(id))
            {
                self.close_pane_tab_child(tabs_id, index).non_fatal();
                return;
            }
        }
        let id_stands_in_for_a_pane = self.stands_in_for_a_pane(id).is_some();
        if self.multipane_info(id).is_some() && !id_stands_in_for_a_pane {
            if let Some(command) = self.pane_run_command(id) {
                self.hold_pane(id, exit_status, false, command);
            }
            return;
        }
        self.pending_command_respawns.remove(&id);
        if !ignore_suppressed_panes
            && !id_stands_in_for_a_pane
            && let Some(list) = self.stack_list_id_of_member(&id)
        {
            let members_before = self.stack_lists[&list].members.len();
            let counts_as_slot = self
                .tiled_panes
                .panes_contain(&self.stack_lists[&list].visible)
                && !self.worker_slot_survives_removal(id);
            if self.close_stack_list_member(id, exit_status) {
                self.announce_pane_closed(id);
                let shrank = self
                    .stack_lists
                    .get(&list)
                    .is_none_or(|list| list.members.len() < members_before);
                self.relayout_after_slot_removal(counts_as_slot && shrank);
                self.repair_focus_after_pane_removal();
                return;
            }
        }
        // we need to ignore suppressed panes when we toggle a pane to be floating/embedded(tiled)
        // this is because in that case, while we do use this logic, we're not actually closing the
        // pane, we're moving it
        if !ignore_suppressed_panes && id_stands_in_for_a_pane {
            match self.replace_pane_with_suppressed_pane(id) {
                // The stand-in has left the layout even though the tab did not shrink, so it is
                // as closed as any other pane and the same things have to hear about it.
                // `close_pane_and_replace_with_other_pane` has always said so for its own swap.
                Ok(Some(_pane)) => {
                    self.announce_pane_closed(id);
                    self.repair_focus_after_pane_removal();
                },
                Ok(None) => {},
                Err(e) => {
                    Err::<(), _>(e)
                        .with_context(|| format!("failed to close pane {:?}", id))
                        .non_fatal();
                },
            }
            return;
        }
        // A suppressed intermediate owns no layout slot. Its predecessors inherit the
        // complete surviving restoration link, or stay parked if it had no successor.
        if !ignore_suppressed_panes && let Some(mut removed) = self.suppressed_panes.remove(&id) {
            self.reconnect_restoration_chain(id, removed.restored_by);
            if let Some(exit_status) = exit_status
                && let Some(term) = removed.pane.terminal_mut()
            {
                term.update_exit_status(exit_status);
            }
            self.announce_pane_closed(id);
            return;
        }
        let was_tiled = self.tiled_panes.panes_contain(&id);
        let keeps_worker_slot = was_tiled && self.worker_slot_survives_removal(id);
        let closed_pane = if self.overlay_panes.panes_contain(&id) {
            // nothing to unset, hide or relayout: an overlay is not on a layer and does not tile
            self.overlay_panes.move_clients_out_of_pane(id);
            let closed_pane = self.overlay_panes.remove_pane(id);
            self.set_force_render();
            self.overlay_panes.set_force_render();
            closed_pane
        } else if self.floating_panes.panes_contain(&id) {
            if self.floating_panes.fullscreen_pane_id() == Some(id) {
                self.floating_panes.unset_fullscreen();
            }
            let closed_pane = self.floating_panes.remove_pane(id);
            if !self.floating_panes.has_selectable_panes() {
                self.swap_layouts.reset_floating_damage();
                self.hide_floating_panes();
            }
            self.set_force_render();
            self.floating_panes.set_force_render();
            if self.auto_layout
                && !self.swap_layouts.is_floating_damaged()
                && self.floating_panes.visible_panes_count() > 0
            {
                self.swap_layouts.set_is_floating_damaged();
                // only relayout if the user is already "in" a layout, otherwise this might be
                // confusing
                let _ = self.relayout_floating_panes(false);
            }
            closed_pane
        } else {
            if self.tiled_panes.fullscreen_is_active() {
                self.tiled_panes.unset_fullscreen();
            }
            let closed_pane = self.tiled_panes.remove_pane(id);
            // With only floating panes left, no tiled pane repaints the vacated area.
            if self.tiled_panes.first_selectable_pane_id().is_none() {
                self.set_should_clear_display_before_rendering();
            }
            self.set_force_render();
            self.tiled_panes.set_force_render();
            closed_pane
        };
        if let Some(mut closed_pane) = closed_pane {
            if let Some(exit_status) = exit_status {
                // in case we need to update on Drop
                if let Some(term) = closed_pane.terminal_mut() {
                    term.update_exit_status(exit_status);
                }
            }
            if !ignore_suppressed_panes {
                self.announce_pane_closed(id);
            }
            if was_tiled {
                self.relayout_after_slot_removal(!keeps_worker_slot);
                self.resize_all_stack_list_hidden_members();
            }
            self.repair_focus_after_pane_removal();
        }
    }
    fn relayout_after_slot_removal(&mut self, removes_slot: bool) {
        if removes_slot && self.auto_layout && !self.swap_layouts.is_tiled_damaged() {
            self.swap_layouts.set_is_tiled_damaged();
            self.relayout_tiled_panes(false).non_fatal();
        }
    }

    fn reconnect_restoration_chain(&mut self, id: PaneId, successor: Option<StandIn>) {
        let successor = successor.filter(|stand_in| self.has_pane_with_pid(&stand_in.pane_id));
        for predecessor in self.suppressed_panes.values_mut() {
            if predecessor
                .restored_by
                .is_some_and(|stand_in| stand_in.pane_id == id)
            {
                // A pane that lent its place gets it back from whoever has it now.
                let lent = predecessor.restored_by.is_some_and(|link| link.lent);
                predecessor.restored_by = successor.map(|stand_in| StandIn {
                    lent: lent || stand_in.lent,
                    ..stand_in
                });
            }
        }
    }

    /// Let the panes hidden behind `old` wait for `new`, which has taken its place, on the terms
    /// that they agreed with `old`.
    pub(super) fn wait_for_instead(&mut self, old: PaneId, new: PaneId) {
        // `new` can have brought a hidden pane of its own. The one that the slot belongs to comes
        // back first, and the other one after it.
        if let Some(first) = self.hidden_behind(old)
            && self.hidden_behind(new).is_some()
        {
            self.move_restoration_links(new, first);
        }
        self.move_restoration_links(old, new);
    }

    /// Let every pane that waits for `old` wait for `new`. Only a pane that would then wait for
    /// itself keeps its link.
    pub(super) fn move_restoration_links(&mut self, old: PaneId, new: PaneId) {
        for (id, hidden) in &mut self.suppressed_panes {
            if let Some(stand_in) = &mut hidden.restored_by
                && stand_in.pane_id == old
                && *id != new
            {
                stand_in.pane_id = new;
            }
        }
    }

    /// The pane that a chain of hidden panes with `id` in it waits for in the end, which is the
    /// one in the slot.
    fn front_of_restoration_chain(&self, id: PaneId) -> PaneId {
        let mut front = id;
        // No chain is longer than this, so a cycle ends as well.
        for _ in 0..self.suppressed_panes.len() {
            let Some(stand_in) = self
                .suppressed_panes
                .get(&front)
                .and_then(|hidden| hidden.restored_by)
                .filter(|stand_in| self.has_pane_with_pid(&stand_in.pane_id))
            else {
                break;
            };
            front = stand_in.pane_id;
        }
        front
    }

    /// Take a pane out of this tab's layout. A pane that comes back to this tab keeps its scroll
    /// position and the output queued behind it; one leaving the tab goes through
    /// [`Self::extract_pane_leaving_tab`].
    pub fn extract_pane(
        &mut self,
        id: PaneId,
        dont_swap_if_suppressed: bool,
    ) -> Option<Box<dyn Pane>> {
        let id = self.pane_owner_for_extraction(id);
        // Structural moves must take the owning container, never an individual child.
        if self.overlay_panes.multipane_info(&id).is_some() {
            return None;
        }
        let mut pane = self.extract_pane_inner(id, dont_swap_if_suppressed)?;
        self.attach_pane_tabs_transfer(&mut pane);
        Some(pane)
    }

    /// [`Self::extract_pane`] for a pane that leaves this tab. Output queued while it was
    /// scrolled is keyed by this tab and cannot follow it, so it goes into the pane's grid first,
    /// along with that of the hidden pane tabs it carries. A pane hidden behind it stays, and gets
    /// the slot back now: once the leaving pane is in another tab, nothing here would restore it.
    pub fn extract_pane_leaving_tab(&mut self, id: PaneId) -> Option<Box<dyn Pane>> {
        self.extract_leaving_pane(id, false)
    }

    /// [`Self::extract_pane_leaving_tab`] for a pane that leaves together with the panes hidden
    /// behind it, which are extracted one by one as well. None of them gets the slot back.
    pub(super) fn extract_pane_leaving_with_chain(&mut self, id: PaneId) -> Option<Box<dyn Pane>> {
        self.extract_leaving_pane(id, true)
    }

    fn extract_leaving_pane(
        &mut self,
        id: PaneId,
        dont_swap_if_suppressed: bool,
    ) -> Option<Box<dyn Pane>> {
        let tabs = self.pane_tabs_of(id);
        let id = tabs
            .map(|tabs| self.pane_tabs[&tabs].info.pane_id)
            .unwrap_or(id);
        if self.overlay_panes.multipane_info(&id).is_some() {
            return None;
        }
        let leaving: Vec<PaneId> = tabs
            .and_then(|tabs| self.pane_tabs.get(&tabs))
            .map(|tabs| {
                tabs.info
                    .tabs
                    .iter()
                    .filter_map(PaneTabInfo::pane_id)
                    .collect()
            })
            .unwrap_or_default();
        let leaving: Vec<PaneId> = leaving.into_iter().chain([id]).collect();
        for leaving in &leaving {
            if let PaneId::Terminal(pid) = leaving {
                self.flush_pending_vte_events(*pid).non_fatal();
            }
        }
        let restoration = self.suppressed_panes.get(&id).map(|pane| pane.restored_by);
        let pane = self.extract_pane(id, dont_swap_if_suppressed)?;
        if let Some(successor) = restoration {
            self.reconnect_restoration_chain(id, successor);
        }
        // A drag in a departing pane cannot continue here.
        self.selecting_with_mouse_in_pane
            .retain(|_, pane_id| !leaving.contains(pane_id));
        Some(pane)
    }

    fn extract_pane_inner(
        &mut self,
        id: PaneId,
        dont_swap_if_suppressed: bool,
    ) -> Option<Box<dyn Pane>> {
        let id_stands_in_for_a_pane = self.stands_in_for_a_pane(id).is_some();
        if self.pane_is_stack_list_member(&id)
            && (dont_swap_if_suppressed || !id_stands_in_for_a_pane)
            && let StackListRemoval::Removed(removed) = self.remove_stack_list_member(id)
        {
            return removed.map(|mut pane| {
                pane.reset_logical_position();
                pane
            });
        }
        if !dont_swap_if_suppressed && id_stands_in_for_a_pane {
            // this is done for the scrollback editor
            return match self.replace_pane_with_suppressed_pane(id) {
                Ok(mut pane) => {
                    // we do this so that the logical index will not affect ordering in the target tab
                    if let Some(pane) = pane.as_mut() {
                        pane.reset_logical_position();
                    }
                    pane
                },
                Err(e) => {
                    Err::<(), _>(e)
                        .with_context(|| format!("failed to close pane {:?}", id))
                        .non_fatal();
                    None
                },
            };
        }
        if self.overlay_panes.panes_contain(&id) {
            // nothing to unset, hide or relayout: an overlay is not on a layer and does not tile
            self.overlay_panes.move_clients_out_of_pane(id);
            let mut closed_pane = self.overlay_panes.remove_pane(id);
            self.set_force_render();
            self.overlay_panes.set_force_render();
            // we do this so that the logical index will not affect ordering in the target tab
            if let Some(closed_pane) = closed_pane.as_mut() {
                closed_pane.reset_logical_position();
            }
            closed_pane
        } else if self.floating_panes.panes_contain(&id) {
            if self.floating_panes.fullscreen_pane_id() == Some(id) {
                self.floating_panes.unset_fullscreen();
            }
            let mut closed_pane = self.floating_panes.remove_pane(id);
            if !self.floating_panes.has_panes() {
                self.swap_layouts.reset_floating_damage();
                self.hide_floating_panes();
            }
            self.set_force_render();
            self.floating_panes.set_force_render();
            if self.auto_layout
                && !self.swap_layouts.is_floating_damaged()
                && self.floating_panes.visible_panes_count() > 0
            {
                self.swap_layouts.set_is_floating_damaged();
                // only relayout if the user is already "in" a layout, otherwise this might be
                // confusing
                let _ = self.relayout_floating_panes(false);
            }
            // we do this so that the logical index will not affect ordering in the target tab
            if let Some(closed_pane) = closed_pane.as_mut() {
                closed_pane.reset_logical_position();
            }
            closed_pane
        } else if self.tiled_panes.panes_contain(&id) {
            if self.tiled_panes.fullscreen_is_active() {
                self.tiled_panes.unset_fullscreen();
            }
            let keeps_worker_slot = self.worker_slot_survives_removal(id);
            let mut closed_pane = self.tiled_panes.remove_pane(id);
            self.set_force_render();
            self.tiled_panes.set_force_render();
            if !keeps_worker_slot && self.auto_layout && !self.swap_layouts.is_tiled_damaged() {
                self.swap_layouts.set_is_tiled_damaged();
                // only relayout if the user is already "in" a layout, otherwise this might be
                // confusing
                let _ = self.relayout_tiled_panes(false);
            }
            self.resize_all_stack_list_hidden_members();
            // we do this so that the logical index will not affect ordering in the target tab
            if let Some(closed_pane) = closed_pane.as_mut() {
                closed_pane.reset_logical_position();
            }
            closed_pane
        } else {
            match self.suppressed_panes.remove(&id) {
                Some(mut suppressed) => {
                    suppressed.pane.reset_logical_position();
                    Some(suppressed.pane)
                },
                _ => None,
            }
        }
    }
    /// Returns a replacement command that arrived while this one was still running, so the
    /// caller can start it only after firing this exit's hooks - starting it here, before the
    /// caller's hooks run, would fire them against the replacement instead of the pane that
    /// actually exited, and would skip `agent_start` since it wouldn't go through
    /// `Screen::run_command_in_pane_with_id`.
    pub fn hold_pane(
        &mut self,
        id: PaneId,
        exit_status: Option<i32>,
        is_first_run: bool,
        run_command: RunCommand,
    ) -> Option<(TerminalId, RunCommand, bool)> {
        if self.is_pending {
            self.pending_instructions
                .push(BufferedTabInstruction::HoldPane(
                    id,
                    exit_status,
                    is_first_run,
                    run_command,
                ));
            return None;
        }
        if self.floating_panes.panes_contain(&id) {
            self.floating_panes
                .hold_pane(id, exit_status, is_first_run, run_command);
        } else if let Some(term) = self
            .overlay_panes
            .get_mut(&id)
            .and_then(|pane| pane.terminal_mut())
        {
            term.hold(exit_status, is_first_run, run_command);
        } else if self.tiled_panes.panes_contain(&id) {
            self.tiled_panes
                .hold_pane(id, exit_status, is_first_run, run_command);
        } else if let Some(pane) = self.suppressed_panes.get_mut(&id)
            && let Some(term) = pane.pane.terminal_mut()
        {
            term.hold(exit_status, is_first_run, run_command);
        }
        if let PaneId::Terminal(terminal_pane_id) = id {
            self.pending_command_respawns
                .remove(&id)
                .map(|(run_command, keep_scrollback)| {
                    (terminal_pane_id, run_command, keep_scrollback)
                })
        } else {
            None
        }
    }
    /// Detach any respawn queued for `id` from this tab, so it can be carried to another tab
    /// the pane is about to move into. Only needed when a pane crosses tabs - a same-tab move
    /// (eg. a float/embed toggle) never extracts the pane, so the entry stays valid where it
    /// is.
    pub fn take_pending_respawn(&mut self, id: PaneId) -> Option<(RunCommand, bool)> {
        self.pending_command_respawns.remove(&id)
    }
    /// Re-home a respawn entry taken from another tab via `take_pending_respawn`, once the
    /// pane itself has landed here.
    pub fn restore_pending_respawn(&mut self, id: PaneId, entry: (RunCommand, bool)) {
        self.pending_command_respawns.insert(id, entry);
    }
    /// Mark a pane's root process stopped or running.
    ///
    /// Unlike `hold_pane` this is not buffered while the tab is pending: a pane
    /// that does not exist yet cannot have suspended, so there is nothing to
    /// replay.
    pub fn set_pane_suspended(&mut self, id: PaneId, suspended: bool) -> Result<()> {
        if let Some(term) = self.get_terminal_mut(id) {
            term.set_suspended(suspended);
        }
        self.emit_hint_text_if_changed()?;
        Ok(())
    }
    /// Swap the pane hidden behind `pane_id` back into the place `pane_id` was
    /// holding for it, and hand `pane_id` itself back.
    pub fn replace_pane_with_suppressed_pane(
        &mut self,
        pane_id: PaneId,
    ) -> Result<Option<Box<dyn Pane>>> {
        self.stands_in_for_a_pane(pane_id)
            .and_then(|hidden| self.suppressed_panes.remove(&hidden))
            .with_context(|| format!("no pane is suppressed behind pane {:?}", pane_id))
            .and_then(|suppressed| {
                let suppressed_pane = suppressed.pane;
                let suppressed_pane_id = suppressed_pane.pid();
                // Where the stand-in actually is, rather than whether floating
                // panes happen to be visible: the two differ whenever a tiled
                // stand-in is closed while a floating pane is open, and asking
                // the wrong collection to replace it fails *after* the hidden
                // pane has been taken out of the map - so it is dropped, and its
                // process left with nothing that could ever close it.
                let replaced_pane = if self.floating_panes.panes_contain(&pane_id) {
                    Some(self.floating_panes.replace_pane(pane_id, suppressed_pane)).transpose()?
                } else if self.overlay_panes.panes_contain(&pane_id) {
                    Some(self.overlay_panes.replace_pane(pane_id, suppressed_pane)).transpose()?
                } else {
                    self.tiled_panes.replace_pane(pane_id, suppressed_pane)
                };
                if replaced_pane.is_some() {
                    self.track_stack_list_member_id_swap(pane_id, suppressed_pane_id);
                    self.move_restoration_links(pane_id, suppressed_pane_id);
                }
                if let Some(suppressed_pane) = self
                    .floating_panes
                    .get_pane(suppressed_pane_id)
                    .or_else(|| self.overlay_panes.get_pane(suppressed_pane_id))
                    .or_else(|| self.tiled_panes.get_pane(suppressed_pane_id))
                {
                    // You may be thinking: why aren't we using the original "suppressed_pane" here,
                    // isn't it the same one?
                    //
                    // Yes, you are right! However, we moved it into its correct environment above
                    // (either floating_panes or tiled_panes) where it received a new geometry based on
                    // the pane there we replaced. Now, we need to update its pty about its new size.
                    // We couldn't do that before, and we can't use the original moved item now - so we
                    // need to refetch it
                    resize_pty!(suppressed_pane, self.senders, self.character_cell_size)?;
                }
                Ok(replaced_pane)
            })
            .with_context(|| {
                format!(
                    "failed to replace active pane with suppressed pane {:?}",
                    pane_id
                )
            })
    }
    /// Tell the plugins and the render subscribers that `id` is gone.
    ///
    /// Every path that takes a pane out of the tab owes them this; the ones that swap a pane out
    /// rather than shrinking the layout are the ones that used to forget.
    pub(super) fn announce_pane_closed(&mut self, id: PaneId) {
        self.release_worker_ownership(id);
        let _ = self.senders.send_to_plugin(PluginInstruction::Update(vec![(
            None,
            None,
            Event::PaneClosed(id),
        )]));
        let _ = self
            .senders
            .send_to_screen(ScreenInstruction::NotifyPaneClosedToSubscribers { pane_id: id });
    }
    /// Release the panes that only `id` could have brought back, after a new layout has closed it
    /// and dropped its slot. They stay suppressed, where they can be asked for by ID: a pane that
    /// waited for `id`, and the hidden members of a stack that `id` was the open member of. Pane
    /// tabs that displayed `id` end; the answer is the children that they leave behind.
    pub(super) fn release_panes_hidden_with(&mut self, id: PaneId) -> Vec<PaneId> {
        for hidden in self.suppressed_panes.values_mut() {
            if hidden
                .restored_by
                .is_some_and(|stand_in| stand_in.pane_id == id)
            {
                hidden.restored_by = None;
            }
        }
        if let Some(list) = self.stack_list_id_of_member(&id) {
            self.dissolve_stack_list(list);
        }
        let Some(tabs) = self
            .pane_tabs_of(id)
            .filter(|tabs| self.pane_tabs[tabs].info.pane_id == id)
            .and_then(|tabs| self.pane_tabs.remove(&tabs))
        else {
            return vec![];
        };
        let children: Vec<_> = tabs
            .info
            .tabs
            .iter()
            .filter_map(PaneTabInfo::pane_id)
            .filter(|child| *child != id && self.has_pane_with_pid(child))
            .collect();
        for child in &children {
            if let Some(pane) = self.get_pane_with_id_mut(*child) {
                pane.set_pane_tabs(None);
            }
        }
        children
    }
    /// Whether explicit close is confined to this pane, without closing related work.
    pub fn explicit_close_is_single_pane(&self, id: PaneId) -> bool {
        self.has_pane_with_pid(&id)
            && self.pane_tabs_of(id).is_none()
            && self.multipane_info(id).is_none()
            && !self.suppressed_panes.iter().any(|(subject, suppressed)| {
                suppressed.restored_by.is_some_and(|stand_in| {
                    (*subject == id && self.has_pane_with_pid(&stand_in.pane_id))
                        || (stand_in.pane_id == id
                            && !stand_in.lent
                            && self.has_pane_with_pid(subject))
                })
            })
    }

    /// Ordered panes removed by an explicit close, without changing topology or focus.
    /// Screen uses this before removal to sample each member's live agent identity.
    ///
    /// Explicit close destroys the replacement chain. Natural exits and `close_self`
    /// still use `close_pane`, which restores the pane behind an editor or exit view.
    ///
    /// The chain is followed in both directions, with one exception: a lent slot
    /// (`ReplacedPane::Lend`) is not followed from the stand-in back to the pane it borrowed
    /// the slot from. Closing that stand-in restores the lender, as any other close of it
    /// would, so a plugin's own pane survives the user closing a command it ran in its place.
    /// Closing the lender, or any pane behind it, still closes everything standing in front
    /// of it: closing the bottom of a stack is the way to close the whole stack.
    pub fn explicit_close_pane_ids(&self, id: PaneId) -> Vec<PaneId> {
        if !self.has_pane_with_pid(&id) {
            return vec![];
        }
        let mut closed = vec![id];
        let mut index = 0;
        while index < closed.len() {
            let current = closed[index];
            if let Some(tabs_id) = self.pane_tabs_of(current)
                && let Some(tabs) = self.pane_tabs.get(&tabs_id)
            {
                for pane in tabs
                    .info
                    .tabs
                    .iter()
                    .filter_map(|tab| tab.pane_id())
                    .chain([tabs.info.pane_id])
                {
                    if !closed.contains(&pane) {
                        closed.push(pane);
                    }
                }
            }
            if let Some(container) = self.multipane_info(current) {
                for sibling in container.children {
                    if !closed.contains(&sibling) {
                        closed.push(sibling);
                    }
                }
            }
            for (subject, suppressed) in &self.suppressed_panes {
                if let Some(stand_in) = suppressed.restored_by {
                    let related = if *subject == current {
                        Some(stand_in.pane_id)
                    } else if stand_in.pane_id == current && !stand_in.lent {
                        Some(*subject)
                    } else {
                        None
                    };
                    if let Some(related) = related
                        && !closed.contains(&related)
                        && self.has_pane_with_pid(&related)
                    {
                        closed.push(related);
                    }
                }
            }
            index += 1;
        }
        closed
    }

    /// Destroy the enumerated composition, retaining normal lent-slot restoration.
    pub fn close_pane_explicitly(
        &mut self,
        id: PaneId,
        completion_tx: Option<NotificationEnd>,
    ) -> Vec<PaneId> {
        let closed = self.explicit_close_pane_ids(id);
        if closed.is_empty() {
            return closed;
        }
        for current in &closed {
            if let Some(tabs_id) = self.pane_tabs_of(*current)
                && let Some(tabs) = self.pane_tabs.remove(&tabs_id)
            {
                for pane in tabs
                    .info
                    .tabs
                    .iter()
                    .filter_map(|tab| tab.pane_id())
                    .chain([tabs.info.pane_id])
                {
                    if let Some(child) = self.get_pane_with_id_mut(pane) {
                        child.set_pane_tabs(None);
                    }
                }
            }
        }
        // A pane that lent its place stays. If the pane it lent it to is hidden itself, nothing
        // would bring the lender back, so it waits for the pane that holds the slot.
        let lenders: Vec<_> = self
            .suppressed_panes
            .iter()
            .filter(|(id, _)| !closed.contains(id))
            .filter_map(|(id, hidden)| Some((*id, hidden.restored_by?.pane_id)))
            .filter(|(_, stand_in)| closed.contains(stand_in))
            .map(|(id, stand_in)| (id, self.front_of_restoration_chain(stand_in)))
            .collect();
        for (lender, front) in lenders {
            if let Some(stand_in) = self
                .suppressed_panes
                .get_mut(&lender)
                .and_then(|lender| lender.restored_by.as_mut())
            {
                stand_in.pane_id = front;
            }
        }
        // Break restoration links before removing anything, including a suppressed stand-in.
        for id in &closed {
            if let Some(pane) = self.suppressed_panes.get_mut(id) {
                pane.restored_by = None;
            }
        }
        // `close_pane` does not close a child of a multipane, so the closing ones are taken out
        // here. It does give the slot of a child back to the lender that waits for it: such a
        // child stays until then, and the lender takes over what is left of the multipane.
        let mut taken_out: Vec<Box<dyn Pane>> = vec![];
        for current in &closed {
            let Some(multipane) = self.multipane_info(*current) else {
                continue;
            };
            let (awaited, unawaited): (Vec<_>, Vec<_>) = multipane
                .children
                .into_iter()
                .partition(|child| self.stands_in_for_a_pane(*child).is_some());
            if awaited.is_empty() {
                if let Some(container) = self.overlay_panes.take_container(*current) {
                    taken_out.extend(container.into_panes());
                }
            } else {
                for child in unawaited {
                    taken_out.extend(self.overlay_panes.remove_multipane_member(child));
                }
            }
            self.set_should_clear_display_before_rendering();
            self.set_force_render();
        }
        for closing in closed.iter().rev() {
            if taken_out.iter().any(|pane| pane.pid() == *closing) {
                self.forget_departed_pane(*closing);
                self.announce_pane_closed(*closing);
            } else {
                self.close_pane(*closing, false, None);
            }
            self.senders
                .send_to_pty(PtyInstruction::ClosePane(*closing, None))
                .with_context(|| format!("failed to close pane {closing:?}"))
                .non_fatal();
        }
        self.repair_focus_after_pane_removal();
        drop(completion_tx);
        closed
    }
    pub fn close_focused_pane(
        &mut self,
        client_id: ClientId,
        completion_tx: Option<NotificationEnd>,
    ) -> Result<Vec<PaneId>> {
        Ok(match self.get_active_pane_id(client_id) {
            Some(id) => self.close_pane_explicitly(id, completion_tx),
            None => vec![],
        })
    }

    pub fn focus_suppressed_pane_for_all_clients(&mut self, pane_id: PaneId) {
        if self.make_hidden_stack_list_member_visible(pane_id) {
            self.tiled_panes.focus_pane_for_all_clients(pane_id);
            return;
        }
        if self.suppressed_panes.contains_key(&pane_id)
            && let Err(error) = self.check_room_to_float(pane_id)
        {
            Err::<(), _>(error)
                .context("failed to reveal a suppressed pane")
                .non_fatal();
            return;
        }
        match self.suppressed_panes.remove(&pane_id) {
            Some(suppressed) => {
                // as in `focus_pane_with_id`: a modal coming back out of the suppressed panes is
                // still a modal, and does not bring the floating layer up with it
                if !run_requests_overlay(suppressed.pane.invoked_with()) {
                    self.show_floating_panes();
                }
                // no focus call after this: `add_floating_pane` with no client focuses every
                // client itself, in whichever collection the pane actually landed in. Doing it
                // again here would name `floating_panes` unconditionally, and for an overlay that
                // is a collection the pane is not in - leaving a phantom in its `active_panes` and
                // `z_indices` that outlives the overlay.
                self.add_floating_pane(suppressed.pane, pane_id, None, true, None)
                    .non_fatal();
            },
            None => {
                log::error!("Could not find suppressed pane wiht id: {:?}", pane_id);
            },
        }
    }
    pub fn suppress_pane(&mut self, pane_id: PaneId, _client_id: Option<ClientId>) {
        let pane_id = self
            .pane_tabs_of(pane_id)
            .and_then(|id| self.pane_tabs_info(id))
            .map(|tabs| tabs.pane_id)
            .unwrap_or(pane_id);
        // this method places a pane in the suppressed pane with its own ID - this means we'll
        // not take it out of there when another pane is closed (eg. like happens with the
        // scrollback editor), but it has to take itself out on its own (eg. a plugin using the
        // show_self() method)
        if let Some(pane) = self.extract_pane(pane_id, true) {
            self.park_pane(pane);
        }
    }
    pub(super) fn make_hidden_stack_list_member_visible(&mut self, pane_id: PaneId) -> bool {
        self.swap_in_hidden_stack_list_member(pane_id, None)
    }
    /// Put a suppressed pane back in the layout, or leave it suppressed.
    ///
    /// Check capacity before taking the entry so an unsuccessful reveal keeps the
    /// pane and its restoration link available for a later attempt.
    fn restore_suppressed_pane(&mut self, pane_id: PaneId, should_float_if_hidden: bool) -> bool {
        if !self.suppressed_panes.contains_key(&pane_id) {
            return false;
        }
        if should_float_if_hidden {
            if self.check_room_to_float(pane_id).is_ok()
                && let Some(entry) = self.suppressed_panes.remove(&pane_id)
            {
                self.add_floating_pane(entry.pane, pane_id, None, true, None)
                    .non_fatal();
            }
        } else if let Some(placement) = self.placement_to_embed(pane_id, None)
            && let Some(mut entry) = self.suppressed_panes.remove(&pane_id)
        {
            let in_grid = matches!(placement, TiledPlacement::Grid { .. });
            let focus = NewPaneFocus::Shown;
            match self.apply_tiled_placement(entry.pane, pane_id, placement, focus, false) {
                Ok(Some(mut pane)) => {
                    self.retain_pane_tabs_transfer(&mut pane);
                    entry.pane = pane;
                    self.suppressed_panes.insert(pane_id, entry);
                },
                // The pane was asked for, so a stack that a swap layout put it in opens on it too.
                Ok(None) if in_grid => {
                    if !self.make_hidden_stack_list_member_visible(pane_id)
                        && self.pane_is_stacked(pane_id)
                    {
                        self.tiled_panes.expand_pane_in_stack(pane_id);
                    }
                },
                Ok(None) => {},
                Err(error) => Err::<(), _>(error).non_fatal(),
            }
        }
        true
    }
    pub fn unsuppress_pane(&mut self, pane_id: PaneId, should_float_if_hidden: bool) {
        // removes a pane from being suppressed (hidden) but does not focus it
        if self.make_hidden_stack_list_member_visible(pane_id) {
            return;
        }
        if !self.restore_suppressed_pane(pane_id, should_float_if_hidden) {
            log::error!("Could not find suppressed pane with id: {:?}", pane_id);
        }
    }
    pub fn unsuppress_or_expand_pane(&mut self, pane_id: PaneId, should_float_if_hidden: bool) {
        let pane_id = self
            .pane_tabs_of(pane_id)
            .and_then(|id| self.pane_tabs_info(id))
            .map(|tabs| tabs.pane_id)
            .unwrap_or(pane_id);
        // removes a pane from being suppressed (hidden) but does not focus it
        if self.make_hidden_stack_list_member_visible(pane_id) {
            return;
        }
        if !self.restore_suppressed_pane(pane_id, should_float_if_hidden) {
            let expand_panes_success = !self.tiled_panes.expand_pane_in_stack(pane_id).is_empty();
            if !expand_panes_success {
                log::error!(
                    "Could not find suppressed or stacked pane with id: {:?}",
                    pane_id
                );
            }
        }
    }
    /// Take a pane out of the layout, leaving `stand_in` holding its place.
    ///
    /// Closing the stand-in is what brings it back (`replace_pane_with_suppressed_pane`).
    /// The stand-in may itself be suppressed later without any of this needing to be
    /// revisited: an entry names the pane standing in for it, and that stays true
    /// wherever either of them ends up.
    pub(super) fn suppress_pane_behind(
        &mut self,
        pane: Box<dyn Pane>,
        stand_in: PaneId,
        is_scrollback_editor: bool,
        lent: bool,
    ) {
        self.suppressed_panes.insert(
            pane.pid(),
            SuppressedPane::behind(pane, stand_in, is_scrollback_editor, lent),
        );
    }
    /// Why nothing can open in `pane_id`'s place, for a pane that holds no slot: only a pane
    /// in the layout (`has_non_suppressed_pane_with_pid`) has one that a pane opened in its
    /// place can take, and asking a collection to replace any other pane drops the replacement.
    pub fn no_slot_error(&self, pane_id: PaneId) -> anyError {
        if self.suppressed_panes.contains_key(&pane_id) {
            anyhow!("pane {pane_id:?} is suppressed, so it has no slot to open a pane in place of")
        } else {
            anyhow!("pane {pane_id:?} is not in this tab")
        }
    }
    /// Take a pane out of the layout with nothing standing in for it.
    ///
    /// Nothing brings it back on its own - it has to be asked for by name (a plugin's
    /// `show_self`, selecting a stack-list member).
    pub fn park_pane(&mut self, mut pane: Box<dyn Pane>) {
        self.agent_tab.cleanup_allowed = false;
        self.retain_pane_tabs_transfer(&mut pane);
        self.suppressed_panes
            .insert(pane.pid(), SuppressedPane::parked(pane));
    }

    /// Place `pane` on the session surface as an overlay of `kind`.
    ///
    /// Unlike `add_floating_pane` this does no geometry: an overlay's geometry is entirely a
    /// function of its coordinates and the surface, and `OverlayPanes::add_pane` resolves it. It
    /// is also the reason there is no `find_room_for_new_pane` here - overlays do not tile
    /// themselves out of each other's way, they stack.
    ///
    /// `carry` is carried rather than derived: an overlay that follows a client to another tab is
    /// extracted as a bare `Box<dyn Pane>`, so everything the `OverlayPane` wrapper held - its
    /// kind, its coordinates, whether it was set aside and whether the user dragged it - has to be
    /// handed back in here, or the pane arrives on the new tab suddenly visible, or back at the
    /// position its plugin configured rather than the one the user dropped it at.
    /// `Tab::overlay_placement_for` and `Tab::overlay_carry_for` are what a mover reads before
    /// `extract_pane` drops the wrapper.
    pub fn add_overlay_pane(
        &mut self,
        mut pane: Box<dyn Pane>,
        pane_id: PaneId,
        placement: OverlayPlacement,
        carry: OverlayCarry,
        should_focus_new_pane: bool,
        client_id: Option<ClientId>,
    ) -> Result<()> {
        self.agent_tab.cleanup_allowed = false;
        self.retain_pane_tabs_transfer(&mut pane);
        let err_context = || "failed to add overlay pane".to_string();
        placement.validate().map_err(|error| anyhow!(error))?;
        let coordinates = placement.coordinates.unwrap_or_default();
        if let Some(pinned) = coordinates.pinned {
            // an overlay is above every floating pane already, so pinning it means nothing - but
            // honour the flag rather than silently dropping what the caller asked for
            pane.set_pinned(pinned);
        }
        pane.set_active_at(Instant::now());
        self.overlay_panes
            .add_pane(pane_id, pane, placement.kind, coordinates, carry);
        if let Some(opacity) = placement.background_opacity {
            self.overlay_panes
                .set_background_opacity(pane_id, opacity)?;
        }
        resize_pty!(
            self.overlay_panes
                .get_mut(&pane_id)
                .with_context(err_context)?,
            self.senders,
            self.character_cell_size
        )
        .with_context(err_context)?;
        // a pane that arrived hidden is not on screen, so there is nothing to focus and no
        // `may_be_focused` that would allow it anyway
        if should_focus_new_pane && !carry.hidden {
            match client_id {
                Some(client_id) => self.overlay_panes.focus_pane(pane_id, client_id),
                None => self.overlay_panes.focus_pane_for_all_clients(pane_id),
            }
        }
        self.set_force_render();
        Ok(())
    }
    /// Check placement using the geometry that remains after leaving floating fullscreen.
    pub(super) fn room_for_floating_pane(&mut self) -> Option<PaneGeom> {
        if self.floating_panes.fullscreen_is_active() {
            self.floating_panes.unset_fullscreen();
        }
        self.floating_panes.find_room_for_new_pane()
    }

    /// Float a pane that may already run something. Check for room first, with
    /// `check_room_to_float` for a pane of this tab, to refuse it where the user can see. A pane
    /// that has none by the time it gets here is hidden: a pane nothing renders is recoverable, a
    /// pane nothing holds is a process with no owner.
    pub fn add_floating_pane(
        &mut self,
        pane: Box<dyn Pane>,
        pane_id: PaneId,
        floating_pane_coordinates: Option<FloatingPaneCoordinates>,
        should_focus_new_pane: bool,
        client_id: Option<ClientId>,
    ) -> Result<()> {
        if let Some(pane) = self.place_floating_pane(
            pane,
            pane_id,
            floating_pane_coordinates,
            should_focus_new_pane,
            client_id,
        )? {
            log::error!("No room to float pane {pane_id:?}, hiding it instead");
            self.park_pane(pane);
        }
        Ok(())
    }

    /// Float a pane that is being created. One without room is dropped, which leaves its terminal
    /// without a place: `Screen::confirm_terminal_placements` then closes the terminal and tells
    /// whoever asked for it.
    pub(super) fn add_new_floating_pane(
        &mut self,
        pane: Box<dyn Pane>,
        pane_id: PaneId,
        floating_pane_coordinates: Option<FloatingPaneCoordinates>,
        should_focus_new_pane: bool,
        client_id: Option<ClientId>,
    ) -> Result<()> {
        let not_placed = self.place_floating_pane(
            pane,
            pane_id,
            floating_pane_coordinates,
            should_focus_new_pane,
            client_id,
        )?;
        if not_placed.is_some() {
            log::error!("No room to float new pane {pane_id:?}");
        }
        Ok(())
    }

    /// Put a pane on the floating layer, or on the overlay layer if it is configured as one.
    /// Hands the pane back when the floating layer has no room for it.
    fn place_floating_pane(
        &mut self,
        mut pane: Box<dyn Pane>,
        pane_id: PaneId,
        floating_pane_coordinates: Option<FloatingPaneCoordinates>,
        should_focus_new_pane: bool,
        client_id: Option<ClientId>,
    ) -> Result<Option<Box<dyn Pane>>> {
        self.agent_tab.cleanup_allowed = false;
        self.retain_pane_tabs_transfer(&mut pane);
        let err_context = || "failed to add floating pane".to_string();
        // A pane that is an overlay by configuration is one wherever it came from, including the
        // paths that pass no coordinates at all (`focus_pane_with_id` taking a modal back out of
        // the suppressed panes) or their own (`pane_groups`). Placing it as a floating pane would
        // size it against the tab's viewport and raise the floating layer under it.
        if let Some(placement) =
            overlay_placement_for(&floating_pane_coordinates, pane.invoked_with())
        {
            let awaiting_placement = run_awaits_placement(pane.invoked_with());
            self.add_overlay_pane(
                pane,
                pane_id,
                placement,
                // this arm re-derives overlay-ness for a pane arriving through the floating door;
                // nothing on that path carries a hidden or a dragged overlay, and a pane being
                // born there is waiting to be placed on the same terms as one born the other way
                OverlayCarry {
                    awaiting_placement,
                    ..Default::default()
                },
                should_focus_new_pane,
                client_id,
            )?;
            return Ok(None);
        }
        let Some(mut new_pane_geom) = self.room_for_floating_pane() else {
            return Ok(Some(pane));
        };
        if let Some(floating_pane_coordinates) = &floating_pane_coordinates {
            if let Some(pinned) = floating_pane_coordinates.pinned.as_ref() {
                pane.set_pinned(*pinned);
            }
            self.floating_panes
                .adjust_coordinates(&mut new_pane_geom, floating_pane_coordinates.clone());
            self.swap_layouts.set_is_floating_damaged();
        }
        pane.set_active_at(Instant::now());
        pane.set_geom(new_pane_geom);
        let is_borderless = floating_pane_coordinates
            .as_ref()
            .and_then(|c| c.borderless)
            .unwrap_or(false);
        if is_borderless {
            pane.set_content_offset(Offset::frame(0));
            pane.set_borderless(true);
        } else {
            pane.set_content_offset(Offset::frame(1)); // floating panes always have a frame
            pane.render_full_viewport(); // to make sure the frame is re-rendered
        }
        let resize_result = resize_pty!(pane, self.senders, self.character_cell_size);
        // Retain ownership even if the PTY writer has disconnected.
        self.floating_panes.add_pane(pane_id, pane);
        if should_focus_new_pane {
            // an overlay outranks the floating layer in `get_active_pane_id`, so unless a
            // dismissible one gives the keyboard up here the new pane opens *behind* the
            // popup, input keeps going to the popup, and the popup goes on reporting itself
            // focused rather than dismissing. A modal keeps focus - see
            // `defocus_pane_if_dismissible` - and the new pane comes up behind it, as it does
            // on the tiled path in `new_pane`.
            match client_id {
                Some(client_id) => {
                    self.overlay_panes.defocus_pane_if_dismissible(client_id);
                    self.floating_panes.focus_pane(pane_id, client_id);
                },
                None => {
                    self.overlay_panes.defocus_dismissible_panes();
                    self.floating_panes.focus_pane_for_all_clients(pane_id);
                },
            }
        }
        resize_result.with_context(err_context)?;
        if self.auto_layout && !self.swap_layouts.is_floating_damaged() {
            // only do this if we're already in this layout, otherwise it might be
            // confusing and not what the user intends
            self.swap_layouts.set_is_floating_damaged(); // we do this so that we won't skip to the
                                                         // next layout
            self.relayout_floating_panes(false)?;
        }
        Ok(None)
    }
    pub fn add_tiled_pane(
        &mut self,
        pane: Box<dyn Pane>,
        pane_id: PaneId,
        without_relayout: bool,
        focus: NewPaneFocus,
    ) -> Result<()> {
        self.add_tiled_pane_with_policy(pane, pane_id, without_relayout, focus, false)
    }

    pub fn new_tiled_agent_pane(
        &mut self,
        id: PaneId,
        title: Option<String>,
        run: Option<Run>,
        should_focus: bool,
        client: Option<ClientId>,
        blocking_notification: &mut Option<NotificationEnd>,
        borderless: Option<bool>,
        explicit_tiling: bool,
        replace_at_limit: bool,
    ) -> Result<(), LaunchReason> {
        use yinz_panes::pane::{MIN_TERMINAL_HEIGHT, MIN_TERMINAL_WIDTH};

        if self.ensure_worker_pane_capacity().is_err() {
            if !replace_at_limit {
                return Err(LaunchReason::PaneLimit);
            }
            self.close_down_to_max_terminals()
                .context("make room for a direct agent pane")
                .map_err(|error| {
                    Err::<(), _>(error).non_fatal();
                    LaunchReason::PlacementRevoked
                })?;
        }
        let run = self.normalize_invoked_with_for_default_shell(run);
        let incoming = LayoutPane::new_pane(id, run.clone());
        let placement = if self.agent_tab.reserved_layout_slot && !self.is_pending {
            TiledPlacement::Reserved
        } else if self.auto_layout
            && !self.is_pending
            && let Some(prepared) = self.prepare_tiled_swap(Some(&incoming), None, true, false)
        {
            TiledPlacement::Swap(prepared)
        } else if let Some(area) = self.tiled_panes.free_area() {
            if area.rows < MIN_TERMINAL_HEIGHT || area.cols < MIN_TERMINAL_WIDTH {
                return Err(LaunchReason::InsufficientRoom);
            }
            TiledPlacement::Grid { auto_layout: false }
        } else {
            let (anchor, direction) = self.worker_split(1).ok_or(LaunchReason::InsufficientRoom)?;
            TiledPlacement::Split(anchor, direction)
        };
        let mut pane = self
            .build_pane(id, title, run, None)
            .map_err(|_| LaunchReason::InvalidRequest)?;
        if let Some(borderless) = borderless {
            pane.set_borderless(borderless);
        }
        let focus = if !should_focus {
            NewPaneFocus::LeftAlone
        } else if explicit_tiling {
            self.hide_floating_panes();
            client.into()
        } else {
            client
                .filter(|&client| self.defocus_overlay_pane(client, true))
                .into()
        };
        match self.apply_tiled_placement(pane, id, placement, focus, false) {
            Ok(None) => Ok(()),
            Ok(Some(_)) => Err(LaunchReason::InsufficientRoom),
            Err(error) if self.tiled_panes.panes_contain(&id) => {
                Err::<(), _>(error)
                    .context("finish tiled agent placement")
                    .non_fatal();
                Ok(())
            },
            Err(error) => {
                Err::<(), _>(error)
                    .context("place tiled agent pane")
                    .non_fatal();
                Err(LaunchReason::PlacementRevoked)
            },
        }?;
        if let Some(terminal) = self.get_terminal_mut(id) {
            terminal.set_notification_end(blocking_notification.take());
        }
        Ok(())
    }

    pub(super) fn add_tiled_pane_with_policy(
        &mut self,
        pane: Box<dyn Pane>,
        pane_id: PaneId,
        without_relayout: bool,
        focus: NewPaneFocus,
        separate: bool,
    ) -> Result<()> {
        if let Some(pane) =
            self.try_add_tiled_pane(pane, pane_id, without_relayout, focus, separate)?
        {
            if !self.is_pending && !separate {
                log::error!("No room for pane {pane_id:?} in the tiled layout, hiding it instead");
            }
            self.park_pane(pane);
        }
        Ok(())
    }

    fn tiled_placement(
        &mut self,
        incoming: &LayoutPane,
        is_ui: bool,
        without_relayout: bool,
        separate: bool,
        preserve_focus: bool,
    ) -> Option<TiledPlacement> {
        if self.agent_tab.reserved_layout_slot && !self.is_pending && !separate && !is_ui {
            return Some(TiledPlacement::Reserved);
        }
        let auto_layout = self.auto_layout
            && !self.swap_layouts.is_tiled_damaged()
            && !without_relayout
            && !separate;
        if auto_layout
            && !self.is_pending
            && (!self.worker_stacks.is_empty()
                || (preserve_focus && self.tiled_panes.has_separately_focused_panes()))
        {
            if let Some(prepared) =
                self.prepare_tiled_swap(Some(incoming), None, preserve_focus, false)
            {
                return Some(TiledPlacement::Swap(prepared));
            }
            return self
                .worker_split(1)
                .map(|(anchor, direction)| TiledPlacement::Split(anchor, direction));
        }
        if auto_layout
            && !self.is_pending
            && !is_ui
            && self.tiled_panes.has_only_bars()
            && self.tiled_panes.free_area().is_none()
            && let Some(prepared) =
                self.prepare_tiled_swap(Some(incoming), None, preserve_focus, false)
        {
            // Older versions let a bar grow over the area of the last content pane, and save it like
            // that. The swap layouts know the places of the bars.
            return Some(TiledPlacement::Swap(prepared));
        }
        Some(TiledPlacement::Grid { auto_layout })
    }

    /// Return the live pane, including any pane tabs it carries, if placement fails.
    fn try_add_tiled_pane(
        &mut self,
        pane: Box<dyn Pane>,
        pane_id: PaneId,
        without_relayout: bool,
        focus: NewPaneFocus,
        separate: bool,
    ) -> Result<Option<Box<dyn Pane>>> {
        let Some(placement) = self.tiled_placement(
            &LayoutPane::incoming(pane.as_ref()),
            crate::panes::is_ui_pane(pane.as_ref()),
            without_relayout,
            separate,
            focus.client().is_none(),
        ) else {
            return Ok(Some(pane));
        };
        self.apply_tiled_placement(pane, pane_id, placement, focus, separate)
    }

    fn apply_tiled_placement(
        &mut self,
        mut pane: Box<dyn Pane>,
        pane_id: PaneId,
        placement: TiledPlacement,
        focus: NewPaneFocus,
        separate: bool,
    ) -> Result<Option<Box<dyn Pane>>> {
        let client_id = focus.client();
        self.agent_tab.cleanup_allowed = false;
        if self.tiled_panes.fullscreen_is_active() {
            self.tiled_panes.unset_fullscreen();
        }
        if !matches!(placement, TiledPlacement::Swap(_)) {
            self.dissolve_stack_lists_for_classic_mutation();
        }
        if matches!(placement, TiledPlacement::Grid { .. })
            && !self.tiled_panes.has_room_for_new_pane(client_id)
        {
            self.sync_stacked_pane_list_mode();
            return Ok(Some(pane));
        }
        self.retain_pane_tabs_transfer(&mut pane);
        let should_auto_layout = match placement {
            TiledPlacement::Swap(prepared) => {
                self.place_in_prepared_layout(pane, prepared, focus)?;
                return Ok(None);
            },
            TiledPlacement::Reserved => {
                self.fill_reserved_layout_slot(pane, pane_id, client_id)?;
                return Ok(None);
            },
            TiledPlacement::Split(anchor, direction) => {
                if let Err((error, mut pane)) = self
                    .tiled_panes
                    .insert_worker_split(anchor, direction, pane)
                {
                    Err::<(), _>(error)
                        .context("split tiled region for incoming pane")
                        .non_fatal();
                    self.attach_pane_tabs_transfer(&mut pane);
                    self.sync_stacked_pane_list_mode();
                    return Ok(Some(pane));
                }
                self.swap_layouts.set_is_tiled_damaged();
                self.sync_stacked_pane_list_mode();
                if let Some(client) = client_id {
                    self.tiled_panes.focus_pane(pane_id, client);
                }
                self.set_should_clear_display_before_rendering();
                return Ok(None);
            },
            TiledPlacement::Grid { auto_layout } => auto_layout,
        };
        if self.is_pending && self.tiled_panes.get_panes().next().is_none() {
            // Later arrivals need usable geometry to split before the initial layout lands.
            pane.set_geom(PaneGeom::from(&self.display_area.get()));
        }
        pane.set_active_at(Instant::now());
        let not_placed = if separate {
            self.tiled_panes.insert_pane_separate(pane_id, pane)
        } else if should_auto_layout {
            // no need to relayout here, we'll do it when reapplying the swap layout
            // below
            self.tiled_panes
                .insert_pane_without_relayout(pane_id, pane, focus)
        } else {
            self.tiled_panes.insert_pane(pane_id, pane, focus)
        };
        if let Some(mut pane) = not_placed {
            self.sync_stacked_pane_list_mode();
            self.attach_pane_tabs_transfer(&mut pane);
            return Ok(Some(pane));
        }
        if !self.is_pending {
            // if this tab is pending, the geometry of the panes inside it (including the one we
            // just added) is provisional - the real one will be assigned when the layout is
            // applied to this tab, and so we do not want to reapply the frames here because
            // doing so would send this transient size to the pane's pty, causing it to receive
            // two resizes in quick succession (this one and the real one) - which some
            // terminal applications (eg. vim) coalesce and thus miss the real one
            self.tiled_panes.reapply_pane_frames();
        }
        self.set_should_clear_display_before_rendering();
        if let Some(client_id) = client_id {
            self.tiled_panes.focus_pane(pane_id, client_id);
        }
        // Wait for the initial layout before applying swap layouts.
        if should_auto_layout && !self.is_pending {
            // only do this if we're already in this layout, otherwise it might be
            // confusing and not what the user intends
            self.swap_layouts.set_is_tiled_damaged(); // we do this so that we won't skip to the
                                                      // next layout
            self.relayout_tiled_panes_for_new_pane(pane_id, focus)?;
        }
        Ok(None)
    }
    /// Move a floating pane into the grid. Whoever embeds it wants to see it there, also if no
    /// `client` is known: a stack that takes it opens on it.
    pub(super) fn embed_floating_pane(
        &mut self,
        id: PaneId,
        client: Option<ClientId>,
    ) -> Result<bool> {
        let Some(placement) = self.placement_to_embed(id, client) else {
            return Ok(false);
        };
        let visible = self.floating_panes.panes_are_visible();
        let focused = self.floating_panes.clients_focused_on(&id);
        let pane = self
            .extract_pane(id, true)
            .context("extract floating pane for embedding")?;
        if let Some(mut pane) =
            self.apply_tiled_placement(pane, id, placement, client.into(), false)?
        {
            self.retain_pane_tabs_transfer(&mut pane);
            self.floating_panes.add_pane(id, pane);
            if visible {
                self.show_floating_panes();
            }
            for client in focused {
                self.floating_panes.focus_pane(id, client);
            }
            return Ok(false);
        }
        Ok(true)
    }

    fn placement_to_embed(
        &mut self,
        id: PaneId,
        client: Option<ClientId>,
    ) -> Option<TiledPlacement> {
        let pane = self.get_pane_with_id(id)?;
        let incoming = LayoutPane::incoming(pane);
        let is_ui = crate::panes::is_ui_pane(pane);
        self.available_tiled_placement(&incoming, is_ui, client)
    }

    fn available_tiled_placement(
        &mut self,
        incoming: &LayoutPane,
        is_ui: bool,
        client: Option<ClientId>,
    ) -> Option<TiledPlacement> {
        let placement = self.tiled_placement(incoming, is_ui, false, false, client.is_none())?;
        if matches!(placement, TiledPlacement::Grid { .. })
            && !self
                .layout_applier(None)
                .has_room_for_tiled_placement(client)
        {
            return None;
        }
        Some(placement)
    }

    fn tiled_stack_placement(
        &mut self,
        incoming: &LayoutPane,
        members: usize,
    ) -> Option<TiledPlacement> {
        if self.auto_layout
            && !self.is_pending
            && !self.swap_layouts.is_tiled_damaged()
            && let Some(swap) = self.prepare_tiled_swap(Some(incoming), Some(members), true, false)
        {
            return Some(TiledPlacement::Swap(swap));
        }
        if let Some(area) = self.tiled_panes.free_area() {
            return (area.rows
                >= yinz_panes::pane::MIN_TERMINAL_HEIGHT + members.saturating_sub(1)
                && area.cols >= yinz_panes::pane::MIN_TERMINAL_WIDTH)
                .then_some(TiledPlacement::Grid { auto_layout: false });
        }
        self.worker_split(members)
            .map(|(anchor, direction)| TiledPlacement::Split(anchor, direction))
    }

    /// Whether [`Self::accept_extracted_pane`] would take a pane arriving with `placement`.
    ///
    /// Asked by callers *before* they take a pane out of its tab, so a refusal leaves the pane
    /// exactly where it was rather than relying on a put-back that cannot restore its old slot in
    /// the source's tiled layout. An overlay is not on a layer and does not tile, so it never runs
    /// out of room.
    pub fn has_room_for_extracted_pane(
        &mut self,
        placement: &ExtractedPanePlacement,
        incoming: &LayoutPane,
        is_ui: bool,
    ) -> bool {
        match placement {
            ExtractedPanePlacement::Overlay(..) => true,
            ExtractedPanePlacement::Floating => {
                self.floating_panes.find_room_for_new_pane().is_some()
            },
            ExtractedPanePlacement::FloatingDefault { min_height } => self
                .floating_panes
                .find_room_for_new_pane()
                .is_some_and(|geometry| geometry.rows.as_usize() >= *min_height),
            ExtractedPanePlacement::Tiled => self
                .available_tiled_placement(incoming, is_ui, None)
                .is_some(),
            ExtractedPanePlacement::TiledStack { members } => {
                self.tiled_stack_placement(incoming, *members).is_some()
            },
        }
    }

    /// Take a pane extracted from another tab, or hand it back if there is no room.
    ///
    /// Keep focus on the destination's current pane, unless the pane has to join the stack that is
    /// in use: the stack opens on it, and the focus goes along. A swap layout can still place a
    /// tiled transfer as a hidden member of a stack list, but it cannot be parked simply for lack
    /// of room.
    pub fn accept_extracted_pane(
        &mut self,
        pane: Box<dyn Pane>,
        placement: ExtractedPanePlacement,
    ) -> AcceptedPane {
        let pane_id = pane.pid();
        match placement {
            ExtractedPanePlacement::Overlay(overlay_placement, carry) => {
                // no room check: an overlay is not on a layer and does not tile, so there is nothing
                // for it to run out of. That is also why this arm cannot return `NoRoom` - only
                // `Accepted` or, if the pty thread is already gone, `LostInAdd`.
                //
                // No geom either: `OverlayPanes::add_pane` resolves the geometry from the
                // coordinates and the destination tab's surface, which is the point of carrying the
                // placement rather than the pane's absolute position across.
                self.add_overlay_pane(pane, pane_id, overlay_placement, carry, false, None)
                    .non_fatal();
            },
            ExtractedPanePlacement::Floating | ExtractedPanePlacement::FloatingDefault { .. } => {
                if !self.has_room_for_extracted_pane(
                    &placement,
                    &LayoutPane::incoming(pane.as_ref()),
                    crate::panes::is_ui_pane(pane.as_ref()),
                ) {
                    return AcceptedPane::NoRoom(pane);
                }
                let keep_geometry = matches!(placement, ExtractedPanePlacement::Floating);
                let floating_pane_coordinates = FloatingPaneCoordinates {
                    x: keep_geometry.then(|| PercentOrFixed::Fixed(pane.x())),
                    y: keep_geometry.then(|| PercentOrFixed::Fixed(pane.y())),
                    width: keep_geometry.then(|| PercentOrFixed::Fixed(pane.cols())),
                    height: keep_geometry.then(|| PercentOrFixed::Fixed(pane.rows())),
                    pinned: Some(pane.current_geom().is_pinned),
                    borderless: Some(pane.borderless()),
                };
                // non_fatal rather than `?`: the only error here comes from `relayout`, which
                // runs after the pane is already in the tab, and the caller must not abort a
                // multi-pane move part-way through
                self.add_floating_pane(pane, pane_id, Some(floating_pane_coordinates), false, None)
                    .non_fatal();
            },
            ExtractedPanePlacement::TiledStack { .. } | ExtractedPanePlacement::Tiled => {
                let prepared = if let ExtractedPanePlacement::TiledStack { members } = placement {
                    self.tiled_stack_placement(&LayoutPane::incoming(pane.as_ref()), members)
                } else {
                    self.available_tiled_placement(
                        &LayoutPane::incoming(pane.as_ref()),
                        crate::panes::is_ui_pane(pane.as_ref()),
                        None,
                    )
                };
                let Some(prepared) = prepared else {
                    return AcceptedPane::NoRoom(pane);
                };
                let focus = NewPaneFocus::Shown;
                match self.apply_tiled_placement(pane, pane_id, prepared, focus, false) {
                    Ok(Some(pane)) => return AcceptedPane::NoRoom(pane),
                    Ok(None) => {
                        if matches!(placement, ExtractedPanePlacement::TiledStack { .. }) {
                            self.agent_tab.reserved_layout_slot = false;
                        }
                    },
                    Err(error) => Err::<(), _>(error).non_fatal(),
                }
            },
        }
        if self.has_pane_with_pid(&pane_id) {
            AcceptedPane::Accepted
        } else {
            // A failed insertion consumed the box, so it cannot be handed back.
            // Say so rather than claim the pane moved.
            AcceptedPane::LostInAdd
        }
    }
    pub fn add_stacked_pane_to_pane_id(
        &mut self,
        pane: Box<dyn Pane>,
        pane_id: PaneId,
        root_pane_id: PaneId,
        should_focus: bool,
    ) -> Result<()> {
        if self.tiled_panes.fullscreen_is_active() {
            self.tiled_panes.unset_fullscreen();
        }
        self.dissolve_stack_lists_for_classic_mutation();
        let focused_member = if should_focus || !self.stacked_pane_list.get() {
            None
        } else {
            let mut members = self.tiled_panes.pane_ids_in_stack_of_pane_id(&root_pane_id);
            members.push(root_pane_id);
            members
                .into_iter()
                .find(|id| self.tiled_panes.pane_id_is_focused(id))
        };
        let not_placed = self
            .tiled_panes
            .add_pane_to_stack_of_pane_id(pane_id, pane, root_pane_id);
        // Keep keyboard focus visible before list conversion suppresses collapsed members.
        if not_placed.is_none()
            && let Some(focused_member) = focused_member
        {
            self.tiled_panes.expand_pane_in_stack(focused_member);
        }
        self.set_should_clear_display_before_rendering();
        // Groupify BEFORE the focus/frame re-application so the just-collapsed
        // in-grid stack member is moved to `suppressed_panes` before
        // `reapply_pane_frames` sends a `resize_pty!` at the 1-row collapsed
        // size. Without this, the shell inside that pane sees two rapid
        // WINCH events (1 row → visible-size rows) and redraws its prompt
        // twice, blanking out the visible rows of previous output.
        self.sync_stacked_pane_list_mode();
        let placed = match not_placed {
            Some(pane) => {
                // Parked rather than dropped, as `add_tiled_pane` parks a pane the grid
                // hands back: a pane nothing renders is recoverable, a pane nothing holds
                // is a process with no owner. `park_new_pane`, because this one still has
                // the geometry `build_pane` gave it.
                log::error!(
                    "No room in the stack of {root_pane_id:?} for pane {pane_id:?}, hiding it instead"
                );
                self.park_new_pane(pane)
            },
            None => {
                if should_focus {
                    self.tiled_panes.expand_pane_in_stack(pane_id);
                }
                Ok(())
            },
        };
        self.swap_layouts.set_is_tiled_damaged();
        placed
    }
    pub fn add_stacked_pane_to_active_pane(
        &mut self,
        pane: Box<dyn Pane>,
        pane_id: PaneId,
        client_id: ClientId,
        should_focus: bool,
    ) -> Result<()> {
        if self.tiled_panes.fullscreen_is_active() {
            self.tiled_panes.unset_fullscreen();
        }
        self.dissolve_stack_lists_for_classic_mutation();
        let not_placed = self
            .tiled_panes
            .add_pane_to_stack_of_active_pane(pane_id, pane, client_id);
        // See comment in `add_stacked_pane_to_pane_id` — groupify before
        // focusing so the collapsed member is suppressed before
        // `reapply_pane_frames` fires its intermediate `resize_pty!`.
        self.sync_stacked_pane_list_mode();
        let placed = match not_placed {
            Some(pane) => {
                // Parked rather than dropped; see `add_stacked_pane_to_pane_id`.
                log::error!(
                    "No room in the stack of client {client_id}'s active pane for pane {pane_id:?}, hiding it instead"
                );
                self.park_new_pane(pane)
            },
            None => {
                if should_focus {
                    self.tiled_panes.focus_pane(pane_id, client_id);
                }
                Ok(())
            },
        };
        self.swap_layouts.set_is_tiled_damaged();
        placed
    }
    /// Returns whether the pane accepted a command for PTY respawn.
    pub fn rerun_terminal_pane_with_id(
        &mut self,
        terminal_pane_id: TerminalId,
        completion_tx: Option<NotificationEnd>,
    ) -> bool {
        let pane_id = PaneId::Terminal(terminal_pane_id);
        yinz_bus::route::answer_after(|| {
            let terminal = self
                .get_terminal_mut(pane_id)
                .with_context(|| format!("Terminal pane {terminal_pane_id} not found"))?;
            let command = terminal.rerun().with_context(|| {
                if terminal.is_held() {
                    terminal.restart_error().unwrap_or_else(|| {
                        format!("Cannot rerun held terminal pane {terminal_pane_id}")
                    })
                } else {
                    format!("Terminal pane {terminal_pane_id} is still running")
                }
            })?;
            self.pids_waiting_resize.insert(terminal_pane_id);
            // Queued by the run whose screen this erased. Its queries must not be
            // answered to the next one either.
            self.pending_vte_events.remove(&terminal_pane_id);
            self.senders
                .send_to_pty(PtyInstruction::ReRunCommandInPane(
                    pane_id,
                    command,
                    completion_tx,
                ))
                .with_context(|| format!("Failed to request a rerun in pane {terminal_pane_id}"))
        })
        .to_log()
        .is_ok()
    }
    /// Run a *different* command in an existing command pane, reusing its pane id. When the
    /// pane's current command is still running — which includes the window between the
    /// command's exit event reaching its originating plugin and the screen processing the
    /// pane's hold — the replacement is stashed and started by `hold_pane` (last write wins).
    /// Returns true only when the pane accepted a command for PTY respawn.
    pub fn run_command_in_pane_with_id(
        &mut self,
        terminal_pane_id: TerminalId,
        run_command: RunCommand,
        keep_scrollback: bool,
    ) -> bool {
        let pane_id = PaneId::Terminal(terminal_pane_id);
        if keep_scrollback
            && self
                .get_terminal(pane_id)
                .is_some_and(|term| term.is_held())
        {
            // The transcript that is kept includes what is still queued.
            self.flush_pending_vte_events(terminal_pane_id).non_fatal();
        }
        match self.get_pane_with_id_mut(pane_id) {
            Some(pane) => {
                if let Some(command_to_run) = pane
                    .terminal_mut()
                    .and_then(|term| term.respawn(Some(run_command.clone()), keep_scrollback))
                {
                    self.pending_command_respawns.remove(&pane_id);
                    self.pids_waiting_resize.insert(terminal_pane_id);
                    self.pending_vte_events.remove(&terminal_pane_id);
                    let _ = self.senders.send_to_pty(PtyInstruction::ReRunCommandInPane(
                        pane_id,
                        command_to_run,
                        None,
                    ));
                    return true;
                } else {
                    self.pending_command_respawns
                        .insert(pane_id, (run_command, keep_scrollback));
                }
            },
            None => {
                log::error!(
                    "Failed to find terminal pane with id {} to run a command in",
                    terminal_pane_id
                );
            },
        }
        false
    }

    /// Take the suppressed panes that leave with a closing tab. Output queued while one was
    /// scrolled is keyed by this tab, so it goes into the pane's grid first.
    pub fn extract_suppressed_panes(&mut self) -> SuppressedPanes {
        let leaving: Vec<TerminalId> = self
            .suppressed_panes
            .keys()
            .filter(|id| !self.stack_list_of_member.contains_key(id))
            .filter_map(|id| match id {
                PaneId::Terminal(pid) => Some(*pid),
                PaneId::Plugin(_) => None,
            })
            .collect();
        for pid in leaving {
            self.flush_pending_vte_events(pid).non_fatal();
        }
        let stack_list_members = &self.stack_list_of_member;
        self.suppressed_panes
            .extract_if(|key, _| !stack_list_members.contains_key(key))
            .collect()
    }
    pub fn add_suppressed_panes(&mut self, mut suppressed_panes: SuppressedPanes) {
        for (pane_id, suppressed_pane) in suppressed_panes.drain() {
            self.suppressed_panes.insert(pane_id, suppressed_pane);
        }
    }
}
