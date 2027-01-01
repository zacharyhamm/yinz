//! Which panes the attached clients show, and telling the programs in them (mode 2033).
//!
//! A wrong "hidden" can freeze a program, so "visible" is the answer whenever this is uncertain.

use super::Screen;
use crate::panes::{PaneId, PaneVisibility};
use crate::pty_writer::PtyWriteInstruction;
use crate::tab::Tab;
use crate::ClientId;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};
use yinz_runtime::errors::prelude::*;
use yinz_types::internal_ids::TabId;
use yinz_types::session_migration::SessionMigrationInventory;

/// How long a pane stays hidden or visible before its program hears of it.
pub(super) const SETTLE_TIME: Duration = Duration::from_millis(200);
/// How long after a live update the clients of the old server may take to come back.
pub(super) const REATTACH_WAIT: Duration = Duration::from_secs(30);

#[derive(Default)]
pub(super) struct VisibilityController {
    /// Panes that are not what their program was last told, and when to tell it.
    unsettled: HashMap<PaneId, (PaneVisibility, Instant)>,
    /// Clients of the server that this one replaced, by their ids there, that are yet to return.
    /// Until they do, a pane that nobody shows may be one that they will.
    awaited_clients: HashSet<ClientId>,
    /// Set once the session runs again.
    awaited_until: Option<Instant>,
}

impl Screen {
    /// The panes that at least one attached client or watcher shows. Every client's window is
    /// taken to be on screen.
    pub(super) fn pane_ids_in_sight(&self) -> HashSet<PaneId> {
        let tabs: HashSet<TabId> = self
            .core
            .active_tab_ids
            .values()
            .copied()
            .chain(self.watched_tab_id())
            .collect();
        tabs.iter()
            .filter_map(|id| self.core.tabs.get(id))
            .flat_map(Tab::pane_ids_in_sight)
            .collect()
    }

    fn viewers_may_be_missing(&self) -> bool {
        !self.visibility.awaited_clients.is_empty() || self.migration_blocks_normal_work()
    }

    /// Answer `CSI ? 998 n`, whether or not the mode is set.
    pub(super) fn answer_visibility_query(&mut self, pane_id: PaneId) {
        let visibility =
            if self.viewers_may_be_missing() || self.pane_ids_in_sight().contains(&pane_id) {
                PaneVisibility::Visible
            } else {
                PaneVisibility::Hidden
            };
        self.record_visibility(pane_id, visibility);
        self.resume_pane_after_forward(pane_id, visibility.report())
            .context("answer a visibility query")
            .non_fatal();
    }

    fn record_visibility(&mut self, pane_id: PaneId, visibility: PaneVisibility) {
        if let Some(terminal) = self
            .tab_containing_pane_mut(pane_id)
            .and_then(|tab| tab.get_terminal_mut(pane_id))
        {
            terminal.visibility_reports_mut().last = Some(visibility);
        }
    }

    fn told_visibility(&mut self, pane_id: PaneId) -> Option<PaneVisibility> {
        self.tab_containing_pane_mut(pane_id)?
            .get_terminal_mut(pane_id)?
            .visibility_reports_mut()
            .last
    }

    /// Output changes no pane's visibility, so only a program that reads reports needs this: it may
    /// have set the mode just now.
    pub(super) fn reconcile_visibility_after_output(&mut self, pane_id: PaneId, now: Instant) {
        if self
            .tab_containing_pane(pane_id)
            .and_then(|tab| tab.get_terminal(pane_id))
            .is_some_and(|terminal| terminal.reports_visibility())
        {
            self.reconcile_visibility(now);
        }
    }

    /// Compare what each program was told with what is true now, and report what has settled.
    /// Runs after every instruction and at [`Self::visibility_deadline`].
    pub(super) fn reconcile_visibility(&mut self, now: Instant) {
        if self.migration_blocks_normal_work() {
            return;
        }
        if !self.visibility.awaited_clients.is_empty() {
            let until = *self
                .visibility
                .awaited_until
                .get_or_insert(now + REATTACH_WAIT);
            if until <= now {
                self.visibility.awaited_clients.clear();
            }
        }
        if self.visibility.awaited_clients.is_empty() {
            self.visibility.awaited_until = None;
        }
        let reporting: Vec<PaneId> = self
            .core
            .tabs
            .values()
            .flat_map(Tab::panes_reporting_visibility)
            .collect();
        // Rebuilt from the panes that still differ, so that a return to what was told cancels.
        let unsettled = std::mem::take(&mut self.visibility.unsettled);
        if reporting.is_empty() {
            return;
        }
        let in_sight = self.pane_ids_in_sight();
        let viewers_may_be_missing = self.viewers_may_be_missing();
        for pane_id in reporting {
            let visibility = if in_sight.contains(&pane_id) {
                PaneVisibility::Visible
            } else {
                PaneVisibility::Hidden
            };
            let uncertain = viewers_may_be_missing && visibility == PaneVisibility::Hidden;
            match self.told_visibility(pane_id) {
                None => {
                    let assumed = if uncertain {
                        PaneVisibility::Visible
                    } else {
                        visibility
                    };
                    self.record_visibility(pane_id, assumed);
                },
                Some(told) if told == visibility || uncertain => {},
                Some(_) => {
                    let due = unsettled
                        .get(&pane_id)
                        .filter(|(pending, _)| *pending == visibility)
                        .map_or(now + SETTLE_TIME, |(_, due)| *due);
                    if due <= now {
                        self.report_visibility(pane_id, visibility);
                    } else {
                        self.visibility.unsettled.insert(pane_id, (visibility, due));
                    }
                },
            }
        }
    }

    fn report_visibility(&mut self, pane_id: PaneId, visibility: PaneVisibility) {
        let PaneId::Terminal(terminal_id) = pane_id else {
            return;
        };
        self.record_visibility(pane_id, visibility);
        self.core
            .bus
            .senders
            .send_to_pty_writer(PtyWriteInstruction::Write(
                visibility.report(),
                terminal_id,
                None,
            ))
            .context("report a pane's visibility")
            .non_fatal();
    }

    fn visibility_due(&self) -> Option<Instant> {
        self.visibility
            .unsettled
            .values()
            .map(|(_, due)| *due)
            .chain(self.visibility.awaited_until)
            .min()
    }

    /// How long until a report is due. The screen thread waits no longer than this, so that an
    /// idle session reports too.
    pub(super) fn visibility_deadline(&self) -> Option<Duration> {
        let due = self.visibility_due()?;
        Some(due.saturating_duration_since(Instant::now()))
    }

    pub(super) fn expire_visibility_waits(&mut self, now: Instant) {
        if self.visibility_due().is_some_and(|due| due <= now) {
            self.reconcile_visibility(now);
        }
    }

    /// The session came from another server with `inventory`. A server that takes its own session
    /// back still has the clients that stayed attached.
    pub(super) fn await_migrated_clients(&mut self, inventory: &SessionMigrationInventory) {
        let took_back = inventory.instance_id == self.core.instance_id.to_string();
        let connected = self.core.connected_clients.borrow();
        self.visibility.awaited_clients = inventory
            .clients
            .iter()
            .filter(|focus| !took_back || !connected.contains(&focus.source_attachment()))
            .map(|focus| focus.client_id)
            .collect();
        self.visibility.awaited_until = None;
    }

    pub(super) fn migrated_client_returned(&mut self, source: ClientId) {
        self.visibility.awaited_clients.remove(&source);
    }
}
