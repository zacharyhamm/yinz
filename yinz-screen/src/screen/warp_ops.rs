use yinz_runtime::errors::prelude::*;
use yinz_types::internal_ids::SessionName;
use yinz_types::internal_ids::SupervisorId;
use yinz_types::internal_ids::TabId;
use yinz_types::internal_ids::TerminalId;

use super::{LayoutPurpose, PreparedTabWarp, Screen, ScreenInstruction, WarpAddress};
use crate::os_input_output::ReleasedPane;
use crate::panes::{NewPaneFocus, PaneId};
use crate::plugins::PluginInstruction;
use crate::pty::{
    held_command_on_exit, terminal_exit_instruction, AdoptedPane, AdoptedTabPanes,
    AdoptedTabTerminal, ClientTabIndexOrPaneId, PtyInstruction,
};
use crate::session_layout_metadata::PaneLayoutMetadata;
use crate::tab::Pane;
use crate::ClientId;
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Instant;
use yinz_bus::screen::NewPaneRequest;
use yinz_bus::warp::ReleasedPaneForWarp;
use yinz_session::warped_tab::layout_for_warped_tab;
use yinz_types::input::command::RunCommand;
use yinz_types::input::layout::Run;
use yinz_types::session_manifest::PaneLayoutManifest;
use {
    yinz_types::data::NewPanePlacement, yinz_types::data::RemotePaneHandoff,
    yinz_types::data::WarpPlacement, yinz_types::data::WarpedPane, yinz_types::data::WarpedTab,
};

/// What Screen keeps back from a tab warp's budget for its own work.
///
/// Once the pty thread reports the release, this thread still has to serialize
/// every pane in the tab — up to 32 MiB of scrollback across the lot, see
/// [`Screen::warp_budget_per_pane`] — build the payload and close the tab, all
/// before the caller's `recv_timeout` fires. Handing the pty thread the caller's
/// whole deadline would mean a release that finished exactly on time still
/// answered too late, and a tab released into a channel nobody is reading is the
/// one outcome this feature must never produce.
///
/// Generous rather than measured: the cost of reserving too much is a warp
/// refused a little early, and the cost of reserving too little is a tab full of
/// orphaned processes.
pub(super) const TAB_WARP_SCREEN_RESERVE: std::time::Duration =
    std::time::Duration::from_millis(1500);

/// The single-pane version of [`TAB_WARP_SCREEN_RESERVE`], and smaller for the
/// obvious reason: one pane's scrollback is capped at
/// [`Screen::WARP_CONTENTS_BUDGET`] rather than a whole tab's worth.
pub(super) const PANE_WARP_SCREEN_RESERVE: std::time::Duration =
    std::time::Duration::from_millis(500);

pub(super) struct PendingTabClaim {
    claim: String,
    terminals: Vec<(TerminalId, bool)>,
    placed: crossbeam::channel::Sender<Result<()>>,
    hold: Option<yinz_bus::warp::PaneWarpHold>,
}

pub(super) struct GroupPlacement {
    placement: WarpPlacement,
    target: Option<TabId>,
    client: ClientId,
    response: Option<crossbeam::channel::Sender<Result<()>>>,
    // Keeps the source session open through tab removal and the ownership reply.
    _hold: Option<yinz_bus::warp::PaneWarpHold>,
}

impl PreparedTabWarp {
    pub(super) fn capture_pane_metadata(&mut self, tab: &crate::tab::Tab) {
        let maps = self
            .tiled_layout
            .warp_slots_mut()
            .into_iter()
            .map(|layout| (&mut layout.metadata, &mut layout.pane_tabs))
            .chain(
                self.floating_layout
                    .iter_mut()
                    .map(|layout| (&mut layout.metadata, &mut layout.pane_tabs)),
            );
        for ((metadata, pane_tabs), &id) in maps.zip(&self.slots) {
            if let Some(pane) = tab.get_pane_with_id(id) {
                *pane_tabs = tab.pane_tabs_layout_for_warp(pane);
                if pane.tooltip_owner().is_some() {
                    if let Some(tabs) = pane_tabs {
                        *metadata = std::mem::take(&mut tabs.tabs[tabs.active].metadata);
                    }
                } else {
                    metadata.clone_from(pane.metadata());
                }
            }
        }
    }
}

impl GroupPlacement {
    fn finish(self, result: Result<()>) -> Result<()> {
        if let Some(response) = self.response {
            let _ = response.send(result);
            Ok(())
        } else {
            result
        }
    }
}

impl super::WarpController {
    pub(super) fn queue_group_placement(
        &mut self,
        tab: TabId,
        placement: WarpPlacement,
        target: Option<TabId>,
        client: ClientId,
        response: Option<crossbeam::channel::Sender<Result<()>>>,
        hold: Option<yinz_bus::warp::PaneWarpHold>,
    ) {
        self.pending_group_placements.insert(
            tab,
            GroupPlacement {
                placement,
                target,
                client,
                response,
                _hold: hold,
            },
        );
    }

    fn take_group_placement(&mut self, tab: TabId) -> Option<GroupPlacement> {
        self.pending_group_placements.remove(&tab)
    }

    pub(super) fn metadata_write_blocked(&self, pane: PaneId) -> bool {
        if let PaneId::Terminal(id) = pane
            && self
                .pending_warps
                .get(&id)
                .is_some_and(|(warp, _)| !warp.supports_metadata)
        {
            return true;
        }
        self.pending_tab_warps
            .values()
            .map(|(_, prepared, _)| prepared)
            .chain(
                self.pending_pane_groups
                    .values()
                    .map(|(_, prepared, _)| prepared),
            )
            .any(|warp| !warp.supports_metadata && warp.slots.contains(&pane))
    }

    pub(super) fn has_in_flight_work(&self) -> bool {
        !self.pending_warps.is_empty()
            || !self.pending_tab_warps.is_empty()
            || !self.pending_pane_groups.is_empty()
            || !self.pending_group_placements.is_empty()
            || self.in_flight_pane_warps != 0
            || !self.pending_tab_adoptions.is_empty()
            || !self.pending_warp_relationships.is_empty()
    }

    pub(super) fn retain_destination_groups(
        &mut self,
        groups: &std::collections::BTreeMap<u32, super::tab_groups::TabGroup>,
    ) {
        self.warped_tab_groups
            .retain(|_, id| groups.contains_key(id));
    }

    pub(super) fn cancel_tab(&mut self, tab_id: TabId) {
        // An adopted group whose tab closes before its layout applied is never
        // placed. Dropping the entry releases its warp hold.
        if let Some(GroupPlacement {
            response: Some(response),
            ..
        }) = self.take_group_placement(tab_id)
        {
            let _ = response.send(Err(anyhow!(
                "the tab for the adopted panes closed before they were placed"
            )));
        }
        if let Some(response) = self.pending_tab_adoptions.remove(&tab_id) {
            let _ = response.send(Err(anyhow!("the adopted tab closed before placement")));
        }
        self.pending_warp_relationships.remove(&tab_id);
        self.tabs_awaiting_pane.remove(&tab_id);
    }

    /// The pane's `NewPane` is being handled: whatever comes of it, no tab waits for it now.
    pub(super) fn pane_arrived(&mut self, pane: PaneId) {
        self.tabs_awaiting_pane
            .retain(|_, awaited| *awaited != pane);
    }

    pub(super) fn complete_tab_adoption(&mut self, tab_id: TabId) {
        if let Some(response) = self.pending_tab_adoptions.remove(&tab_id) {
            let _ = response.send(Ok(()));
        }
    }

    pub(super) fn reject_layout(&mut self, tab_id: TabId, retained: bool, message: &str) {
        let group_receipt = self
            .take_group_placement(tab_id)
            .and_then(|group| group.response);
        self.pending_warp_relationships.remove(&tab_id);
        let tab_receipt = self.pending_tab_adoptions.remove(&tab_id);
        for receipt in group_receipt.into_iter().chain(tab_receipt) {
            let _ = receipt.send(if retained {
                Ok(())
            } else {
                Err(anyhow!(message.to_owned()))
            });
        }
    }
}

impl Screen {
    /// A transfer can be cancelled before PTY receives NewTab, or while ApplyLayout
    /// is already on its way back. In both cases only PTY can safely release the
    /// supervisors and tell the source that it may take them back.
    pub(super) fn cancel_pending_adoption(&mut self, id: TabId) {
        let Some(claim) = self.warp.pending_tab_claims.remove(&id) else {
            return;
        };
        self.warp.pending_tab_adoptions.remove(&id);
        self.warp.take_group_placement(id);
        self.warp.pending_warp_relationships.remove(&id);
        for &(terminal_id, _) in &claim.terminals {
            let pane = PaneId::Terminal(terminal_id);
            self.agents.discard_staged_transfer(pane);
            // Discard replay bytes already queued behind a cancelled ApplyLayout.
            self.core.destroyed_panes.insert(pane);
        }
        self.core
            .bus
            .senders
            .send_to_pty(PtyInstruction::GiveBackAdoptedTab {
                claim: Some(claim.claim),
                terminals: claim.terminals,
                reason: "the adopted tab closed or failed before placement".into(),
                placed: claim.placed,
                hold: claim.hold,
            })
            .context("return cancelled tab adoption")
            .non_fatal();
    }

    pub(super) fn restore_held_pane(
        &mut self,
        id: PaneId,
        held: &yinz_types::data::HeldTerminal,
    ) -> bool {
        for tab in self.core.tabs.values_mut() {
            if let Some(terminal) = tab.get_terminal_mut(id) {
                if let Some(app) = &held.app {
                    terminal.set_app(app.clone());
                    return true;
                }
                // Reinstating a held snapshot preserves its agent identity across the hold.
                let agent = terminal.agent_info().cloned();
                terminal.hold(held.exit_status, held.first_run, held.command.clone());
                // SessionEnd can leave a restartable command without an agent handoff.
                if agent.is_none() && !held.launch_settings.is_empty() {
                    terminal.set_launch_settings(held.launch_settings.clone());
                }
                terminal.set_agent_info(agent);
                return true;
            }
        }
        false
    }

    // Freeze input for every affected pane until the release reply is processed.
    // Screen owns held state: a restart already accepted takes the supervisor path.
    fn prepare_held_warp(
        &mut self,
        ids: &[TerminalId],
        supported: bool,
    ) -> Result<HashMap<TerminalId, yinz_types::data::HeldTerminal>, String> {
        let mut held = HashMap::new();
        for id in ids {
            if let Some(pane) = self
                .core
                .tabs
                .values()
                .find_map(|tab| tab.get_pane_with_id(PaneId::Terminal(*id)))
                && let Some(state) = pane.terminal().and_then(|term| term.held_for_warp())
            {
                if !supported {
                    return Err(format!("terminal_{id} ({:?}, held): destination does not support held terminal transfers", pane.current_title()));
                }
                held.insert(*id, state);
            }
        }
        for id in ids {
            for tab in self.core.tabs.values_mut() {
                if let Some(term) = tab.get_terminal_mut(PaneId::Terminal(*id)) {
                    term.set_warp_pending(true);
                }
            }
        }
        Ok(held)
    }

    fn warp_failure(&self, id: TerminalId, reason: String) -> String {
        let pane = self
            .core
            .tabs
            .values()
            .find_map(|tab| tab.get_pane_with_id(PaneId::Terminal(id)));
        match pane {
            Some(pane) => format!(
                "terminal_{id} ({:?}, {}): {reason}",
                pane.current_title(),
                if pane.terminal().is_some_and(|term| term.is_held()) {
                    "held"
                } else {
                    "live"
                }
            ),
            None => format!("terminal_{id}: {reason}"),
        }
    }

    fn validate_held_release(&self, id: TerminalId, released: &ReleasedPane) -> Result<(), String> {
        if let ReleasedPane::Held(held) = released {
            let current = self
                .core
                .tabs
                .values()
                .find_map(|tab| tab.get_terminal(PaneId::Terminal(id)))
                .and_then(|pane| pane.held_for_warp());
            if current.as_ref() != Some(held) {
                return Err(
                    self.warp_failure(id, "held state changed during transfer; retry".into())
                );
            }
        }
        Ok(())
    }

    // Run after transfer handling: only surviving held panes can resume here. Live panes
    // keep their queued replacements until normal exit handling fires their hooks.
    fn finish_held_warp(&mut self, ids: impl IntoIterator<Item = TerminalId>) {
        for id in ids {
            let pane_id = PaneId::Terminal(id);
            let pending = self.tab_containing_pane_mut(pane_id).and_then(|tab| {
                if let Some(pane) = tab.get_pane_with_id_mut(pane_id) {
                    if let Some(term) = pane.terminal_mut() {
                        term.set_warp_pending(false);
                    }
                    if pane.terminal().is_some_and(|term| term.is_held()) {
                        return tab.take_pending_respawn(pane_id);
                    }
                }
                None
            });
            if let Some((command, keep_scrollback)) = pending {
                self.run_command_in_pane_with_id(id, command, keep_scrollback);
            }
        }
    }

    /// The pty thread has released a tab's panes for a warp (a whole tab, or a companion group
    /// that was asked for as one): hand them to the caller still waiting, or strand them
    /// visibly if nobody is.
    pub(super) fn tab_released_for_warp(
        &mut self,
        tab_index: TabId,
        released: Vec<(TerminalId, Result<ReleasedPaneForWarp, String>)>,
    ) {
        let terminal_ids: Vec<_> = released.iter().map(|(id, _)| *id).collect();
        // Asked before the tab is taken apart rather than after.
        // `take_released_tab_for_warp` is what closes the tab, so a
        // caller found to be gone on the far side of it has already
        // cost this session the whole tab, with every process in it
        // running unwatched and a log line as the only record. A caller
        // whose deadline has passed — less the reserve this thread
        // needs, which is what the stored instant already is — is a
        // caller that has stopped waiting, so the tab stays where it
        // is and its panes are held and told why — visible, and
        // recoverable — below.
        if let Some((parked, prepared, deadline)) = self.warp.pending_pane_groups.remove(&tab_index)
        {
            if Instant::now() < deadline {
                let result = self
                    .take_released_tab_for_warp(Some(&parked.hold), tab_index, released, prepared)
                    .map(|group| {
                        Box::new(yinz_types::data::WarpedPane {
                            agent_tracking: None,
                            held: None,
                            group: Some(group),
                            ..Default::default()
                        })
                    });
                self.answer_parked_pane_warp(parked, result);
            } else {
                for (terminal_id, released) in released {
                    if let Ok(released) = released {
                        if matches!(released.pane, ReleasedPane::Held(_)) {
                            continue;
                        }
                        self.core
                            .bus
                            .senders
                            .send_to_pty(PtyInstruction::StrandPaneAfterWarp {
                                terminal_id,
                                run_command: released.run_command,
                                why: "pane group transfer timed out".into(),
                                recovery: Some(released.pane.recovery_command()),
                            })
                            .non_fatal();
                    }
                }
            }
            self.finish_held_warp(terminal_ids);
            return;
        }
        let still_waiting = match self.warp.pending_tab_warps.remove(&tab_index) {
            Some((_, _, deadline)) if Instant::now() >= deadline => None,
            other => other,
        };
        if let Some((response_channel, prepared, _)) = still_waiting {
            let hold = self.warp.start_warp(&self.core.bus.senders);
            let result = self
                .take_released_tab_for_warp(Some(&hold), tab_index, released, prepared)
                .map(|payload| (payload, hold));
            if let Err(crossbeam::channel::SendError(Ok((payload, _hold)))) =
                response_channel.send(result)
            {
                // The caller timed out between asking and being
                // answered. The tab is out of this session by now and
                // every process in it is running unwatched.
                log::error!(
                    "tab {tab_index} was released for a warp nobody was waiting on; its \
                 panes are still running and can be recovered with: {}",
                    payload
                        .tiled_panes
                        .iter()
                        .chain(payload.floating_panes.iter())
                        .map(crate::warp::recovery_command)
                        .collect::<Vec<_>>()
                        .join("; ")
                );
            }
        } else {
            // Nobody is waiting — the caller gave up, or left too
            // little time to serialize the tab in — which means the
            // supervisors have been released with no one to hand them
            // to. The tab is still on screen and every pane in it is
            // now talking to nothing, so saying where the processes
            // went in the log is not enough — each pane has to say it
            // too, or the user is left with a tab that looks alive and
            // answers nothing.
            log::error!(
                "tab {tab_index} was released for a warp nobody was waiting on any \
             more; the tab was kept, and its panes are still running and can be \
             recovered with `yinz pty-host adopt <id>`"
            );
            for (terminal_id, released) in released {
                if let Ok(released) = released {
                    if matches!(released.pane, ReleasedPane::Held(_)) {
                        continue;
                    }
                    self.core
                        .bus
                        .senders
                        .send_to_pty(PtyInstruction::StrandPaneAfterWarp {
                            terminal_id,
                            run_command: released.run_command,
                            why: "this tab was moved to another session, but nothing took it"
                                .to_owned(),
                            recovery: Some(released.pane.recovery_command()),
                        })
                        .non_fatal();
                }
            }
        }
        self.finish_held_warp(terminal_ids);
    }

    fn has_pane_metadata(&self, ids: &[PaneId]) -> bool {
        ids.iter().any(|&id| {
            let Some(tab) = self.tab_containing_pane(id) else {
                return false;
            };
            tab.get_pane_with_id(id).is_some_and(|pane| {
                !pane.metadata().is_empty()
                    || pane.pending_pane_tabs_layout().is_some_and(|layout| {
                        layout.tabs.iter().any(|slot| !slot.metadata.is_empty())
                    })
                    || pane.pane_tabs().is_some_and(|info| {
                        info.tabs.iter().any(|slot| {
                            !slot.descriptor.metadata.is_empty()
                                || slot
                                    .pane_id()
                                    .and_then(|id| tab.get_pane_with_id(id))
                                    .is_some_and(|p| !p.metadata().is_empty())
                        })
                    })
            })
        })
    }

    /// Starts a tab warp: refuses it outright if it cannot proceed, otherwise asks the pty thread
    /// to release every pane in the tab and parks the caller's channel until
    /// `TabReleasedForWarp` answers it.
    pub(super) fn warp_tab(
        &mut self,
        supports_companions: bool,
        supports_held: bool,
        supports_tracking: bool,
        supports_metadata: bool,
        tab_id: Option<TabId>,
        client_id: ClientId,
        response_channel: crossbeam::channel::Sender<
            Result<yinz_bus::warp::ReleasedTabWarp, String>,
        >,
        deadline: Instant,
    ) -> Result<()> {
        // Every check that can fail happens before the pty thread is
        // asked for anything, so a tab whose warp is going to be refused
        // stays exactly where it was.
        match self.check_tab_can_be_warped(tab_id, client_id) {
            Ok((tab_index, terminal_ids, mut prepared)) => {
                // A session update takes them along, so the shared check does not refuse them.
                let panes = terminal_ids.iter().map(|id| PaneId::Terminal(*id));
                if let Err(reason) = self.refuse_app_panes(panes) {
                    let _ = response_channel.send(Err(reason));
                    return Ok(());
                }
                prepared.supports_metadata = supports_metadata;
                if !supports_metadata && self.has_pane_metadata(&prepared.slots) {
                    let _ = response_channel
                        .send(Err("destination does not support pane metadata".into()));
                    return Ok(());
                }

                if prepared.relationships.is_some() && !supports_companions {
                    let _ = response_channel.send(Err(
                        "destination does not support companion pane transfers".into(),
                    ));
                    return Ok(());
                }
                if self.warp.pending_pane_groups.contains_key(&tab_index)
                    || self.warp.pending_tab_warps.contains_key(&tab_index)
                {
                    let _ = response_channel
                        .send(Err("this tab already has a warp in progress".into()));
                    return Ok(());
                }
                // The caller's deadline less what this thread will
                // need afterwards: `take_released_tab_for_warp`
                // serializes every pane's scrollback, and a release
                // that used the whole budget would leave no time to do
                // it in. `checked_sub` for the reason given in
                // `WarpPane` above. One number for both the pty thread
                // and the check in `TabReleasedForWarp`: a release
                // that lands inside the reserve is one this thread can
                // no longer serialize in time, however punctual the
                // pty thread was.
                let deadline = deadline
                    .checked_sub(TAB_WARP_SCREEN_RESERVE)
                    .unwrap_or_else(Instant::now);
                if !supports_tracking
                    && terminal_ids.iter().any(|id| {
                        self.get_pane_info(PaneId::Terminal(*id))
                            .is_some_and(|info| info.process.agent.is_some())
                    })
                {
                    let _ = response_channel.send(Err(
                        "destination does not support agent tracking transfers".into(),
                    ));
                    return Ok(());
                }
                let held = match self.prepare_held_warp(&terminal_ids, supports_held) {
                    Ok(held) => held,
                    Err(reason) => {
                        let _ = response_channel.send(Err(reason));
                        return Ok(());
                    },
                };
                self.warp
                    .pending_tab_warps
                    .insert(tab_index, (response_channel, prepared, deadline));
                self.core
                    .bus
                    .senders
                    .send_to_pty(PtyInstruction::ReleaseTerminalsForWarp {
                        held,
                        tab_index,
                        terminal_ids,
                        deadline,
                    })?;
            },
            Err(e) => {
                let _ = response_channel.send(Err(e));
            },
        }
        Ok(())
    }

    /// The pty thread has released a pane for a warp: hand it to the caller still waiting for
    /// it, or strand it visibly if nobody is.
    pub(super) fn pane_released_for_warp(
        &mut self,
        terminal_id: TerminalId,
        released: Result<ReleasedPaneForWarp, String>,
    ) {
        // Asked before the pane is taken apart, exactly as
        // `TabReleasedForWarp` asks below and for the same reason:
        // `take_released_pane_for_warp` is what closes the pane, so a
        // caller found to be gone on the far side of it has already
        // cost the user the pane, with its process running unwatched
        // and a log line as the only record. A caller past its
        // deadline has stopped waiting; the pane stays where it is,
        // held and told why.
        let still_waiting = match self.warp.pending_warps.remove(&terminal_id) {
            Some((_, deadline)) if Instant::now() >= deadline => None,
            other => other,
        };
        if let Some((parked, _)) = still_waiting {
            let result =
                self.take_released_pane_for_warp(Some(&parked.hold), terminal_id, released);
            self.answer_parked_pane_warp(parked, result);
        } else {
            // Nobody is waiting, which means the supervisor has been
            // released with no one to hand it to. The pane is still
            // on screen and now talking to nothing, so it has to say
            // so itself — a log line alone leaves the user with a pane
            // that looks alive and answers nothing. A release that
            // *failed* was already stranded by the pty thread, with
            // the failure as its reason.
            log::error!(
                "pane {terminal_id} was released for a warp nobody was waiting on; it is \
             still running and can be recovered with `yinz pty-host adopt <id>`"
            );
            if let Ok(released) = released
                && !matches!(released.pane, ReleasedPane::Held(_))
            {
                self.core
                    .bus
                    .senders
                    .send_to_pty(PtyInstruction::StrandPaneAfterWarp {
                        terminal_id,
                        run_command: released.run_command,
                        why: "this pane was moved to another session, but nothing took it"
                            .to_owned(),
                        recovery: Some(released.pane.recovery_command()),
                    })
                    .non_fatal();
            }
        }
        self.finish_held_warp([terminal_id]);
    }

    /// Hand a released pane to the caller that parked the warp, along with its hold.
    ///
    /// The caller can time out between asking and being answered. The pane is out of
    /// its tab by then, so it is taken back here rather than left running unwatched,
    /// and the hold goes with it so the session stays open until it is placed.
    fn answer_parked_pane_warp(
        &mut self,
        parked: super::ParkedPaneWarp,
        result: Result<Box<WarpedPane>, String>,
    ) {
        let super::ParkedPaneWarp {
            response_channel,
            hold,
            placement,
            client_id,
            ..
        } = parked;
        let Some((payload, hold)) = response_channel.answer(result.map(|payload| (payload, hold)))
        else {
            return;
        };
        log::error!(
            "a pane was released for a warp nobody was waiting on; taking it back. If that \
             fails, recover it with `{}`",
            crate::warp::recovery_command(&payload)
        );
        let (response_channel, _) = crossbeam::channel::unbounded();
        let (placed, _) = crossbeam::channel::unbounded();
        self.core
            .bus
            .senders
            .send_to_pty(PtyInstruction::AdoptTerminal {
                payload,
                placement,
                client_id,
                response_channel,
                hold: Some(hold),
                placed,
            })
            .context("failed to take back an unclaimed pane")
            .non_fatal();
    }

    /// Park a pane warp's caller, holding the session open until the warp resolves.
    fn park_pane_warp(
        &mut self,
        response_channel: yinz_bus::warp::PaneWarpReply,
        placement: WarpPlacement,
        client_id: ClientId,
        supports_metadata: bool,
    ) -> super::ParkedPaneWarp {
        self.warp.park_pane_warp(
            &self.core.bus.senders,
            response_channel,
            placement,
            client_id,
            supports_metadata,
        )
    }

    /// Starts a pane warp: refuses it outright if it cannot proceed, otherwise asks the pty
    /// thread to release the pane (or, for a companion group, every pane in it) and parks the
    /// caller's channel until `PaneReleasedForWarp` / `TabReleasedForWarp` answers it.
    pub(super) fn warp_pane(
        &mut self,
        supports_companions: bool,
        supports_held: bool,
        supports_tracking: bool,
        supports_metadata: bool,
        pane_id: Option<PaneId>,
        to_session: SessionName,
        placement: WarpPlacement,
        client_id: ClientId,
        response_channel: yinz_bus::warp::PaneWarpReply,
        deadline: Instant,
    ) -> Result<()> {
        // Every check that can fail happens before the pty thread is asked
        // for anything: a warp that is going to be refused must leave the
        // pane exactly where it was.
        match self.prepare_pane_group(pane_id, client_id) {
            Ok(Some((tab_index, terminal_ids, mut prepared))) => {
                prepared.supports_metadata = supports_metadata;
                if !supports_metadata && self.has_pane_metadata(&prepared.slots) {
                    let _ = response_channel
                        .answer(Err("destination does not support pane metadata".into()));
                    return Ok(());
                }

                if !supports_companions {
                    let _ = response_channel.answer(Err(
                        "destination does not support companion pane transfers".into(),
                    ));
                    return Ok(());
                }
                if self.warp.pending_pane_groups.contains_key(&tab_index)
                    || self.warp.pending_tab_warps.contains_key(&tab_index)
                {
                    let _ = response_channel
                        .answer(Err("this tab already has a warp in progress".into()));
                    return Ok(());
                }
                let deadline = deadline
                    .checked_sub(TAB_WARP_SCREEN_RESERVE)
                    .unwrap_or_else(Instant::now);
                if !supports_tracking
                    && terminal_ids.iter().any(|id| {
                        self.get_pane_info(PaneId::Terminal(*id))
                            .is_some_and(|info| info.process.agent.is_some())
                    })
                {
                    let _ = response_channel.answer(Err(
                        "destination does not support agent tracking transfers".into(),
                    ));
                    return Ok(());
                }
                let held = match self.prepare_held_warp(&terminal_ids, supports_held) {
                    Ok(held) => held,
                    Err(reason) => {
                        let _ = response_channel.answer(Err(reason));
                        return Ok(());
                    },
                };
                let parked =
                    self.park_pane_warp(response_channel, placement, client_id, supports_metadata);
                self.warp
                    .pending_pane_groups
                    .insert(tab_index, (parked, prepared, deadline));
                self.core
                    .bus
                    .senders
                    .send_to_pty(PtyInstruction::ReleaseTerminalsForWarp {
                        held,
                        tab_index,
                        terminal_ids,
                        deadline,
                    })?;
                return Ok(());
            },
            Err(e) => {
                let _ = response_channel.answer(Err(e));
                return Ok(());
            },
            Ok(None) => {},
        }
        match self.check_pane_can_be_warped(pane_id, client_id) {
            Ok(terminal_id) => {
                if !supports_metadata && self.has_pane_metadata(&[PaneId::Terminal(terminal_id)]) {
                    let _ = response_channel
                        .answer(Err("destination does not support pane metadata".into()));
                    return Ok(());
                }

                // Minus what this thread needs to serialize the pane
                // once the release lands, so the answer still beats
                // the caller's clock. `checked_sub` because `Instant -
                // Duration` panics rather than saturating, and a panic
                // here would take the screen thread with it; a deadline
                // that has already passed is the honest answer for a
                // caller with nothing left to spend. The same instant
                // is what `PaneReleasedForWarp` checks before it starts
                // that serialization, for the same reason.
                let deadline = deadline
                    .checked_sub(PANE_WARP_SCREEN_RESERVE)
                    .unwrap_or_else(Instant::now);
                if !supports_tracking
                    && self
                        .get_pane_info(PaneId::Terminal(terminal_id))
                        .is_some_and(|info| info.process.agent.is_some())
                {
                    let _ = response_channel.answer(Err(
                        "destination does not support agent tracking transfers".into(),
                    ));
                    return Ok(());
                }
                let held = match self.prepare_held_warp(&[terminal_id], supports_held) {
                    Ok(held) => held,
                    Err(reason) => {
                        let _ = response_channel.answer(Err(reason));
                        return Ok(());
                    },
                };
                let parked =
                    self.park_pane_warp(response_channel, placement, client_id, supports_metadata);
                self.warp
                    .pending_warps
                    .insert(terminal_id, (parked, deadline));
                self.core
                    .bus
                    .senders
                    .send_to_pty(PtyInstruction::ReleaseTerminalForWarp {
                        held: held.get(&terminal_id).cloned(),
                        terminal_id,
                        to_session,
                        placement,
                        client_id,
                        deadline,
                    })?;
            },
            Err(e) => {
                let _ = response_channel.answer(Err(e));
            },
        }
        Ok(())
    }

    fn notify_warp_departure(&mut self, pane_id: PaneId) {
        self.sync_nested_guest_fullscreen_state();
        if let PaneId::Terminal(terminal) = pane_id
            && let Some(gate) = self.core.bus.senders.launches.gate(terminal)
        {
            gate.departed();
        }
        self.invalidate_agent_lifecycle(pane_id, "warped");
        self.agents.forget_launch(pane_id);
        self.forget_pane_close_guards(pane_id);
        self.core
            .bus
            .senders
            .send_to_plugin(PluginInstruction::Update(vec![(
                None,
                None,
                yinz_types::data::Event::PaneClosed(pane_id),
            )]))
            .non_fatal();
        self.notify_pane_closed_to_subscribers(pane_id);
    }

    pub(super) fn finish_warp_group(
        &mut self,
        tab_id: TabId,
        slots: &[PaneId],
        relationships: &yinz_types::data::WarpRelationships,
    ) -> Result<()> {
        use crate::tab::{AcceptedPane, ExtractedPanePlacement, SuppressedPane};
        let Some(group) = self.warp.take_group_placement(tab_id) else {
            return Ok(());
        };
        let (placement, target, client_id) = (group.placement, group.target, group.client);
        let result = (|| {
            if placement == WarpPlacement::NewTab {
                return Ok(());
            }
            let Some(target) = target.filter(|id| self.core.tabs.contains_key(id)) else {
                return Ok(());
            };
            let root_stack = relationships
                .stacks
                .iter()
                .find(|stack| stack.selected == 0);
            let placement = if placement == WarpPlacement::Floating {
                // Headers, padding, bottom frame, and at least one content row.
                let min_height = root_stack.map_or(0, |stack| stack.members.len() + 3);
                ExtractedPanePlacement::FloatingDefault { min_height }
            } else if let Some(stack) = root_stack {
                ExtractedPanePlacement::TiledStack {
                    members: stack.members.len(),
                }
            } else {
                ExtractedPanePlacement::Tiled
            };
            let root_id = *slots.first().context("missing adopted group root")?;
            if !self
                .core
                .tabs
                .get(&tab_id)
                .is_some_and(|tab| tab.has_pane_with_pid(&root_id))
            {
                return Err(anyhow!("missing adopted group root"));
            }
            if !self.destination_has_room_for_pane(tab_id, root_id, target, &placement) {
                // Its layout and relationships are already installed in the adopted tab.
                return Ok(());
            }
            let source = self
                .core
                .tabs
                .get_mut(&tab_id)
                .context("missing adopted group tab")?;
            let mut panes = source.extract_warp_panes(slots).into_iter();
            let root = panes.next().context("missing adopted group root")?;
            let destination = self
                .core
                .tabs
                .get_mut(&target)
                .context("missing warp destination")?;
            match destination.accept_extracted_pane(root, placement) {
                AcceptedPane::Accepted => {},
                AcceptedPane::NoRoom(root) => {
                    let source = self
                        .core
                        .tabs
                        .get_mut(&tab_id)
                        .context("missing group recovery tab")?;
                    source.add_tiled_pane(root, slots[0], true, NewPaneFocus::Client(client_id))?;
                    source.add_suppressed_panes(
                        panes
                            .map(|pane| {
                                (
                                    pane.pid(),
                                    SuppressedPane {
                                        pane,
                                        restored_by: None,
                                    },
                                )
                            })
                            .collect(),
                    );
                    source.restore_warp_relationships(slots, relationships)?;
                    // Retaining the adopted group is success; the source must not roll it back.
                    return Ok(());
                },
                AcceptedPane::LostInAdd => {
                    return Err(anyhow!("the destination lost the adopted root pane"))
                },
            }
            destination.add_suppressed_panes(
                panes
                    .map(|pane| {
                        (
                            pane.pid(),
                            SuppressedPane {
                                pane,
                                restored_by: None,
                            },
                        )
                    })
                    .collect(),
            );
            destination.restore_warp_relationships(slots, relationships)?;
            destination.focus_pane_with_id(slots[0], false, false, client_id)?;
            self.close_tab_by_id(tab_id)?;
            if let Some(position) = self.get_tab_position_by_id(target) {
                self.switch_active_tab(position, None, true, client_id)?;
            }
            Ok(())
        })();
        for pane_id in slots {
            let tab_id = self.tab_containing_pane(*pane_id).map(|tab| tab.id());
            self.agents.relocate_launch(*pane_id, tab_id);
        }
        group.finish(result)
    }

    pub(super) fn prepare_pane_group(
        &self,
        pane_id: Option<PaneId>,
        client_id: ClientId,
    ) -> Result<Option<(TabId, Vec<TerminalId>, PreparedTabWarp)>, String> {
        let pane_id = pane_id
            .or_else(|| self.active_pane_id(client_id))
            .ok_or_else(|| "no pane is focused".to_owned())?;
        let (tab_id, tab) = self
            .core
            .tabs
            .iter()
            .find(|(_, tab)| tab.get_pane_with_id(pane_id).is_some())
            .ok_or_else(|| format!("there is no pane {pane_id:?} in this session"))?;
        let ids = tab.warp_pane_ids(Some(pane_id))?;
        self.refuse_app_panes(ids.iter().copied())?;
        if ids.iter().any(|id| {
            tab.get_pane_with_id(*id)
                .is_some_and(|p| p.tooltip_owner().is_some() || tab.owned_tooltip_slot(p).is_some())
        }) {
            return Err("A compact tooltip cannot leave its attachment".into());
        }
        if ids.len() == 1 && matches!(pane_id, PaneId::Terminal(_)) {
            return Ok(None);
        }
        let mut slots = vec![pane_id];
        slots.extend(ids.into_iter().filter(|id| *id != pane_id));
        let root = tab
            .get_pane_with_id(pane_id)
            .ok_or_else(|| "warp root vanished".to_owned())?;
        let tiled_layout = yinz_types::input::layout::TiledPaneLayout {
            run: root.invoked_with().clone(),
            name: carried_caption(root),
            borderless: Some(root.borderless()),
            ..Default::default()
        };
        let floating_layout = slots
            .iter()
            .skip(1)
            .map(|id| {
                let pane = tab
                    .get_pane_with_id(*id)
                    .ok_or_else(|| "warp companion vanished".to_owned())?;
                Ok(yinz_types::input::layout::FloatingPaneLayout {
                    run: pane.invoked_with().clone(),
                    name: carried_caption(pane),
                    borderless: Some(pane.borderless()),
                    ..Default::default()
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        let relationships = tab.warp_relationships(&slots);
        relationships.validate(slots.len())?;
        let terminals = |panes: &[PaneId]| {
            panes
                .iter()
                .copied()
                .filter(|id| matches!(id, PaneId::Terminal(_)))
                .collect::<Vec<_>>()
        };
        let terminal_ids = slots
            .iter()
            .filter_map(|id| {
                if let PaneId::Terminal(id) = id {
                    Some(*id)
                } else {
                    None
                }
            })
            .collect();
        Ok(Some((
            *tab_id,
            terminal_ids,
            PreparedTabWarp {
                supports_metadata: true,
                name: None,
                user_named: false,
                tiled_layout,
                floating_layout,
                tiled_panes: terminals(&slots[..1]),
                floating_panes: terminals(&slots[1..]),
                hide_floating_panes: true,
                relationships: Some(relationships),
                slots,
                pane_group: true,
            },
        )))
    }

    /// Roughly 200 columns of styled text over a few thousand lines. Well inside
    /// `MAX_IPC_FRAME_LEN`, and far past what anyone reads back.
    pub(super) const WARP_CONTENTS_BUDGET: usize = 4 * 1024 * 1024;

    /// What one pane of a warped tab may spend on its scrollback.
    ///
    /// A whole tab travels in a single frame, so the per-pane budget cannot also
    /// be the whole budget: sixteen panes at 4 MiB each would be exactly
    /// `MAX_IPC_FRAME_LEN`, and the seventeenth would make the frame
    /// unsendable — losing the tab at the last step, after every supervisor had
    /// already been released. Sharing a fixed allowance out means a tab of any
    /// size fits, and only the scrollback gets shorter.
    pub(super) fn warp_budget_per_pane(panes: usize) -> usize {
        /// Half of `MAX_IPC_FRAME_LEN`, leaving the layout, the titles and
        /// protobuf's own framing somewhere to live.
        const WARP_TAB_BUDGET: usize = 32 * 1024 * 1024;

        (WARP_TAB_BUDGET / panes.max(1)).min(Self::WARP_CONTENTS_BUDGET)
    }

    #[cfg(test)]
    pub(super) fn fit_to_budget(contents: String, budget: usize) -> String {
        yinz_terminal::agent_theme::fit_legacy_contents(contents, budget)
    }

    /// Check the ordinary terminal path after companion-group preparation.
    /// Hidden IDs are rejected here too, before asking the pty thread to release.
    pub(super) fn check_pane_can_be_warped(
        &mut self,
        pane_id: Option<PaneId>,
        client_id: ClientId,
    ) -> Result<TerminalId, String> {
        let pane_id = match pane_id {
            Some(pane_id) => pane_id,
            None => self
                .active_pane_id(client_id)
                .ok_or_else(|| "no pane is focused".to_owned())?,
        };
        let terminal_id = match pane_id {
            PaneId::Terminal(terminal_id) => terminal_id,
            PaneId::Plugin(_) => {
                return Err(
                    "this is a plugin pane; it has no process, so there is nothing to move"
                        .to_owned(),
                );
            },
        };

        let tab = self
            .core
            .tabs
            .values()
            .find(|tab| tab.get_pane_with_id(pane_id).is_some())
            .ok_or_else(|| format!("there is no pane {terminal_id} in this session"))?;
        tab.warp_pane_ids(Some(pane_id))?;
        if self.warp.pending_warps.contains_key(&terminal_id) {
            return Err("this pane already has a warp in progress".into());
        }
        Ok(terminal_id)
    }

    /// How a released pane says where its process can be picked up.
    ///
    /// The one thing a `WarpedPane` cannot get from the tab. A local supervisor
    /// that never bound a socket has no address to hand out — but the pty
    /// thread's pre-flight check has already refused that pane before releasing
    /// anything, so reaching the refusal below means something changed between
    /// the check and the release. It is kept as the backstop for that, not as
    /// the place the case is expected to be caught.
    ///
    /// The check has no remote counterpart — a broker is reached by ssh and a
    /// token, and a pane the broker confirmed it released is reachable by
    /// definition.
    pub(super) fn warp_address(released: ReleasedPane) -> Result<WarpAddress, String> {
        match released {
            ReleasedPane::Held(held) => Ok(WarpAddress {
                held: Some(held),
                ..Default::default()
            }),
            ReleasedPane::Local(local) => {
                let Some(control_socket) = local.control_socket else {
                    // No address to hand out. The pty thread refuses this before
                    // releasing anything, so a pane that gets here has already
                    // been cut loose and has been told so in its own scrollback;
                    // there is nothing left for this branch to do but say why.
                    return Err(format!(
                        "the supervisor for this pane ({}) never bound a socket, so no other \
                         session can reach it — this usually means the runtime directory path \
                         is too long",
                        local.host_id
                    ));
                };
                Ok(WarpAddress {
                    held: None,
                    host_id: local.host_id,
                    control_socket,
                    remote: None,
                })
            },
            ReleasedPane::Remote(remote) => Ok(WarpAddress {
                held: None,
                // Both empty on purpose rather than filled with something
                // plausible: they name a local supervisor socket, and reading
                // them for a remote pane is a mistake `remote` being `Some` is
                // there to catch.
                host_id: SupervisorId::default(),
                control_socket: PathBuf::new(),
                remote: Some(RemotePaneHandoff {
                    host: remote.host,
                    pane_token: remote.pane_token,
                    received: remote.received,
                    cmd: remote.cmd,
                }),
            }),
        }
    }

    pub(super) fn untracked_launch_settings(
        terminal: Option<&dyn yinz_panes::pane::TerminalPaneOps>,
        held: Option<&yinz_types::data::HeldTerminal>,
    ) -> yinz_types::agent::AgentSettings {
        // HoldPane can arrive after a live release request, leaving no held payload.
        terminal
            .filter(|term| term.agent_info().is_none() && held.is_none())
            .map(|term| term.launch_settings().clone())
            .unwrap_or_default()
    }

    /// Serialize an ordinary pane after its reader has stopped. Companion groups
    /// use the batch path below, including during rollback.
    pub(super) fn take_released_pane_for_warp(
        &mut self,
        hold: Option<&yinz_bus::warp::PaneWarpHold>,
        terminal_id: TerminalId,
        released: Result<ReleasedPaneForWarp, String>,
    ) -> Result<Box<WarpedPane>, String> {
        let released = released.map_err(|reason| self.warp_failure(terminal_id, reason))?;
        self.validate_held_release(terminal_id, &released.pane)?;
        let address = Self::warp_address(released.pane)?;
        let pane_id = PaneId::Terminal(terminal_id);
        let agent_input = self.warped_agent_input(pane_id);
        let agent_tracking = self.capture_agent_tracking(pane_id);
        let tab = self
            .core
            .tabs
            .values_mut()
            .find(|tab| tab.get_pane_with_id(pane_id).is_some())
            .ok_or_else(|| {
                format!("pane {terminal_id} vanished while its supervisor was being released")
            })?;
        let pane = tab
            .get_pane_with_id(pane_id)
            .ok_or_else(|| "warp pane vanished".to_owned())?;
        let (contents, agent_theme) = pane
            // Session-save limits must not truncate a live pane being moved. The
            // handoff's byte budget already bounds how much history can travel.
            .terminal()
            .and_then(|term| term.serialize_handoff(Some(0), Self::WARP_CONTENTS_BUDGET))
            .map(|(c, m)| (Some(c), m))
            .unwrap_or_default();
        let (terminal_state, terminal_state_warning) =
            capture_terminal_for_warp(pane, Self::WARP_CONTENTS_BUDGET);
        let payload = Box::new(WarpedPane {
            metadata: pane.metadata().clone(),
            terminal_state,
            terminal_state_warning,
            recovery_output: vec![],
            agent_theme,
            launch_settings: Self::untracked_launch_settings(
                pane.terminal(),
                address.held.as_ref(),
            ),
            held: address.held,
            group: None,
            host_id: address.host_id,
            control_socket: address.control_socket,
            remote: address.remote,
            title: carried_caption(pane),
            caption: default_caption(pane),
            contents,
            borderless: pane.borderless(),
            bracketed_paste: pane
                .terminal()
                .is_some_and(|term| term.supports_bracketed_paste()),
            agent_input,
            agent_tracking,
            agent: pane.terminal().and_then(|term| term.agent_info()).cloned(),
        });
        if let Some(hold) = hold {
            let bytes = yinz_types::data::pane_metadata_bytes(&payload.metadata)?;
            self.warp.released_metadata_bytes.insert(hold.id(), bytes);
        }
        let removed = tab.extract_warp_panes(&[pane_id]);
        if !removed.is_empty() {
            self.refresh_agent_worktrees();
        }
        for pane in removed {
            if payload.held.is_some() {
                self.core
                    .bus
                    .senders
                    .send_to_pty(PtyInstruction::CloseDepartedPane(pane.pid()))
                    .non_fatal();
            }
            self.notify_warp_departure(pane.pid());
        }
        self.clear_nested_guest(pane_id);
        Ok(payload)
    }

    /// Work out how a tab would be moved, so that everything which can fail has
    /// failed before anything is released.
    ///
    /// The arrangement is built *here*, not after the release, and that ordering
    /// is the point: a tab whose supervisors had already been let go by the time
    /// something failed would be left on screen with nothing attached to it. Not
    /// every tiling is a layout — see `tiled_layout_from_panegeoms_lossy` — but
    /// that is approximated rather than refused, so what is left to fail here is
    /// the checks above. Only the two things that genuinely cannot be known yet
    /// are left for later: which socket each supervisor ended up on, and what was
    /// on each pane's screen once its reader had stopped.
    ///
    /// `tab_index` is a **stable tab id**, not a display position — `self.core.tabs` is
    /// keyed by id, and the focused-tab default below reads `active_tab_ids`. The
    /// name is historical; a caller that hands over a position addresses whichever
    /// tab owns that number as an id, which diverges the moment a tab closes.
    pub(super) fn check_tab_can_be_warped(
        &mut self,
        tab_index: Option<TabId>,
        client_id: ClientId,
    ) -> Result<(TabId, Vec<TerminalId>, PreparedTabWarp), String> {
        let tab_index = match tab_index {
            Some(tab_index) => tab_index,
            None => self
                .core
                .active_tab_ids
                .get(&client_id)
                .copied()
                .ok_or_else(|| "no tab is focused".to_owned())?,
        };
        let tab = self
            .core
            .tabs
            .get(&tab_index)
            .ok_or_else(|| format!("there is no tab {tab_index} in this session"))?;

        let mut transfer_ids = tab.warp_pane_ids(None)?;
        transfer_ids.retain(|id| {
            tab.get_pane_with_id(*id)
                .is_none_or(|p| p.tooltip_owner().is_none())
        });
        let name = Some(tab.name().to_owned()).filter(|name| !name.is_empty());
        let user_named = tab.is_user_named();
        let viewport = tab.size();
        // Contents are left out: the reader tasks are still running, so anything
        // serialized now would be missing whatever arrives between here and the
        // release. They are read again in `take_released_tab_for_warp`, by which
        // time the screen has stopped changing.
        let super::TabLayoutPanes {
            tiled,
            floating,
            hide_floating_panes,
            ..
        } = self.tab_panes_for_layout(tab_index, tab, false, LayoutPurpose::Warp);
        if transfer_ids.is_empty() && tiled.is_empty() && floating.is_empty() {
            return Err("this tab has no panes to move".into());
        }
        let manifests =
            |panes: &[(PaneId, PaneLayoutMetadata)]| -> Vec<(PaneId, PaneLayoutManifest)> {
                panes
                    .iter()
                    .map(|(pane_id, pane)| {
                        let mut manifest: PaneLayoutManifest = pane.clone().into();
                        // More than the manifest's own `custom_title`, which is
                        // all a *layout* should pin down: a warp is moving the
                        // pane the user is looking at, so a title its program set
                        // arrives too. See `carried_caption` for what stays behind.
                        manifest.title = tab
                            .get_pane_with_id(*pane_id)
                            .filter(|p| p.tooltip_owner().is_none())
                            .and_then(carried_caption)
                            .or(manifest.title);
                        (*pane_id, manifest)
                    })
                    .collect()
            };
        let tiled = manifests(&tiled);
        let floating = manifests(&floating);

        let mut arrangement = layout_for_warped_tab(
            &tiled
                .iter()
                .map(|(_, pane)| pane.clone())
                .collect::<Vec<_>>(),
            &floating
                .iter()
                .map(|(_, pane)| pane.clone())
                .collect::<Vec<_>>(),
            tab.free_tiled_area(),
            viewport,
        )?;
        arrangement.tiled_layout.tab_group = self.tab_group_info(tab_index);

        let mut slots: Vec<PaneId> = arrangement
            .all_tiled_order
            .iter()
            .map(|i| tiled[*i].0)
            .chain(floating.iter().map(|(id, _)| *id))
            .collect();
        let tiled_panes = arrangement
            .tiled_order
            .iter()
            .map(|i| tiled[*i].0)
            .filter(|id| matches!(id, PaneId::Terminal(_)))
            .collect::<Vec<_>>();
        let mut floating_panes = arrangement
            .floating_order
            .iter()
            .map(|i| floating[*i].0)
            .filter(|id| matches!(id, PaneId::Terminal(_)))
            .collect::<Vec<_>>();
        for id in transfer_ids {
            if slots.contains(&id) {
                continue;
            }
            let pane = tab
                .get_pane_with_id(id)
                .ok_or_else(|| format!("missing companion {id:?}"))?;
            arrangement
                .floating_layout
                .push(yinz_types::input::layout::FloatingPaneLayout {
                    name: carried_caption(pane),
                    run: pane.invoked_with().clone(),
                    borderless: Some(pane.borderless()),
                    ..Default::default()
                });
            slots.push(id);
            if matches!(id, PaneId::Terminal(_)) {
                floating_panes.push(id);
            }
        }
        let relationships = tab.warp_relationships(&slots);
        relationships.validate(slots.len())?;
        let relationships = (!relationships.hidden.is_empty() || !relationships.stacks.is_empty())
            .then_some(relationships);

        // Released from the slots rather than from the tab's pane ids, so that the
        // two sets cannot drift apart. `take_released_tab_for_warp` builds the
        // payload by walking the slots, so a terminal released without one would
        // be handed over to nobody — and by then it is too late to say so.
        //
        // Plugin panes have no slot here on purpose. They have no process to hand
        // over, but they do have a `Run::Plugin` in the layout, so the receiving
        // session builds the same tab by starting them afresh.
        let terminal_ids: Vec<TerminalId> = tiled_panes
            .iter()
            .chain(floating_panes.iter())
            .filter_map(|pane_id| match pane_id {
                PaneId::Terminal(terminal_id) => Some(*terminal_id),
                PaneId::Plugin(_) => None,
            })
            .collect();

        Ok((
            tab_index,
            terminal_ids,
            PreparedTabWarp {
                supports_metadata: true,
                relationships,
                slots,
                pane_group: false,
                name,
                user_named,
                tiled_layout: arrangement.tiled_layout,
                floating_layout: arrangement.floating_layout,
                tiled_panes,
                floating_panes,
                hide_floating_panes,
            },
        ))
    }

    /// Fill in what only the release could tell us, and take the tab out of this
    /// session.
    ///
    /// Everything fallible about the *arrangement* was settled in
    /// `check_tab_can_be_warped`, before any supervisor was let go. What is left
    /// here genuinely could not have been done earlier: which socket each
    /// supervisor ended up on, and what each pane's screen finally said — which
    /// is only reliable now, because the release means the reader tasks are gone
    /// and everything they emitted is already queued ahead of this.
    ///
    /// Closing the tab is the other careful part. `close_tab_by_id` ends by
    /// telling the pty thread to close whatever panes are left, which would
    /// SIGHUP every child; taking the panes out first leaves it nothing to kill.
    /// A session's only tab stays, emptied, until `hold` drops: closing it ends the
    /// session, and a tab that the destination refuses comes back to this one.
    pub(super) fn take_released_tab_for_warp(
        &mut self,
        hold: Option<&yinz_bus::warp::PaneWarpHold>,
        tab_index: TabId,
        released: Vec<(TerminalId, Result<ReleasedPaneForWarp, String>)>,
        mut prepared: PreparedTabWarp,
    ) -> Result<Box<WarpedTab>, String> {
        // PTY release failures already strand every detached peer. Check those first
        // so a concurrent held-state change does not send duplicate recovery notices.
        for (terminal_id, result) in &released {
            if let Err(reason) = result {
                return Err(self.warp_failure(*terminal_id, reason.clone()));
            }
        }
        for (terminal_id, result) in &released {
            if let Ok(pane) = result
                && let Err(reason) = self.validate_held_release(*terminal_id, &pane.pane)
            {
                // Keep every release address until validation finishes: live peers
                // before and after this held pane have already been detached.
                for (terminal_id, result) in &released {
                    if let Ok(released) = result
                        && !matches!(released.pane, ReleasedPane::Held(_))
                    {
                        self.core
                            .bus
                            .senders
                            .send_to_pty(PtyInstruction::StrandPaneAfterWarp {
                                terminal_id: *terminal_id,
                                run_command: released.run_command.clone(),
                                why: reason.clone(),
                                recovery: Some(released.pane.recovery_command()),
                            })
                            .non_fatal();
                    }
                }
                return Err(reason);
            }
        }
        let mut addresses: HashMap<TerminalId, WarpAddress> = HashMap::new();
        for (terminal_id, released) in released {
            // The refusal `warp_address` can produce is worded for one pane, and
            // a tab is refused whole for it. Reaching it at all means the pty
            // thread's pre-flight check passed and the release then failed, in
            // which case that thread has already told every pane in the tab what
            // happened to it — this is the reason travelling back to the caller,
            // not the pane's only account of itself.
            let released = released.map_err(|reason| self.warp_failure(terminal_id, reason))?;
            addresses.insert(terminal_id, Self::warp_address(released.pane)?);
        }

        // The budget is shared out only now, because only now is it known how
        // many panes are sharing it.
        let budget =
            Self::warp_budget_per_pane(prepared.tiled_panes.len() + prepared.floating_panes.len());
        let tracking: HashMap<_, _> = prepared
            .tiled_panes
            .iter()
            .chain(&prepared.floating_panes)
            .map(|id| {
                (
                    *id,
                    (
                        self.warped_agent_input(*id),
                        self.capture_agent_tracking(*id),
                    ),
                )
            })
            .collect();
        let tab = self
            .core
            .tabs
            .get(&tab_index)
            .ok_or_else(|| format!("tab {tab_index} vanished while it was being released"))?;
        prepared.capture_pane_metadata(tab);
        let warped_pane = |pane_id: &PaneId| {
            // A plugin pane has no process and so no address; it rides along as
            // its `Run::Plugin` layout node and starts afresh in the same slot.
            let address = match pane_id {
                PaneId::Terminal(terminal_id) => addresses.get(terminal_id).cloned(),
                PaneId::Plugin(_) => None,
            }
            .unwrap_or_default();
            let (contents, agent_theme) = tab
                .get_terminal(*pane_id)
                .and_then(|p| p.serialize_handoff(Some(0), budget))
                .map(|(c, m)| (Some(c), m))
                .unwrap_or_default();
            let (terminal_state, terminal_state_warning) = tab
                .get_pane_with_id(*pane_id)
                .map(|pane| capture_terminal_for_warp(pane, budget))
                .unwrap_or_default();
            WarpedPane {
                // Whole tabs carry pane metadata in their layout.
                metadata: Default::default(),
                terminal_state,
                terminal_state_warning,
                recovery_output: vec![],
                agent_theme,
                launch_settings: Self::untracked_launch_settings(
                    tab.get_terminal(*pane_id),
                    address.held.as_ref(),
                ),
                held: address.held,
                group: None,
                host_id: address.host_id,
                control_socket: address.control_socket,
                remote: address.remote,
                // A tab's titles and borders ride in its layout, which is what
                // the receiving session reads when it builds the panes. Repeating
                // them here would be a second answer to the same question. A
                // default caption cannot ride there: a layout's name is explicit.
                title: None,
                caption: tab.get_pane_with_id(*pane_id).and_then(default_caption),
                bracketed_paste: tab
                    .get_terminal(*pane_id)
                    .is_some_and(|term| term.supports_bracketed_paste()),
                agent_input: tracking.get(pane_id).and_then(|(input, _)| input.clone()),
                agent_tracking: tracking
                    .get(pane_id)
                    .and_then(|(_, tracking)| tracking.clone()),
                borderless: false,
                // Not gated on `serialize_pane_viewport`: that option governs
                // automatic session serialization, and a warp is something the
                // user asked for by name.
                contents,
                agent: tab
                    .get_terminal(*pane_id)
                    .and_then(|pane| pane.agent_info().cloned()),
            }
        };
        let tiled_panes: Vec<WarpedPane> = prepared.tiled_panes.iter().map(warped_pane).collect();
        let floating_panes: Vec<WarpedPane> =
            prepared.floating_panes.iter().map(warped_pane).collect();

        let tab = self
            .core
            .tabs
            .get_mut(&tab_index)
            .ok_or_else(|| "warp tab disappeared".to_owned())?;
        if let Some(hold) = hold {
            let bytes = yinz_types::input::layout::layout_metadata_bytes(
                &prepared.tiled_layout,
                &prepared.floating_layout,
            )?;
            self.warp.released_metadata_bytes.insert(hold.id(), bytes);
        }
        // Extraction takes parked pane-tab children too. Remember their IDs for host teardown.
        let local_tooltips =
            (!prepared.pane_group).then(|| tab.owned_tooltips().collect::<Vec<_>>());
        let removed = tab.extract_warp_panes(&prepared.slots);
        // Whole-tab departure reconciles once, after relocating surviving overlays.
        if prepared.pane_group && !removed.is_empty() {
            self.refresh_agent_worktrees();
        }
        for pane in removed {
            let id = pane.pid();
            if matches!(id, PaneId::Terminal(t) if addresses.get(&t).is_some_and(|a| a.held.is_some()))
            {
                self.core
                    .bus
                    .senders
                    .send_to_pty(PtyInstruction::CloseDepartedPane(id))
                    .non_fatal();
            }
            self.notify_warp_departure(id);
            if let PaneId::Plugin(plugin_id) = id {
                self.drop_quit_notice(plugin_id);
                self.core
                    .bus
                    .senders
                    .send_to_pty(PtyInstruction::ClosePane(id, None))
                    .non_fatal();
            }
            self.clear_nested_guest(id);
        }
        if let Some(local) = local_tooltips {
            for (id, _) in local {
                // A remaining mounted tooltip leaves with its container. Detaching just
                // the child would start a sibling load in the departing tab.
                let pane = PaneId::Plugin(id);
                if self.core.tabs[&tab_index].pane_tabs_of(pane).is_some() {
                    self.close_pane_unchecked(pane, None);
                    continue;
                }
                self.remove_plugin_pane_quietly(id);
                self.unload_paneless_plugin(id);
            }
            if hold.is_some() && self.core.tabs.len() == 1 {
                self.empty_tab(tab_index);
                self.refresh_agent_worktrees();
            } else {
                self.empty_and_close_tab(tab_index);
            }
        }

        Ok(Box::new(WarpedTab {
            source_instance_id: (!prepared.pane_group).then(|| self.core.instance_id.to_string()),
            relationships: prepared.relationships,
            name: prepared.name,
            user_named: prepared.user_named,
            tiled_layout: prepared.tiled_layout,
            floating_layout: prepared.floating_layout,
            tiled_panes,
            floating_panes,
            hide_floating_panes: prepared.hide_floating_panes,
        }))
    }

    /// Take a warped tab's own panes out of it and then close it.
    ///
    /// `close_tab_by_id` ends by telling the pty thread to close whatever panes
    /// are left, which for a warped tab would kill the processes that are the
    /// whole point of moving it. Emptying the tab first leaves that instruction
    /// with nothing to act on.
    ///
    /// The tab's own panes, which is not the same as `get_all_pane_ids`: that also
    /// reports the suppressed *plugin* panes and the overlays, and closing one
    /// would take it away from the whole session rather than from this tab.
    /// `close_tab_by_id` already knows to re-home both. The suppressed panes that do have to go are the
    /// hidden members of the tab's stack lists — they are travelling, and being
    /// re-homed would leave them in another tab with their supervisors handed away.
    pub(super) fn empty_and_close_tab(&mut self, tab_index: TabId) {
        self.empty_tab(tab_index);
        self.close_tab_by_id(tab_index).non_fatal();
        if self.core.deferred_tab_closes.contains(&tab_index) {
            // Teardown will publish again after relocation. Until then this tab
            // is still visible, with the released panes already removed.
            self.refresh_agent_worktrees();
        }
    }

    fn empty_tab(&mut self, tab_index: TabId) {
        let mut emptied = vec![];
        if let Some(tab) = self.core.tabs.get_mut(&tab_index) {
            // Hidden stack-list members first: closing a list's *visible* member
            // promotes a hidden one into the grid, so sweeping the tiled panes
            // while members were still parked would keep handing the sweep panes
            // it had already passed. `close_pane` routes each one through
            // `close_stack_list_member`, which does the list's bookkeeping and,
            // like the rest of this function, tells the pty thread nothing.
            let hidden_members: Vec<PaneId> = tab
                .suppressed_stack_list_members()
                .map(|(pane_id, _)| *pane_id)
                .collect();
            for pane_id in hidden_members {
                tab.close_pane(pane_id, false, None);
                emptied.push(pane_id);
            }
            // Only what was released, which is what the tiled and floating slots were built from.
            // An overlay has no slot and so was never handed over (see
            // `Tab::tiled_and_floating_pane_ids`); taking it out here would remove it from the tab
            // before `close_tab_by_id` could see it, and that is the one thing that knows what to
            // do with one. Left where it is, it is re-homed into a surviving tab
            // (`Screen::move_overlay_panes_from_closed_tab`) - which is right for a warp too: an
            // overlay is a local plugin instance with no process to hand over, so it stays in this
            // session rather than travelling with the tab.
            for pane_id in tab.tiled_and_floating_pane_ids() {
                tab.close_pane(pane_id, false, None);
                emptied.push(pane_id);
            }
        }
        for pane_id in emptied {
            if let PaneId::Plugin(plugin_id) = pane_id {
                self.drop_quit_notice(plugin_id);
            }
            self.clear_nested_guest(pane_id);
        }
    }

    /// Whether the session is ending because other sessions took all that ran in it. What its
    /// save describes then runs on there, and restoring it would start a second copy.
    ///
    /// A hidden terminal that ends with the session runs nowhere else, so the save stays for it.
    /// With serialization off the save is not this session's own, and stays as well.
    pub(super) fn moved_away(&self) -> bool {
        self.core.session_serialization
            && self.warp.in_flight_pane_warps == 0
            && self.warp.departures_delivered == Some(true)
            && !self
                .core
                .tabs
                .values()
                .flat_map(|tab| tab.get_all_pane_ids())
                .any(|id| matches!(id, PaneId::Terminal(_)))
    }

    /// Give an adopted supervisor a pane in this session.
    ///
    /// Deliberately expressed as the ordinary pane-creation instructions rather
    /// than by building a `TerminalPane` here: a pane object is full of
    /// per-session `Rc`s and could never have been carried across anyway, and
    /// `NewPane` already knows how to place one.
    pub(super) fn place_adopted_pane(
        &mut self,
        terminal_id: TerminalId,
        mut payload: WarpedPane,
        placement: WarpPlacement,
        client_id: ClientId,
        cmd: RunCommand,
        buffered: Vec<u8>,
        child_exit_status: Option<Option<i32>>,
        finish: &mut Option<yinz_bus::warp::AdoptedPaneFinish>,
    ) -> Result<()> {
        let err_context = || format!("failed to place adopted pane {terminal_id}");
        let request_redraw = payload.held.is_none() && child_exit_status.is_none();
        let pane_id = PaneId::Terminal(terminal_id);
        let invoked_with = Some(Run::Command(cmd.clone()));
        // A pane whose child is already gone should arrive held, showing its exit
        // status, rather than pretending to run — but only if it would have been
        // held in the session it came from. Otherwise it is closed below, exactly
        // as the supervisor's replayed exit would close it through `quit_cb`.
        // An exited held pane is restored below. Creating it as first-run would install
        // a startup banner that overwrites its transferred scrollback on resize.
        let hold_for_command = match &payload.held {
            Some(held) => held.first_run.then(|| cmd.clone()),
            None => held_command_on_exit(&cmd, child_exit_status),
        };
        let hold = finish.as_ref().and_then(|finish| finish.hold.as_ref());
        let bytes =
            yinz_types::data::pane_metadata_bytes(&payload.metadata).map_err(|e| anyhow!(e))?;
        self.check_metadata_capacity(bytes.saturating_sub(self.warp.rollback_credit(hold)))?;
        let focus_client = match placement {
            WarpPlacement::FocusedTab => self.connected_client_to_act_for(client_id),
            _ => None,
        };
        let opens_tab = placement == WarpPlacement::NewTab;

        let (placement, tab_target) = match placement {
            WarpPlacement::Floating => (
                NewPanePlacement::Floating(None),
                ClientTabIndexOrPaneId::ClientId(client_id),
            ),
            WarpPlacement::FocusedTab => (
                NewPanePlacement::Tiled {
                    direction: None,
                    borderless: Some(payload.borderless),
                },
                match self.tab_a_client_is_looking_at(client_id) {
                    Some(tab_index) => ClientTabIndexOrPaneId::TabIndex(tab_index),
                    None => ClientTabIndexOrPaneId::ClientId(client_id),
                },
            ),
            WarpPlacement::NewTab => {
                let tab_index =
                    self.new_tab_for_adopted_pane(invoked_with.clone(), client_id, true, true)?;
                // The tab's layout and the `NewPane` below reach the screen by different
                // threads, so either can be first.
                if let Some(tab) = self.core.tabs.get_mut(&tab_index) {
                    tab.expect_pane_for_layout_slot();
                }
                (
                    NewPanePlacement::Tiled {
                        direction: None,
                        borderless: Some(payload.borderless),
                    },
                    ClientTabIndexOrPaneId::TabIndex(tab_index),
                )
            },
        };
        if let Some(state) = &payload.terminal_state {
            let tab_id = match &tab_target {
                ClientTabIndexOrPaneId::TabIndex(id) => Some(*id),
                ClientTabIndexOrPaneId::ClientId(client) => {
                    self.tab_a_client_is_looking_at(*client)
                },
                _ => None,
            };
            if let Some(tab) = tab_id.and_then(|id| self.core.tabs.get(&id)) {
                tab.reserve_warp_terminal_state(state)?;
            }
        }
        if payload.agent_tracking.is_some() {
            payload.agent_input = None;
        }
        if let Some(state) = payload.terminal_state.take() {
            self.agents.stage_terminal_state(pane_id, state);
            payload.contents = None;
            payload.agent_theme = None;
        }
        if let Some(hold) = hold {
            self.warp.released_metadata_bytes.remove(&hold.id());
        }
        if !payload.metadata.is_empty() {
            self.warp.staged_metadata.insert(pane_id, payload.metadata);
        }
        self.agents.stage_transfer_identity(
            pane_id,
            (
                payload.agent.take(),
                payload.agent_tracking.take(),
                payload.launch_settings,
            ),
        );
        self.core
            .bus
            .senders
            .send_to_screen(ScreenInstruction::NewPane(Box::new(NewPaneRequest {
                pane_id,
                initial_pane_title: payload.title.clone(),
                hold_for_command,
                invoked_with,
                new_pane_placement: placement,
                start_suppressed: false,
                client_or_tab_index: tab_target,
                completion_tx: None,
                set_blocking: false,
            })))
            .with_context(err_context)?;
        if let (true, ClientTabIndexOrPaneId::TabIndex(tab)) = (opens_tab, tab_target) {
            self.warp.tabs_awaiting_pane.insert(tab, pane_id);
        }
        if let Some(caption) = payload.caption {
            self.core
                .bus
                .senders
                .send_to_screen(ScreenInstruction::SetPaneCaption(pane_id, caption))
                .with_context(err_context)?;
        }

        // Checked straight after `NewPane`, before the replayed exit queued below
        // can close the pane legitimately and make it look unplaced.
        if let Some(finish) = finish.take() {
            self.core
                .bus
                .senders
                .send_to_screen(ScreenInstruction::AdoptedPaneFinished(finish))
                .with_context(err_context)?;
        }

        if let Some(client_id) = focus_client {
            self.core
                .bus
                .senders
                .send_to_screen(ScreenInstruction::FocusPaneWithId(
                    pane_id, false, false, client_id, None,
                ))
                .with_context(err_context)?;
        }

        // The transferred screen first, then whatever the supervisor caught during
        // the hand-off, then live output. `NewPane` is ahead of these on the same
        // channel, and `pending_events_waiting_for_pane` would buffer them anyway.
        let replay = if self.agents.has_staged_terminal(pane_id) {
            buffered
        } else {
            warp_replay_with_theme(
                payload.contents.take(),
                payload.agent_theme.take(),
                payload.bracketed_paste,
                buffered,
            )
        };
        self.core
            .bus
            .senders
            .send_to_screen(ScreenInstruction::PtyBytes(terminal_id, replay))
            .with_context(err_context)?;
        self.core
            .bus
            .senders
            .send_to_screen(ScreenInstruction::WarpReplayFinished(terminal_id))
            .with_context(err_context)?;
        if let Some(exit_status) = child_exit_status {
            let hold_on_close = cmd.hold_on_close;
            let instruction = if let Some(held) = payload.held {
                ScreenInstruction::RestoreHeldPane(
                    pane_id,
                    yinz_types::data::HeldTerminal {
                        command: cmd,
                        ..held
                    },
                )
            } else {
                terminal_exit_instruction(pane_id, exit_status, cmd, hold_on_close)
            };
            self.core
                .bus
                .senders
                .send_to_screen(instruction)
                .with_context(err_context)?;
        }
        if request_redraw {
            if let Some(input) = payload.agent_input {
                self.core
                    .bus
                    .senders
                    .send_to_screen(ScreenInstruction::RestoreWarpedAgentInput(pane_id, input))
                    .with_context(err_context)?;
            }
            self.core
                .bus
                .senders
                .send_to_screen(ScreenInstruction::RequestPaneRedraw(terminal_id))
                .context("failed to request redraw for adopted pane")
                .non_fatal();
        }
        Ok(())
    }

    /// Runs straight after the `NewPane` that `place_adopted_pane` queued. An
    /// adopted terminal that did not get a pane is given back so it can be
    /// adopted again. The warp hold is released only after this check.
    pub(super) fn finish_adopted_pane(&mut self, finish: yinz_bus::warp::AdoptedPaneFinish) {
        let yinz_bus::warp::AdoptedPaneFinish {
            terminal_id,
            recovery,
            held,
            hold: _hold,
            placed,
        } = finish;
        let pane_id = PaneId::Terminal(terminal_id);
        if self
            .core
            .tabs
            .values()
            .any(|tab| tab.get_pane_with_id(pane_id).is_some())
        {
            let _ = placed.send(Ok(()));
            return;
        }
        self.warp.staged_metadata.remove(&pane_id);
        self.agents.discard_staged_transfer(pane_id);
        self.core
            .bus
            .senders
            .send_to_pty(PtyInstruction::GiveBackAdoptedTerminal {
                terminal_id,
                held,
                recovery,
                placed: Some(placed),
            })
            .context("failed to give back an unplaced adopted pane")
            .non_fatal();
    }

    /// A tab of its own for an adopted pane, following `break_pane`'s dance. Also what a
    /// spawned agent pane gets when no tab has room for it (`agent_placement`), which is why
    /// the caller says whether the client follows the pane there.
    ///
    /// When the incoming pane occupies a layout slot, suppress the duplicate template run.
    /// An overlay that leaves the tab without selectable content needs the template shell.
    ///
    /// The client is seated in the tab only when it follows the pane there, as the
    /// `NewTab` arm in `thread_main` does: `apply_layout` moves the client out of its
    /// source tab only on a focus change, so seating it here for an unfocused spawn would
    /// leave it connected to two tabs at once.
    pub(super) fn new_tab_for_adopted_pane(
        &mut self,
        invoked_with: Option<Run>,
        client_id: ClientId,
        should_change_focus_to_new_tab: bool,
        occupies_layout_slot: bool,
    ) -> Result<TabId> {
        let err_context = || "failed to open a tab for an adopted pane".to_string();
        let default_layout = self.core.default_layout.clone();
        let tab_index = self.get_new_tab_id();
        let swap_layouts = (
            default_layout.swap_tiled_layouts.clone(),
            default_layout.swap_floating_layouts.clone(),
        );
        let client_for_tab = should_change_focus_to_new_tab.then_some(client_id);
        self.new_tab(tab_index, swap_layouts, None, client_for_tab)?;
        self.assign_tab_group(tab_index, Some(client_id));
        let (mut tiled_panes_layout, floating_panes_layout) = default_layout.new_tab();
        if occupies_layout_slot {
            tiled_panes_layout.ignore_run_instruction(invoked_with);
        }
        if let Some(tab) = self.core.tabs.get_mut(&tab_index) {
            tab.set_agent_tab_cleanup_allowed(!should_change_focus_to_new_tab);
        }
        let lifetime = self
            .core
            .tabs
            .get(&tab_index)
            .context("missing new agent tab")?
            .agent_tab_lifetime();
        let completion =
            crate::route::NotificationEnd::for_agent_layout(yinz_bus::route::AgentTabPlacement {
                tab_id: tab_index,
                lifetime,
                created: true,
                controller_ref: None,
                stack_controller: None,
            });
        let dispatched = self
            .core
            .bus
            .senders
            .send_to_plugin(PluginInstruction::NewTab(
                None,
                None,
                Some(tiled_panes_layout),
                (!floating_panes_layout.is_empty()).then_some(floating_panes_layout),
                tab_index,
                None,
                false,
                should_change_focus_to_new_tab,
                client_id,
                Some(completion),
            ))
            .with_context(err_context);
        if let Err(error) = dispatched {
            // Nothing was dispatched, so no layout or process can arrive later.
            self.close_tab_by_id(tab_index)
                .context("remove undispatched agent tab")
                .non_fatal();
            return Err(error);
        }
        Ok(tab_index)
    }

    /// Build a tab in this session around supervisors the pty thread has already
    /// adopted.
    ///
    /// Expressed as the ordinary new-tab flow rather than by assembling a `Tab`
    /// here, for the same reason `place_adopted_pane` uses `NewPane`: that flow
    /// already knows how to do all of it. Going out through the plugin thread is
    /// what rebuilds the tab's plugin panes — they arrive as `Run::Plugin` nodes
    /// in the layout and come back with plugin ids attached — and the pty thread
    /// then fills the layout's terminal slots from the queue left for it, rather
    /// than spawning anything.
    ///
    /// The tab's name is set afterwards rather than passed in, because the name
    /// travels with the tab while the layout does not carry one.
    pub(super) fn place_adopted_tab(
        &mut self,
        payload: WarpedTab,
        adopted: AdoptedTabPanes,
        client_id: ClientId,
        is_rollback: bool,
        placement: Option<WarpPlacement>,
        response_channel: Option<crossbeam::channel::Sender<Result<()>>>,
        hold: Option<yinz_bus::warp::PaneWarpHold>,
    ) -> Result<()> {
        self.place_adopted_tab_at(
            payload,
            adopted,
            client_id,
            is_rollback,
            placement,
            response_channel,
            hold,
            None,
        )
    }

    pub(super) fn place_adopted_tab_at(
        &mut self,
        payload: WarpedTab,
        adopted: AdoptedTabPanes,
        client_id: ClientId,
        is_rollback: bool,
        placement: Option<WarpPlacement>,
        response_channel: Option<crossbeam::channel::Sender<Result<()>>>,
        hold: Option<yinz_bus::warp::PaneWarpHold>,
        preserved_id: Option<TabId>,
    ) -> Result<()> {
        let capacity = yinz_types::input::layout::layout_metadata_bytes(
            &payload.tiled_layout,
            &payload.floating_layout,
        )
        .map_err(|e| anyhow!(e))
        .and_then(|bytes| {
            self.check_metadata_capacity(
                bytes.saturating_sub(self.warp.rollback_credit(hold.as_ref())),
            )?;
            Ok(bytes)
        });
        let metadata_bytes = match capacity {
            Ok(bytes) => bytes,
            Err(error) => {
                let Some(placed) = response_channel else {
                    return Err(error);
                };
                let terminals = adopted
                    .tiled
                    .iter()
                    .chain(&adopted.floating)
                    .zip(payload.tiled_panes.iter().chain(&payload.floating_panes))
                    .map(|(adopted, pane)| (adopted.terminal_id, pane.held.is_some()))
                    .collect();
                return self
                    .core
                    .bus
                    .senders
                    .send_to_pty(PtyInstruction::GiveBackAdoptedTab {
                        claim: None,
                        terminals,
                        reason: error.to_string(),
                        placed,
                        hold,
                    })
                    .context("return adopted tab after metadata rejection");
            },
        };
        let target = self.tab_a_client_is_looking_at(client_id);
        let err_context = || "failed to place an adopted tab".to_string();
        let tab_index = preserved_id.unwrap_or_else(|| self.get_new_tab_id());
        anyhow::ensure!(
            !self.core.tabs.contains_key(&tab_index),
            "adopted tab ID {tab_index} is occupied"
        );
        let default_layout = self.core.default_layout.clone();
        let swap_layouts = (
            default_layout.swap_tiled_layouts.clone(),
            default_layout.swap_floating_layouts.clone(),
        );
        let mut tiled_layout = payload.tiled_layout;
        tiled_layout.hide_floating_panes = payload.hide_floating_panes;
        tiled_layout.group_focused = false;
        let source_group = if !is_rollback && placement.is_none() {
            payload
                .source_instance_id
                .zip(tiled_layout.tab_group.as_ref().map(|group| group.id))
        } else {
            None
        };
        if let Some(group) = &mut tiled_layout.tab_group {
            group.name = yinz_types::text::clean_string_from_control_and_linebreak(&group.name);
            // Rollback IDs are local; only the first arrival matches a mutable displayed name.
            if !is_rollback {
                if let Some(id) = source_group
                    .as_ref()
                    .and_then(|source| self.warp.warped_tab_groups.get(source).copied())
                    .or_else(|| {
                        self.core.tab_groups.keys().copied().find(|id| {
                            self.tab_group_name(*id).as_deref() == Some(group.name.as_str())
                        })
                    })
                {
                    group.id = id;
                } else {
                    group.id = u32::try_from(self.core.next_tab_group_id)
                        .context("tab group IDs exhausted")?;
                    self.core.next_tab_group_id += 1;
                }
            }
            if let Some(existing) = self.core.tab_groups.get(&group.id) {
                group.name = existing.name.clone();
            }
        }
        self.new_tab(
            tab_index,
            swap_layouts,
            payload.name.clone(),
            Some(client_id),
        )?;
        if let Some(hold) = &hold {
            self.warp.released_metadata_bytes.remove(&hold.id());
        }
        self.restore_tab_group(tab_index, &tiled_layout);
        if let (Some(source), Some(group)) = (source_group, &tiled_layout.tab_group) {
            self.warp.warped_tab_groups.insert(source, group.id);
        }
        // A name the tab was born with elsewhere is only a fallback here, as it was there;
        // a rename the user made there still holds.
        if let Some(tab) = self.core.tabs.get_mut(&tab_index) {
            tab.reserve_pending_metadata(metadata_bytes);
            tab.set_user_named(payload.user_named);
        }

        if let Some(relationships) = payload.relationships {
            self.warp
                .pending_warp_relationships
                .insert(tab_index, relationships);
        }
        // Claim before dispatch. A previous NewTab for the same numeric ID can
        // still be on its way through the plugin host, so only the matching tab
        // incarnation may collect these terminals.
        let tab = self
            .core
            .tabs
            .get(&tab_index)
            .context("missing adopted tab")?;
        let claim = tab.agent_tab_incarnation().to_owned();
        let mut completion = crate::route::NotificationEnd::detached();
        completion.layout_tab = Some(Box::new(yinz_bus::route::LayoutReservation {
            lifetime: tab.agent_tab_lifetime(),
            adoption: Some(claim.clone()),
        }));
        let terminals = (
            self.adopted_terminals(payload.tiled_panes, adopted.tiled),
            self.adopted_terminals(payload.floating_panes, adopted.floating),
        );
        // Session migration has its own handback protocol. A regular warp
        // must release the claim before the source receives a failed receipt.
        let pending = response_channel.as_ref().map(|placed| PendingTabClaim {
            claim: claim.clone(),
            terminals: terminals
                .0
                .iter()
                .chain(&terminals.1)
                .map(|terminal| (terminal.terminal_id, terminal.held.is_some()))
                .collect(),
            placed: placed.clone(),
            hold: hold.clone(),
        });
        self.core
            .bus
            .senders
            .send_to_pty(PtyInstruction::ClaimAdoptedTab { claim, terminals })
            .with_context(err_context)?;
        if let Some(pending) = pending {
            self.warp.pending_tab_claims.insert(tab_index, pending);
        }
        let dispatched = self
            .core
            .bus
            .senders
            .send_to_plugin(PluginInstruction::NewTab(
                None,
                None,
                Some(tiled_layout),
                Some(payload.floating_layout),
                tab_index,
                None,
                false,
                true,
                client_id,
                Some(completion),
            ))
            .with_context(err_context);
        if let Err(error) = dispatched {
            self.recover_pending_tab(tab_index, None).non_fatal();
            if response_channel.is_some() {
                // GiveBackAdoptedTab owns the response.
                return Ok(());
            }
            return Err(error);
        }

        if let Some(placement) = placement {
            self.warp.queue_group_placement(
                tab_index,
                placement,
                target,
                client_id,
                response_channel,
                hold,
            );
        } else if let Some(response) = response_channel {
            self.warp.pending_tab_adoptions.insert(tab_index, response);
        }

        Ok(())
    }

    /// Pair each pane's transferred screen with the supervisor that was adopted
    /// for it, ready for the pty thread to replay once the tab exists.
    ///
    /// The two lists are in the same order by construction: the pty thread
    /// adopted them in the order they arrived in, and that order is the one the
    /// layout's slots are filled in.
    fn adopted_terminals(
        &mut self,
        panes: Vec<WarpedPane>,
        adopted: Vec<AdoptedPane>,
    ) -> Vec<AdoptedTabTerminal> {
        panes
            .into_iter()
            .zip(adopted)
            .map(|(mut pane, adopted)| {
                if pane.agent_tracking.is_some() {
                    pane.agent_input = None;
                }
                self.agents.stage_transfer_identity(
                    PaneId::Terminal(adopted.terminal_id),
                    (
                        pane.agent.take(),
                        pane.agent_tracking.take(),
                        pane.launch_settings,
                    ),
                );
                // The transferred screen first, then whatever the supervisor
                // caught during the hand-off — the same order a single adopted
                // pane is replayed in, and the same order it happened in.
                let replay = if let Some(state) = pane.terminal_state.take() {
                    self.agents
                        .stage_terminal_state(PaneId::Terminal(adopted.terminal_id), state);
                    adopted.buffered
                } else {
                    warp_replay_with_theme(
                        pane.contents,
                        pane.agent_theme,
                        pane.bracketed_paste,
                        adopted.buffered,
                    )
                };
                AdoptedTabTerminal {
                    agent_input: pane.agent_input,
                    held: pane.held,
                    terminal_id: adopted.terminal_id,
                    cmd: adopted.cmd,
                    agent: pane.agent,
                    child_exit_status: adopted.child_exit_status,
                    caption: pane.caption,
                    replay,
                }
            })
            .collect()
    }
}

/// Restore emulator mode after the screen dump; buffered PTY output is newer and wins.
#[cfg(test)]
pub(super) fn warp_replay(
    contents: Option<String>,
    bracketed_paste: bool,
    buffered: Vec<u8>,
) -> Vec<u8> {
    warp_replay_with_theme(contents, None, bracketed_paste, buffered)
}

fn warp_replay_with_theme(
    contents: Option<String>,
    metadata: Option<yinz_types::agent::theme::AgentThemeHandoff>,
    bracketed_paste: bool,
    buffered: Vec<u8>,
) -> Vec<u8> {
    let mut replay =
        yinz_terminal::agent_theme::handoff_replay(contents.unwrap_or_default(), metadata);
    replay.extend_from_slice(if bracketed_paste {
        b"\x1b[?2004h"
    } else {
        b"\x1b[?2004l"
    });
    replay.extend(buffered);
    replay
}

/// The title a warped pane arrives *named*, when the user or its program gave it one.
///
/// A default - "Pane #3", or the command it runs - is not one: arriving as a name would make it
/// explicit there, and an explicit title is lent to the tab a lone pane sits in, where it
/// outranks the project. A warped tab would wear "Pane #3" instead of the work in it. The
/// default travels as a caption instead ([`default_caption`]).
fn carried_caption(pane: &dyn Pane) -> Option<String> {
    (pane.has_explicit_title() || pane.custom_title().is_some()).then(|| pane.current_title())
}

/// The default caption a terminal pane was wearing, so it arrives captioned the way it was
/// without that caption becoming its name. A stack's members keep their distinct "Pane #N";
/// the receiving session would otherwise number them from where they land, and collide.
///
/// Plugin panes are restarted and caption themselves.
fn default_caption(pane: &dyn Pane) -> Option<String> {
    (matches!(pane.pid(), PaneId::Terminal(_)) && carried_caption(pane).is_none())
        .then(|| pane.current_title())
}

/// Never truncate a semantic document: either the entire state travels or the
/// coordinator reports why it must use the legacy text transfer.
pub(super) fn capture_terminal_for_warp(
    pane: &dyn Pane,
    budget: usize,
) -> (Option<String>, Option<String>) {
    match pane
        .terminal()
        .ok_or_else(|| "this pane has no semantic terminal state".to_owned())
        .and_then(|terminal| terminal.terminal_state())
        .and_then(|state| {
            if state.len() > budget {
                Err(format!(
                    "semantic snapshot exceeds the {budget}-byte transfer budget"
                ))
            } else {
                Ok(state)
            }
        }) {
        Ok(state) => (Some(state), None),
        Err(reason) => (
            None,
            Some(format!(
                "{} ({:?}): {reason}",
                pane.pid(),
                pane.current_title()
            )),
        ),
    }
}

impl crate::screen::WarpController {
    pub(in crate::screen) fn finish_pane_warp(&mut self, id: u64, delivered: bool) {
        self.released_metadata_bytes.remove(&id);
        self.departures_delivered = Some(delivered && self.departures_delivered.unwrap_or(true));
        match self.in_flight_pane_warps.checked_sub(1) {
            Some(remaining) => self.in_flight_pane_warps = remaining,
            None => log::warn!("a pane warp finished that was never started"),
        }
    }
}

impl super::WarpController {
    fn start_warp(
        &mut self,
        senders: &yinz_bus::thread_bus::ThreadSenders,
    ) -> yinz_bus::warp::PaneWarpHold {
        self.in_flight_pane_warps += 1;
        yinz_bus::warp::PaneWarpHold::new(senders.clone())
    }

    fn rollback_credit(&self, hold: Option<&yinz_bus::warp::PaneWarpHold>) -> usize {
        hold.and_then(|hold| self.released_metadata_bytes.get(&hold.id()).copied())
            .unwrap_or(0)
    }

    fn park_pane_warp(
        &mut self,
        senders: &yinz_bus::thread_bus::ThreadSenders,
        response_channel: yinz_bus::warp::PaneWarpReply,
        placement: WarpPlacement,
        client_id: ClientId,
        supports_metadata: bool,
    ) -> super::ParkedPaneWarp {
        super::ParkedPaneWarp {
            supports_metadata,
            response_channel,
            hold: self.start_warp(senders),
            placement,
            client_id,
        }
    }
}
