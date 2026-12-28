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

/// Preserve the order of focus requests across clients (including mirrored
/// ones). Repeating a target makes it the most recent choice. Keeping the
/// earlier distinct choices gives us a fallback if a target disappears and
/// bounds the queue by the number of tab and client pairs.
#[derive(Default)]
pub(super) struct DeferredTabSwitches(Vec<(TabId, ClientId)>);

impl DeferredTabSwitches {
    pub(super) fn request(&mut self, tab: TabId, client: ClientId) {
        let target = (tab, client);
        self.0.retain(|entry| *entry != target);
        self.0.push(target);
    }

    pub(super) fn retain_tabs(&mut self, keep: impl Fn(TabId) -> bool) {
        self.0.retain(|&(tab, _)| keep(tab));
    }

    pub(super) fn drain(&mut self) -> impl Iterator<Item = (TabId, ClientId)> + '_ {
        self.0.drain(..)
    }

    #[cfg(test)]
    pub(super) fn queued(&self) -> &[(TabId, ClientId)] {
        &self.0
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
