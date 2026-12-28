//! Instructions waiting for a tab, client, or pane to become available.

use super::agent_reports::{apply_pane_foreground_command, apply_queued_agent_report};
use super::{Screen, ScreenInstruction};
use crate::panes::PaneId;
use crate::ClientId;
use std::collections::HashMap;
use yinz_bus::screen::NewPaneRequest;
use yinz_runtime::errors::prelude::*;
use yinz_types::internal_ids::TabId;

// Reports and output waiting for creation are applied before newer instructions already in
// the queue. Re-enqueuing them at the tail would invert state and byte arrival order.
/// Handles an event that waited for a pane, a tab or a client. It answers for its own completion:
/// the request that let it go ahead can fail without failing it.
pub(super) fn replay_pending_pane_event(
    screen: &mut Screen,
    event: ScreenInstruction,
    pending: &mut PendingEvents,
) -> Result<()> {
    crate::route::answer_after(|| replay_event(screen, event, pending))
}

fn replay_event(
    screen: &mut Screen,
    event: ScreenInstruction,
    pending: &mut PendingEvents,
) -> Result<()> {
    match event {
        ScreenInstruction::FocusPaneWithId(pane, float, in_place, client, completion) => {
            // A later focused MoveTab must see the result of this request.
            screen.focus_pane_by_request(pane, float, in_place, client, completion, pending)?;
        },
        ScreenInstruction::MoveTab {
            tab,
            direction,
            completion,
        } => {
            screen.handle_move_tab(tab, direction, completion, pending)?;
        },
        ScreenInstruction::NewPane(request) => {
            let NewPaneRequest {
                pane_id: pid,
                initial_pane_title: title,
                hold_for_command: hold,
                invoked_with,
                new_pane_placement: placement,
                start_suppressed: suppressed,
                client_or_tab_index: target,
                completion_tx: completion,
                set_blocking: blocking,
            } = *request;
            screen
                .place_new_pane(
                    pid,
                    title,
                    hold,
                    invoked_with,
                    placement,
                    suppressed,
                    target,
                    completion,
                    blocking,
                    pending,
                )
                .context("failed to replay pending pane placement")?;
        },
        ScreenInstruction::AgentReport(report, accepted_at) => {
            apply_queued_agent_report(screen, &report, accepted_at)?;
        },
        ScreenInstruction::UpdateDetectedAgentTheme(terminal_id, state) => {
            super::agent_reports::apply_detected_agent_theme(screen, terminal_id, state)?;
        },
        ScreenInstruction::UpdatePaneForegroundCommand(terminal_id, command, program) => {
            apply_pane_foreground_command(screen, terminal_id, command, program);
        },
        ScreenInstruction::SetPaneTitlePrefix(pane_id, prefix) => {
            screen.with_pane(pane_id, |pane| {
                if let Some(term) = pane.terminal_mut() {
                    term.set_title_prefix(prefix);
                }
            });
        },
        ScreenInstruction::RestoreHeldPane(id, held) => {
            screen.handle_restore_held_pane(id, held, None)?;
        },
        ScreenInstruction::HoldPane(id, exit_status, run_command) => {
            screen.handle_hold_pane(id, exit_status, run_command, None)?;
        },
        ScreenInstruction::PtyBytes(pid, bytes) => {
            screen
                .handle_pty_bytes(pid, bytes, pending)
                .context("failed to replay buffered terminal output")?;
            screen.request_render_pass();
        },
        event => screen.core.bus.senders.send_to_screen(event)?,
    }
    Ok(())
}

pub(super) enum DeferredNavigation {
    Switch(TabId, ClientId),
    /// Reserve the request's place until a successful layout supplies the client.
    LayoutFocus(TabId, Option<ClientId>),
    Instruction(Box<ScreenInstruction>),
}

/// Pane focus and moves observe the intervening switches, so coalesce
/// repeated targets only within a consecutive run of switches.
#[derive(Default)]
pub(super) struct DeferredTabSwitches(Vec<DeferredNavigation>);

impl DeferredTabSwitches {
    pub(super) fn reserve_layout_focus(&mut self, tab: TabId) {
        // With no earlier navigation, the normal layout focus already runs first.
        if !self.0.is_empty() {
            self.0.push(DeferredNavigation::LayoutFocus(tab, None));
        }
    }

    pub(super) fn confirm_layout_focus(
        &mut self,
        tab: TabId,
        client: ClientId,
        delayed: bool,
    ) -> bool {
        for event in &mut self.0 {
            if let DeferredNavigation::LayoutFocus(id, None) = event
                && *id == tab
            {
                // As for layouts without a reservation, delayed switches use normal
                // navigation. The last layout only needs its automatic focus restored.
                *event = if delayed {
                    DeferredNavigation::Switch(tab, client)
                } else {
                    DeferredNavigation::LayoutFocus(tab, Some(client))
                };
                return true;
            }
        }
        false
    }

    pub(super) fn request(&mut self, tab: TabId, client: ClientId) {
        let mut i = self.0.len();
        while i > 0 {
            let DeferredNavigation::Switch(id, requester) = self.0[i - 1] else {
                break;
            };
            if (id, requester) == (tab, client) {
                self.0.remove(i - 1);
                break;
            }
            i -= 1;
        }
        self.0.push(DeferredNavigation::Switch(tab, client));
    }

    pub(super) fn defer(&mut self, event: ScreenInstruction) {
        self.0
            .push(DeferredNavigation::Instruction(Box::new(event)));
    }

    pub(super) fn retain_tabs(&mut self, keep: impl Fn(TabId) -> bool) {
        self.0.retain(|event| match event {
            DeferredNavigation::Switch(tab, _) | DeferredNavigation::LayoutFocus(tab, _) => {
                keep(*tab)
            },
            DeferredNavigation::Instruction(_) => true,
        });
    }

    pub(super) fn take(&mut self) -> Vec<DeferredNavigation> {
        std::mem::take(&mut self.0)
    }

    #[cfg(test)]
    pub(super) fn queued(&self) -> Vec<(TabId, ClientId)> {
        self.0
            .iter()
            .filter_map(|event| match event {
                DeferredNavigation::Switch(tab, client) => Some((*tab, *client)),
                DeferredNavigation::LayoutFocus(..) | DeferredNavigation::Instruction(_) => None,
            })
            .collect()
    }
}

/// Work the screen thread has accepted but cannot act on yet.
///
/// An instruction that names a tab, client or pane which does not exist yet is parked here and
/// replayed once the thing it names arrives; a tab switch requested while a layout is still
/// landing waits until the layout is applied. Owned by the screen thread's loop and handed to
/// the `Screen` methods that queue or drain it.
#[derive(Default)]
pub(super) struct PendingEvents {
    /// Automatic focus from layouts that landed while another tab was still loading.
    pub(super) layout_focus: Vec<(TabId, ClientId)>,
    pub(super) tab_switches: DeferredTabSwitches,
    pub(super) waiting_for_tab: Vec<ScreenInstruction>,
    pub(super) waiting_for_client: Vec<ScreenInstruction>,
    pub(super) waiting_for_pane: HashMap<PaneId, Vec<ScreenInstruction>>,
}

impl PendingEvents {
    pub(super) fn remove_client_plugin_output(&mut self, client_id: ClientId) {
        self.waiting_for_pane.retain(|_, events| {
            events.retain_mut(|event| match event {
                ScreenInstruction::PluginBytes(assets) => {
                    assets.retain(|asset| asset.client_id != client_id);
                    !assets.is_empty()
                },
                ScreenInstruction::ShowPluginCursor(_, client, _) => *client != client_id,
                _ => true,
            });
            !events.is_empty()
        });
    }
}
