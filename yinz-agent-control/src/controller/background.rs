//! Work that continues after an agent's turn ended: Claude's own evidence, or the report of
//! another provider's hook.
use super::*;

impl AgentController {
    /// Background work an idle wait must still see finish, and that nothing may discard.
    pub(in crate::controller) fn background_pending(&self, pane: PaneId) -> bool {
        self.agent_lifecycle.get(&pane).is_some_and(|lifecycle| {
            lifecycle.event_background()
                || (lifecycle.kind == "claude" && !lifecycle.claude.notifications.is_empty())
        })
    }

    /// Whether a provider other than Claude reported work that it has not reported ended.
    pub(in crate::controller) fn reported_background(&self, pane: PaneId) -> bool {
        self.agent_lifecycle
            .get(&pane)
            .is_some_and(|lifecycle| lifecycle.background_work.is_some())
    }

    /// Whether this hook reports background work of the tracked conversation and nothing else.
    pub(in crate::controller) fn background_only(
        &self,
        pane: PaneId,
        kind: &str,
        hook: &AgentHook,
    ) -> bool {
        hook.background_work().is_some()
            && hook.composer().is_none()
            && kind != "claude"
            && !hook.is_worker()
            && !hook.archive_only()
            && self.has_agent_lifecycle(pane, kind, hook.session_id())
            && matches!(
                yinz_types::agent::hook_outcome(kind, hook),
                yinz_types::agent::HookOutcome::Nothing
            )
    }

    /// Replace the reported work with what a root hook of the tracked conversation says about
    /// it. A hook that says nothing changes nothing. Claude has its own evidence.
    pub(in crate::controller) fn track_background_report(
        &mut self,
        pane: PaneId,
        kind: &str,
        hook: &AgentHook,
    ) {
        let Some(report) = hook
            .background_work()
            .filter(|_| kind != "claude" && !hook.is_worker() && !hook.archive_only())
        else {
            return;
        };
        if let Some(lifecycle) = self.agent_lifecycle.get_mut(&pane).filter(|lifecycle| {
            lifecycle.kind == kind && lifecycle.conversation == hook.session_id()
        }) {
            lifecycle.background_work = report.work();
            log::debug!(
                "agent background report pane={pane:?} kind={kind:?} work={:?}",
                lifecycle.background_work
            );
        }
    }
}
