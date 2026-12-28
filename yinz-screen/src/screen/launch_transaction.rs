use super::Screen;
use yinz_bus::agent_launch::GateState;
use yinz_bus::screen::ScreenInstruction;
use yinz_runtime::errors::prelude::FatalError;
use yinz_tab::tab::Tab;
use yinz_types::{
    agent::{launch::*, SpawnedAgent},
    input::command::RunCommand,
    internal_ids::TerminalId,
    pane_id::PaneId,
    pane_size::TerminalSize,
};

#[cfg(test)]
thread_local! {
    pub(super) static OWNERSHIP_REFRESHES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn refresh_worker_ownership(tab: &mut Tab) {
    #[cfg(test)]
    OWNERSHIP_REFRESHES.set(OWNERSHIP_REFRESHES.get() + 1);
    tab.revalidate_worker_stacks();
}

impl Screen {
    pub(super) fn claim_agent_launch(
        &mut self,
        terminal: TerminalId,
        command: RunCommand,
    ) -> Option<TerminalSize> {
        if let Some(source) = self
            .core
            .managed_reservations
            .get(&terminal)
            .and_then(|reservation| reservation.source.as_ref())
        {
            let source_pane = source.pane_id();
            if self.core.tab_containing_pane(source_pane).is_none()
                || self.core.terminal_source(source_pane).as_ref() != Some(source)
            {
                self.core
                    .bus
                    .senders
                    .launches
                    .gate(terminal)?
                    .revoke(LaunchReason::SourceChanged);
                return None;
            }
        }
        let size = self.validate_launch_slot(terminal).ok()?;
        let gate = self.core.bus.senders.launches.gate(terminal)?;
        let pane_id = PaneId::Terminal(terminal);
        let pane = self
            .tab_containing_pane_mut(pane_id)?
            .get_pane_with_id_mut(pane_id)?;
        let previous = pane.terminal().and_then(|term| term.agent_info()).cloned();
        if let Some(term) = pane.terminal_mut() {
            term.set_launch_command(command, gate.settings.clone());
        }
        let current = pane.terminal().and_then(|term| term.agent_info()).cloned();
        self.fire_agent_state_hooks(pane_id, previous.as_ref(), current.as_ref());
        Some(size)
    }

    pub(super) fn validate_launch_slot(
        &mut self,
        terminal: TerminalId,
    ) -> Result<TerminalSize, LaunchReason> {
        let gate = self
            .core
            .bus
            .senders
            .launches
            .gate(terminal)
            .ok_or(LaunchReason::HistoryUnavailable)?;
        let state = gate.snapshot();
        if let Some(slot) = &state.slot
            && slot.worker_region.is_some()
            && let Some(tab) = self.core.tabs.get_mut(&slot.tab_id)
        {
            refresh_worker_ownership(tab);
        }
        self.check_launch_slot(terminal, state, gate.suppressed)
    }

    fn check_launch_slot(
        &mut self,
        terminal: TerminalId,
        state: GateState,
        suppressed: bool,
    ) -> Result<TerminalSize, LaunchReason> {
        if let Some(reason) = state.revoked {
            return Err(reason);
        }
        let slot = state.slot.ok_or(LaunchReason::PlacementRevoked)?;
        if let Some(reference) = state
            .destination
            .as_ref()
            .and_then(|target| target.controller_ref.as_ref())
        {
            let (pane, tab) = self.resolve_controller_destination(reference)?;
            if Some(pane) != slot.controller || tab != slot.tab_id {
                return Err(LaunchReason::ControllerMoved);
            }
        } else if let Some(controller) = slot.controller {
            let current = self
                .tab_id_containing_pane(controller)
                .ok_or(LaunchReason::ControllerClosed)?;
            if current != slot.tab_id {
                return Err(LaunchReason::ControllerMoved);
            }
        }
        let tab = self
            .core
            .tabs
            .get_mut(&slot.tab_id)
            .ok_or(LaunchReason::DestinationClosed)?;
        if tab.agent_tab_incarnation() != slot.tab_incarnation {
            return Err(LaunchReason::DestinationClosed);
        }
        if let (Some(controller), Some(region)) = (slot.controller, &slot.worker_region)
            && (tab.worker_region_id(controller) != Some(region.as_str())
                || !tab.owned_workers(controller).contains(&slot.pane_id))
        {
            return Err(LaunchReason::PlacementRevoked);
        }
        let (cols, rows) = if suppressed {
            // Intentional --suppressed is recorded by admission, never inferred from existence.
            let p = tab
                .get_pane_with_id(PaneId::Terminal(terminal))
                .ok_or(LaunchReason::PlacementRevoked)?;
            p.logical_size()
        } else {
            tab.worker_startup_size(PaneId::Terminal(terminal))
                .ok_or(LaunchReason::PlacementRevoked)?
        };
        if cols == 0 || rows == 0 {
            return Err(LaunchReason::InsufficientRoom);
        }
        Ok(TerminalSize {
            cols: cols.min(u16::MAX as usize) as u16,
            rows: rows.min(u16::MAX as usize) as u16,
            width_in_pixels: None,
            height_in_pixels: None,
        })
    }

    /// Every Screen turn fences pending starts against layout mutations. Finished workers are
    /// ordinary panes: later controller movement/closure has no destructive effect on them.
    pub(super) fn revalidate_launches(&mut self) {
        // Retire ownership as soon as a live group dissolves, including after its launches
        // have finished. A later user-created group must not revive that old region UUID.
        for tab in self.core.tabs.values_mut() {
            refresh_worker_ownership(tab);
        }
        let terminals: Vec<_> = self.core.managed_reservations.keys().copied().collect();
        for terminal in terminals {
            let Some(gate) = self.core.bus.senders.launches.gate(terminal) else {
                continue;
            };
            let state = gate.snapshot();
            if state.finished {
                self.core.managed_reservations.remove(&terminal);
                continue;
            }
            if let Err(reason) = self.check_launch_slot(terminal, state, gate.suppressed) {
                gate.revoke(reason);
                self.core.managed_reservations.remove(&terminal);
                // Queued teardown uses the original, non-reusable terminal allocation.
                self.core
                    .bus
                    .senders
                    .send_to_screen(ScreenInstruction::ClosePane(
                        PaneId::Terminal(terminal),
                        None,
                        None,
                        None,
                    ))
                    .non_fatal();
            }
        }
    }

    pub(super) fn register_launch(&mut self, spawned: SpawnedAgent) -> bool {
        let PaneId::Terminal(terminal) = spawned.pane_id else {
            return false;
        };
        let Some(gate) = self.core.bus.senders.launches.gate(terminal) else {
            return false;
        };
        let state = gate.snapshot();
        if state.finished {
            return self.agents.launch_matches(&spawned);
        }
        if state.cleanup_unknown
            || state.exited
            || !state.running
            || state.revoked.is_some()
            || self.validate_launch_slot(terminal).is_err()
        {
            return false;
        }
        if self
            .core
            .tabs
            .get(
                &state
                    .slot
                    .as_ref()
                    .map(|slot| slot.tab_id)
                    .unwrap_or_else(|| yinz_types::internal_ids::TabId::new(usize::MAX)),
            )
            .and_then(|tab| tab.get_pane_with_id(spawned.pane_id))
            .is_none_or(|pane| pane.terminal().is_some_and(|term| term.exited()))
        {
            return false;
        }
        self.agents.register_spawn(spawned);
        gate.registered();
        true
    }
}
