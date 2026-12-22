//! Muse and AGY can verify their hooks before the first turn creates a conversation.
use super::super::*;

impl AgentController {
    pub(in crate::controller) fn provisional(&self, pane: PaneId, agent: &AgentInfo) -> bool {
        matches!(agent.kind.as_str(), "muse" | "agy")
            && agent.session_id.is_none()
            && self.has_agent_lifecycle(pane, &agent.kind, "")
    }
}

pub(in crate::controller) fn hooks_ready(kind: &str, hook: &AgentHook) -> Option<bool> {
    match kind {
        "muse" => hook.muse()?.hooks_ready.value(),
        "agy" => hook.agy()?.hooks_ready.value(),
        _ => None,
    }
}

pub(super) fn late_bootstrap(
    host: &impl AgentHost,
    pane: PaneId,
    kind: &str,
    hook: &AgentHook,
) -> bool {
    hook.hook_event_name() == "SessionStart"
        && hooks_ready(kind, hook).is_some()
        && (kind == "agy" || hook.session_id().is_empty())
        && host
            .pane_info(pane)
            .and_then(|info| info.process.agent)
            .is_some_and(|agent| {
                agent.kind == kind
                    && agent.source == AgentSource::Reported
                    && agent.session_id.is_some()
            })
}

pub(in crate::controller) fn binds_session(
    previous: Option<&AgentInfo>,
    agent: Option<&AgentInfo>,
) -> bool {
    previous.is_some_and(|previous| {
        matches!(previous.kind.as_str(), "muse" | "agy")
            && previous.session_id.is_none()
            && agent.is_some_and(|agent| agent.kind == previous.kind && agent.session_id.is_some())
    })
}
